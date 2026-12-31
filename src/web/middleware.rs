use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts, Request};
use axum::http::header::{AUTHORIZATION, COOKIE, HOST, ORIGIN, SET_COOKIE, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use cookie::{Cookie, SameSite};
use url::Url;

use crate::auth::{self, ApiScope, SESSION_TTL_SECS};
use crate::config::{is_loopback_ip, IpCidr};
use crate::db::{ApiKeyRecord, SessionRecord, UserRecord};
use crate::web::error::ApiError;
use crate::web::state::AppState;

/// Cookie name used for authenticated Web UI sessions.
pub const SESSION_COOKIE_NAME: &str = "nd_session";

pub const CSP_HEADER_VALUE: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; font-src 'self' data:; object-src 'none'; frame-ancestors 'none'; base-uri 'self'";

static HEADER_CSP: HeaderName = HeaderName::from_static("content-security-policy");
static HEADER_X_CONTENT_TYPE_OPTIONS: HeaderName =
    HeaderName::from_static("x-content-type-options");
static HEADER_X_FRAME_OPTIONS: HeaderName = HeaderName::from_static("x-frame-options");
static HEADER_REFERRER_POLICY: HeaderName = HeaderName::from_static("referrer-policy");
static HEADER_X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");
static HEADER_X_CSRF_TOKEN: HeaderName = HeaderName::from_static("x-csrf-token");
static HEADER_X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
static HEADER_X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
static HEADER_X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
static HEADER_X_REAL_IP: HeaderName = HeaderName::from_static("x-real-ip");
static HEADER_FORWARDED: HeaderName = HeaderName::from_static("forwarded");

/// Caller context returned by [`require_ui_read`].
#[derive(Debug, Clone)]
pub enum UiAuth {
    Public,
    Session {
        session: SessionRecord,
        user: UserRecord,
    },
    ApiKey(ApiKeyRecord),
}

/// Authenticated admin identity returned by [`require_admin`].
#[derive(Debug, Clone)]
pub enum AdminAuth {
    Session {
        session: SessionRecord,
        user: UserRecord,
    },
    ApiKey(ApiKeyRecord),
}

impl AdminAuth {
    /// Human-readable actor identifier for audit events.
    pub fn actor_label(&self) -> String {
        match self {
            Self::Session { user, .. } => user.username.clone(),
            Self::ApiKey(key) => format!("api_key:{}", key.key_prefix),
        }
    }
}

/// Extractor for optional `ConnectInfo<SocketAddr>` that never fails in unit tests.
#[derive(Debug, Clone, Copy)]
pub struct OptionalConnectInfo(pub Option<SocketAddr>);

impl<S> FromRequestParts<S> for OptionalConnectInfo
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ci| ci.0),
        ))
    }
}

/// Global security headers middleware applied to all HTTP responses.
pub async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        HEADER_CSP.clone(),
        HeaderValue::from_static(CSP_HEADER_VALUE),
    );
    headers.insert(
        HEADER_X_CONTENT_TYPE_OPTIONS.clone(),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HEADER_X_FRAME_OPTIONS.clone(),
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        HEADER_REFERRER_POLICY.clone(),
        HeaderValue::from_static("no-referrer"),
    );
    response
}

/// Return `true` if forwarding headers from `connect_info` may be trusted.
///
/// When `connect_info` is `None` (in-process test harness), trusts headers only if `trusted` is
/// empty. When `connect_info` is `Some(addr)`, trusts only loopback peers if `trusted` is empty,
/// otherwise trusts iff the peer IP matches an entry in `trusted`.
pub fn is_trusted_proxy(connect_info: Option<SocketAddr>, trusted: &[IpCidr]) -> bool {
    match connect_info {
        None => trusted.is_empty(),
        Some(addr) => is_trusted_hop_ip(addr.ip(), trusted),
    }
}

fn is_trusted_hop_ip(ip: IpAddr, trusted: &[IpCidr]) -> bool {
    if trusted.is_empty() {
        is_loopback_ip(ip)
    } else {
        trusted.iter().any(|cidr| cidr.contains(ip))
    }
}

