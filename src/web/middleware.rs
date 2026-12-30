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
use crate::db::{ApiKeyRecord, SessionRecord, UserRecord};
use crate::net_safety;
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

/// Detect whether the request arrived over HTTPS via `X-Forwarded-Proto: https`.
pub fn is_https_request(headers: &HeaderMap) -> bool {
    let Some(raw) = headers
        .get(&HEADER_X_FORWARDED_PROTO)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    raw.split(',')
        .next()
        .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"))
}

/// Derive base URL (`http(s)://host`) from request headers for absolute links.
pub fn request_base_url(headers: &HeaderMap) -> String {
    let scheme = if is_https_request(headers) {
        "https"
    } else {
        "http"
    };
    let host = headers
        .get(&HEADER_X_FORWARDED_HOST)
        .or_else(|| headers.get(HOST))
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("localhost:4000");
    format!("{scheme}://{host}")
}

/// Build a `Set-Cookie` header value for an authenticated `nd_session` cookie.
pub fn build_session_cookie(raw_token: &str, headers: &HeaderMap) -> HeaderValue {
    let cookie = Cookie::build((SESSION_COOKIE_NAME, raw_token.to_string()))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https_request(headers))
        .max_age(cookie::time::Duration::seconds(SESSION_TTL_SECS))
        .build();
    HeaderValue::from_str(&cookie.to_string()).unwrap_or_else(|_| {
        HeaderValue::from_static("nd_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
    })
}

/// Build a `Set-Cookie` header value clearing `nd_session`.
pub fn build_clear_session_cookie(headers: &HeaderMap) -> HeaderValue {
    let cookie = Cookie::build((SESSION_COOKIE_NAME, ""))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https_request(headers))
        .max_age(cookie::time::Duration::seconds(0))
        .build();
    HeaderValue::from_str(&cookie.to_string()).unwrap_or_else(|_| {
        HeaderValue::from_static("nd_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
    })
}

/// Extract the best-effort client IP from `ConnectInfo` and proxy headers, defaulting to `127.0.0.1`.
pub fn extract_client_ip(headers: &HeaderMap, connect_info: Option<SocketAddr>) -> IpAddr {
    if let Some(addr) = connect_info {
        let peer_ip = addr.ip();
        if net_safety::is_globally_routable_ip(peer_ip) {
            return peer_ip;
        }
    }

    if let Some(xff) = headers
        .get(&HEADER_X_FORWARDED_FOR)
        .and_then(|v| v.to_str().ok())
    {
        for part in xff.split(',') {
            if let Ok(ip) = part.trim().parse::<IpAddr>() {
                return ip;
            }
        }
    }

    if let Some(real_ip) = headers
        .get(&HEADER_X_REAL_IP)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return real_ip;
    }

    connect_info
        .map(|addr| addr.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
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
pub async fn require_ui_action(state: &AppState, headers: &HeaderMap) -> Result<UiAuth, ApiError> {
    let auth = require_ui_read(state, headers).await?;
    if let UiAuth::Session { ref session, .. } = auth {
        verify_origin_against_host(headers)?;
        verify_session_csrf(session, headers)?;
    } else if matches!(auth, UiAuth::Public) {
        verify_origin_against_host(headers)?;
    }
    Ok(auth)
}

/// Enforce admin authentication via admin session cookie (with CSRF check on mutations) or
/// `Admin`-scoped API key (CSRF exempt).
pub async fn require_admin(
    state: &AppState,
    headers: &HeaderMap,
    check_csrf: bool,
) -> Result<AdminAuth, ApiError> {
    if let Some((session, user)) = extract_session(state, headers).await? {
        if !user.role.eq_ignore_ascii_case("admin") {
            return Err(ApiError::forbidden("admin role required"));
        }
        if check_csrf {
            verify_origin_against_host(headers)?;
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

/// Verify `Origin` header matches `Host` / `X-Forwarded-Host` whenever `Origin` is present.
pub fn verify_origin_against_host(headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(origin_raw) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return Ok(());
    };
    let Ok(origin_url) = Url::parse(origin_raw.trim()) else {
        return Err(ApiError::forbidden("invalid Origin header"));
    };
    let Some(origin_host) = origin_url.host_str() else {
        return Err(ApiError::forbidden("Origin header missing host"));
    };
    let origin_authority = match origin_url.port() {
        Some(port) => format!("{origin_host}:{port}"),
        None => origin_host.to_string(),
    };

    let expected_host = headers
        .get(&HEADER_X_FORWARDED_HOST)
        .or_else(|| headers.get(HOST))
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match expected_host {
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