/// Strictly validate an HTTP authority (`host` or `host:port`), rejecting userinfo, paths,
/// queries, fragments, backslashes, whitespace, and control characters.
pub fn parse_valid_authority(raw: &str) -> Option<String> {
    if raw.chars().any(|c| c.is_control()) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '@' | '?' | '#'))
    {
        return None;
    }
    let parsed = Url::parse(&format!("http://{trimmed}/")).ok()?;
    if parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn forwarded_param(headers: &HeaderMap, param: &str) -> Option<String> {
    let values: Vec<&HeaderValue> = headers.get_all(&HEADER_FORWARDED).iter().collect();
    let mut rightmost_element = None;
    for val in values.into_iter().rev() {
        let Ok(raw) = val.to_str() else {
            return None;
        };
        if let Some(element) = raw.rsplit(',').map(str::trim).find(|s| !s.is_empty()) {
            rightmost_element = Some(element);
            break;
        }
    }
    let element = rightmost_element?;
    for pair in element.split(';') {
        let Some((key, val)) = pair.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case(param) {
            continue;
        }
        let val = val.trim();
        let unquoted = if let Some(inner) = val.strip_prefix('"') {
            let inner = inner.strip_suffix('"')?;
            if inner.contains('\\') || inner.contains('"') {
                return None;
            }
            inner
        } else {
            val
        };
        if !unquoted.is_empty() {
            return Some(unquoted.to_string());
        }
    }
    None
}

fn extract_request_authority(
    headers: &HeaderMap,
    connect_info: Option<SocketAddr>,
    trusted: &[IpCidr],
) -> Option<String> {
    if is_trusted_proxy(connect_info, trusted) {
        let xfh_values: Vec<&HeaderValue> =
            headers.get_all(&HEADER_X_FORWARDED_HOST).iter().collect();
        if !xfh_values.is_empty() {
            for val in xfh_values.into_iter().rev() {
                let Ok(raw) = val.to_str() else {
                    return None;
                };
                if let Some(entry) = raw.rsplit(',').map(str::trim).find(|s| !s.is_empty()) {
                    return parse_valid_authority(entry);
                }
            }
            return None;
        }
        if let Some(fwd_host) = forwarded_param(headers, "host") {
            return parse_valid_authority(&fwd_host);
        }
    }

    headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_valid_authority)
}

/// Detect whether the request arrived over HTTPS using `cookie_secure` or trusted proxy headers.
pub fn is_https_request(
    headers: &HeaderMap,
    connect_info: Option<SocketAddr>,
    trusted: &[IpCidr],
    cookie_secure: bool,
) -> bool {
    if cookie_secure {
        return true;
    }
    if !is_trusted_proxy(connect_info, trusted) {
        return false;
    }
    let xfp_values: Vec<&HeaderValue> = headers.get_all(&HEADER_X_FORWARDED_PROTO).iter().collect();
    if !xfp_values.is_empty() {
        for val in xfp_values.into_iter().rev() {
            let Ok(raw) = val.to_str() else {
                return false;
            };
            if let Some(proto) = raw.rsplit(',').map(str::trim).find(|s| !s.is_empty()) {
                return proto.eq_ignore_ascii_case("https");
            }
        }
        return false;
    }
    forwarded_param(headers, "proto").is_some_and(|proto| proto.eq_ignore_ascii_case("https"))
}

/// Derive base URL (`http(s)://host`) from validated request headers for absolute links.
pub fn request_base_url(
    headers: &HeaderMap,
    connect_info: Option<SocketAddr>,
    trusted: &[IpCidr],
) -> String {
    let scheme = if is_https_request(headers, connect_info, trusted, false) {
        "https"
    } else {
        "http"
    };
    let host = extract_request_authority(headers, connect_info, trusted)
        .unwrap_or_else(|| "localhost:4000".to_string());
    format!("{scheme}://{host}")
}

/// Build a `Set-Cookie` header value for an authenticated `nd_session` cookie.
pub fn build_session_cookie(
    raw_token: &str,
    headers: &HeaderMap,
    connect_info: Option<SocketAddr>,
    trusted: &[IpCidr],
    cookie_secure: bool,
) -> HeaderValue {
    let cookie = Cookie::build((SESSION_COOKIE_NAME, raw_token.to_string()))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https_request(
            headers,
            connect_info,
            trusted,
            cookie_secure,
        ))
        .max_age(cookie::time::Duration::seconds(SESSION_TTL_SECS))
        .build();
    HeaderValue::from_str(&cookie.to_string()).unwrap_or_else(|_| {
        HeaderValue::from_static("nd_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
    })
}

/// Build a `Set-Cookie` header value clearing `nd_session`.
pub fn build_clear_session_cookie(
    headers: &HeaderMap,
    connect_info: Option<SocketAddr>,
    trusted: &[IpCidr],
    cookie_secure: bool,
) -> HeaderValue {
    let cookie = Cookie::build((SESSION_COOKIE_NAME, ""))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https_request(
            headers,
            connect_info,
            trusted,
            cookie_secure,
        ))
        .max_age(cookie::time::Duration::seconds(0))
        .build();
    HeaderValue::from_str(&cookie.to_string()).unwrap_or_else(|_| {
        HeaderValue::from_static("nd_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
    })
}

/// Extract client IP from `ConnectInfo` and, only when from a trusted proxy, right-to-left
/// `X-Forwarded-For` (rightmost untrusted hop) or `X-Real-IP`. Defaults to `127.0.0.1`.
pub fn extract_client_ip(
    headers: &HeaderMap,
    connect_info: Option<SocketAddr>,
    trusted: &[IpCidr],
) -> IpAddr {
    let fallback = connect_info
        .map(|addr| addr.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));

    if !is_trusted_proxy(connect_info, trusted) {
        return fallback;
    }

    let xff_values: Vec<&str> = headers
        .get_all(&HEADER_X_FORWARDED_FOR)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    if !xff_values.is_empty() {
        let mut leftmost_valid: Option<IpAddr> = None;
        for raw in xff_values.into_iter().rev() {
            for part in raw.rsplit(',') {
                let Ok(ip) = part.trim().parse::<IpAddr>() else {
                    continue;
                };
                leftmost_valid = Some(ip);
                if !is_trusted_hop_ip(ip, trusted) {
                    return ip;
                }
            }
        }
        if let Some(ip) = leftmost_valid {
            return ip;
        }
    }

    if let Some(real_ip) = headers
        .get(&HEADER_X_REAL_IP)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return real_ip;
    }

    fallback
}

/// Extract optional `User-Agent` header value.
pub fn extract_user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extract the raw `nd_session` cookie token from request headers.
pub fn extract_session_token(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for item in Cookie::split_parse(raw) {
            let Ok(cookie) = item else {
                continue;
            };
            if cookie.name() == SESSION_COOKIE_NAME && !cookie.value().is_empty() {
                return Some(cookie.value().to_string());
            }
        }
    }
    None
}

/// Validate the `nd_session` cookie against persistent storage.
pub async fn extract_session(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<(SessionRecord, UserRecord)>, ApiError> {
    let Some(token) = extract_session_token(headers) else {
        return Ok(None);
    };
    let val = state
        .store
        .blocking(move |s| Ok(auth::validate_session(&s, &token)))
        .await??;
    Ok(val)
}

/// Extract an API key from `X-Api-Key`, `Authorization: Bearer ...`, or `?apikey=`.
pub fn extract_api_key(headers: &HeaderMap, query_map: &HashMap<String, String>) -> Option<String> {
    if let Some(raw) = headers
        .get(&HEADER_X_API_KEY)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(raw.to_string());
    }

    if let Some(auth_hdr) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let trimmed = auth_hdr.trim();
        if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
            let token = trimmed[7..].trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }

    for (k, v) in query_map {
        if k.eq_ignore_ascii_case("apikey") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }

    None
}

/// Parse a raw query string into a case-folded (`lowercase`) parameter map.
pub fn parse_lowercase_query(raw_query: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(raw) = raw_query else {
        return map;
    };
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        map.insert(k.to_ascii_lowercase(), v.into_owned());
    }
    map
}

/// Enforce UI read access (`public_ui == "true"`, valid session cookie, or `Admin` API key).
pub async fn require_ui_read(state: &AppState, headers: &HeaderMap) -> Result<UiAuth, ApiError> {
    if let Some((session, user)) = extract_session(state, headers).await? {
        return Ok(UiAuth::Session { session, user });
    }

    let empty_query = HashMap::new();
    if let Some(raw_key) = extract_api_key(headers, &empty_query) {
        let key_res = state
            .store
            .blocking(move |s| Ok(auth::verify_api_key(&s, &raw_key, ApiScope::Admin)))
            .await??;
        if let Some(record) = key_res {
            return Ok(UiAuth::ApiKey(record));
        }
    }

    let is_public = state
        .store
        .blocking(|s| Ok(s.get_app_setting("public_ui")?.as_deref() == Some("true")))
        .await?;
    if is_public {
        return Ok(UiAuth::Public);
    }

    Err(ApiError::unauthorized("authentication required"))
}

/// Enforce UI read access and, if authenticated via browser session, verify CSRF + Origin.
pub async fn require_ui_action(
    state: &AppState,
    headers: &HeaderMap,
    connect_info: Option<SocketAddr>,
) -> Result<UiAuth, ApiError> {
    let auth = require_ui_read(state, headers).await?;
    if let UiAuth::Session { ref session, .. } = auth {
        verify_origin_against_host(headers, connect_info, &state.config.trusted_proxies)?;
        verify_session_csrf(session, headers)?;
    } else if matches!(auth, UiAuth::Public) {
        verify_origin_against_host(headers, connect_info, &state.config.trusted_proxies)?;
    }
    Ok(auth)
}

/// Enforce admin authentication via admin session cookie (with CSRF check on mutations) or
/// `Admin`-scoped API key (CSRF exempt).
pub async fn require_admin(
    state: &AppState,
    headers: &HeaderMap,
    check_csrf: bool,
    connect_info: Option<SocketAddr>,
) -> Result<AdminAuth, ApiError> {
    if let Some((session, user)) = extract_session(state, headers).await? {
        if !user.role.eq_ignore_ascii_case("admin") {
            return Err(ApiError::forbidden("admin role required"));
        }
        if check_csrf {
            verify_origin_against_host(headers, connect_info, &state.config.trusted_proxies)?;
            verify_session_csrf(&session, headers)?;
        }
        return Ok(AdminAuth::Session { session, user });
    }

    let empty_query = HashMap::new();
    if let Some(raw_key) = extract_api_key(headers, &empty_query) {
        let verified = state
            .store
            .blocking(move |s| Ok(auth::verify_api_key(&s, &raw_key, ApiScope::Admin)))
            .await??;
        if let Some(record) = verified {
            return Ok(AdminAuth::ApiKey(record));
        }
    }

    Err(ApiError::unauthorized("admin authentication required"))
}

/// Verify `X-CSRF-Token` against the active session's CSRF token in constant time.
pub fn verify_session_csrf(session: &SessionRecord, headers: &HeaderMap) -> Result<(), ApiError> {
    let provided = headers
        .get(&HEADER_X_CSRF_TOKEN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if !auth::verify_csrf(session, provided) {
        return Err(ApiError::forbidden("invalid or missing CSRF token"));
    }
    Ok(())
}

/// Verify `Origin` header matches validated `Host` (or trusted `X-Forwarded-Host` / `Forwarded`)
/// whenever `Origin` is present.
pub fn verify_origin_against_host(
    headers: &HeaderMap,
    connect_info: Option<SocketAddr>,
    trusted: &[IpCidr],
) -> Result<(), ApiError> {
    let Some(origin_raw) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return Ok(());
    };
    let origin_url = match Url::parse(origin_raw.trim()) {
        Ok(u)
            if matches!(u.scheme(), "http" | "https")
                && u.username().is_empty()
                && u.password().is_none() =>
        {
            u
        }
        _ => return Err(ApiError::forbidden("invalid Origin header")),
    };
    let Some(origin_host) = origin_url.host_str() else {
        return Err(ApiError::forbidden("Origin header missing host"));
    };
    let origin_authority = match origin_url.port() {
        Some(port) => format!("{origin_host}:{port}"),
        None => origin_host.to_string(),
    };

    let expected_host = extract_request_authority(headers, connect_info, trusted);

    match expected_host.as_deref() {
        Some(host) if host.eq_ignore_ascii_case(&origin_authority) => Ok(()),
        Some(host)
            if origin_url.port().is_none()
                && (host.eq_ignore_ascii_case(origin_host)
                    || (origin_url.scheme() == "http"
                        && host.eq_ignore_ascii_case(&format!("{origin_host}:80")))
                    || (origin_url.scheme() == "https"
                        && host.eq_ignore_ascii_case(&format!("{origin_host}:443")))) =>
        {
            Ok(())
        }
        _ => Err(ApiError::forbidden("Origin does not match Host")),
    }
}

/// Append a `Set-Cookie` header to a `Response`.
pub fn attach_cookie(resp: &mut Response, cookie: HeaderValue) {
    resp.headers_mut().append(SET_COOKIE, cookie);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_trust_and_xff_right_to_left_prevent_spoofing() {
        let trusted: Vec<IpCidr> = vec!["172.16.0.0/12".parse().unwrap()];
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            "1.1.1.1, 203.0.113.9, 172.16.0.5".parse().unwrap(),
        );
        headers.insert("x-real-ip", "8.8.8.8".parse().unwrap());

        // Untrusted peer cannot spoof XFF or X-Real-IP.
        let untrusted_peer: SocketAddr = "198.51.100.4:5000".parse().unwrap();
        assert!(!is_trusted_proxy(Some(untrusted_peer), &trusted));
        assert_eq!(
            extract_client_ip(&headers, Some(untrusted_peer), &trusted),
            untrusted_peer.ip()
        );

        // Trusted peer skips trusted proxy hops right-to-left and picks rightmost untrusted IP.
        let trusted_peer: SocketAddr = "172.16.0.10:5000".parse().unwrap();
        assert!(is_trusted_proxy(Some(trusted_peer), &trusted));
        assert_eq!(
            extract_client_ip(&headers, Some(trusted_peer), &trusted),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );

        // All trusted hops fall back to leftmost valid IP.
        let mut all_trusted = HeaderMap::new();
        all_trusted.insert("x-forwarded-for", "172.16.0.2, 172.16.0.1".parse().unwrap());
        assert_eq!(
            extract_client_ip(&all_trusted, Some(trusted_peer), &trusted),
            "172.16.0.2".parse::<IpAddr>().unwrap()
        );

        // Empty trusted list trusts loopback only (and None for in-process tests).
        assert!(is_trusted_proxy(None, &[]));
        assert!(!is_trusted_proxy(None, &trusted));
        assert!(is_trusted_proxy(
            Some("127.0.0.1:4000".parse().unwrap()),
            &[]
        ));
        assert!(!is_trusted_proxy(
            Some("10.0.0.5:4000".parse().unwrap()),
            &[]
        ));
    }

    #[test]
    fn authority_validation_and_forwarded_headers_enforce_trust() {
        assert_eq!(
            parse_valid_authority("example.com:8443").as_deref(),
            Some("example.com:8443")
        );
        assert_eq!(
            parse_valid_authority("[::1]:4000").as_deref(),
            Some("[::1]:4000")
        );
        for bad in [
            "",
            "   ",
            "evil.com/path",
            "evil.com\\path",
            "evil.com@good.com",
            "good.com?x=1",
            "good.com#frag",
            "good.com evil.com",
            "good.com:99999",
            "good.com\r\n",
        ] {
            assert!(
                parse_valid_authority(bad).is_none(),
                "expected authority {bad:?} to be rejected"
            );
        }

        let trusted: Vec<IpCidr> = vec!["10.0.0.0/8".parse().unwrap()];
        let trusted_peer = Some("10.1.2.3:1234".parse().unwrap());
        let untrusted_peer = Some("198.51.100.8:1234".parse().unwrap());

        let mut headers = HeaderMap::new();
        headers.insert(HOST, "internal.local:4000".parse().unwrap());
        headers.insert("x-forwarded-host", "public.example".parse().unwrap());
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        headers.insert(ORIGIN, "https://public.example".parse().unwrap());

        // Untrusted peer ignores XFH/XFP and rejects mismatched Origin.
        assert_eq!(
            request_base_url(&headers, untrusted_peer, &trusted),
            "http://internal.local:4000"
        );
        assert!(!is_https_request(&headers, untrusted_peer, &trusted, false));
        assert!(is_https_request(&headers, untrusted_peer, &trusted, true));
        assert!(verify_origin_against_host(&headers, untrusted_peer, &trusted).is_err());

        // Trusted peer honors XFH/XFP.
        assert_eq!(
            request_base_url(&headers, trusted_peer, &trusted),
            "https://public.example"
        );
        assert!(is_https_request(&headers, trusted_peer, &trusted, false));
        assert!(verify_origin_against_host(&headers, trusted_peer, &trusted).is_ok());

        // Invalid XFH fails closed instead of falling back to Host.
        headers.insert("x-forwarded-host", "evil.com/path".parse().unwrap());
        assert_eq!(
            request_base_url(&headers, trusted_peer, &trusted),
            "https://localhost:4000"
        );
        assert!(verify_origin_against_host(&headers, trusted_peer, &trusted).is_err());

        // RFC 7239 Forwarded header honored from trusted proxy only.
        let mut fwd = HeaderMap::new();
        fwd.insert(HOST, "internal.local:4000".parse().unwrap());
        fwd.insert(
            "forwarded",
            "for=203.0.113.5;proto=https;host=\"app.example\""
                .parse()
                .unwrap(),
        );
        assert_eq!(
            request_base_url(&fwd, trusted_peer, &trusted),
            "https://app.example"
        );
        assert!(is_https_request(&fwd, trusted_peer, &trusted, false));
        assert_eq!(
            request_base_url(&fwd, untrusted_peer, &trusted),
            "http://internal.local:4000"
        );
    }

    #[test]
    fn forwarded_host_and_proto_use_rightmost_entry_and_block_fallback() {
        let trusted: Vec<IpCidr> = vec!["10.0.0.0/8".parse().unwrap()];
        let trusted_peer = Some("10.1.2.3:1234".parse().unwrap());

        let mut xfh = HeaderMap::new();
        xfh.insert(HOST, "internal.local:4000".parse().unwrap());
        xfh.insert(
            "x-forwarded-host",
            "evil.com, real.example:443".parse().unwrap(),
        );
        assert_eq!(
            extract_request_authority(&xfh, trusted_peer, &trusted).as_deref(),
            Some("real.example:443")
        );

        let mut xfh_multi = HeaderMap::new();
        xfh_multi.insert(HOST, "internal.local:4000".parse().unwrap());
        xfh_multi.append("x-forwarded-host", "evil.com".parse().unwrap());
        xfh_multi.append("x-forwarded-host", "real.example:443".parse().unwrap());
        assert_eq!(
            extract_request_authority(&xfh_multi, trusted_peer, &trusted).as_deref(),
            Some("real.example:443")
        );

        let mut xfp_http_last = HeaderMap::new();
        xfp_http_last.insert("x-forwarded-proto", "https, http".parse().unwrap());
        assert!(!is_https_request(
            &xfp_http_last,
            trusted_peer,
            &trusted,
            false
        ));

        let mut xfp_blocks_forwarded = HeaderMap::new();
        xfp_blocks_forwarded.insert("x-forwarded-proto", "http".parse().unwrap());
        xfp_blocks_forwarded.insert("forwarded", "proto=https".parse().unwrap());
        assert!(!is_https_request(
            &xfp_blocks_forwarded,
            trusted_peer,
            &trusted,
            false
        ));

        let mut xfp_https_last = HeaderMap::new();
        xfp_https_last.insert("x-forwarded-proto", "http, https".parse().unwrap());
        assert!(is_https_request(
            &xfp_https_last,
            trusted_peer,
            &trusted,
            false
        ));

        let mut fwd_no_fallback = HeaderMap::new();
        fwd_no_fallback.insert(
            "forwarded",
            "host=evil.com;proto=https, for=1.2.3.4".parse().unwrap(),
        );
        assert_eq!(forwarded_param(&fwd_no_fallback, "host"), None);
        assert_eq!(forwarded_param(&fwd_no_fallback, "proto"), None);
        assert!(!is_https_request(
            &fwd_no_fallback,
            trusted_peer,
            &trusted,
            false
        ));
        assert_eq!(
            extract_request_authority(&fwd_no_fallback, trusted_peer, &trusted),
            None
        );

        let mut fwd_rightmost_present = HeaderMap::new();
        fwd_rightmost_present.insert(
            "forwarded",
            "host=evil.com, for=1.2.3.4;host=real.example;proto=https"
                .parse()
                .unwrap(),
        );
        assert_eq!(
            forwarded_param(&fwd_rightmost_present, "host").as_deref(),
            Some("real.example")
        );
        assert_eq!(
            forwarded_param(&fwd_rightmost_present, "proto").as_deref(),
            Some("https")
        );

        let mut fwd_multi = HeaderMap::new();
        fwd_multi.append("forwarded", "host=evil.com;proto=https".parse().unwrap());
        fwd_multi.append("forwarded", "for=1.2.3.4,   ".parse().unwrap());
        assert_eq!(forwarded_param(&fwd_multi, "host"), None);
        assert_eq!(forwarded_param(&fwd_multi, "proto"), None);

        let mut fwd_empty_last = HeaderMap::new();
        fwd_empty_last.append(
            "forwarded",
            "host=real.example;proto=https".parse().unwrap(),
        );
        fwd_empty_last.append("forwarded", "   ,  ".parse().unwrap());
        assert_eq!(
            forwarded_param(&fwd_empty_last, "host").as_deref(),
            Some("real.example")
        );
        assert_eq!(
            forwarded_param(&fwd_empty_last, "proto").as_deref(),
            Some("https")
        );
    }
}
