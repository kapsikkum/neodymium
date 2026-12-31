use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, USER_AGENT};
use reqwest::{redirect, Client, Method, Proxy, Response};
use serde::Deserialize;
use serde_json::json;

use crate::db::{DbError, Store};
use crate::net_safety::{self, SafeDnsResolver};
use crate::sites::schema::{NetworkConfig, SiteError};

/// Hard maximum HTTP response body size (4 MiB).
pub const MAX_RESPONSE_BODY_BYTES: usize = 4 * 1024 * 1024;

const MAX_REDIRECT_HOPS: usize = 5;
const MAX_PROXY_CLIENTS: usize = 32;
const MAX_PREALLOC_BODY_BYTES: usize = 256 * 1024;
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (compatible; Neodymium/0.1; +https://github.com/neodymium)";

/// Global network settings loaded from `app_settings`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkSettings {
    pub global_proxy: Option<String>,
    pub default_flaresolverr_url: Option<String>,
}

impl NetworkSettings {
    /// Load `global_proxy` and `default_flaresolverr_url` from the store's `app_settings`.
    pub fn load(store: &Store) -> Result<Self, DbError> {
        let global_proxy = store
            .get_app_setting("global_proxy")?
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let default_flaresolverr_url = store
            .get_app_setting("default_flaresolverr_url")?
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        Ok(Self {
            global_proxy,
            default_flaresolverr_url,
        })
    }
}

#[derive(Debug, Deserialize)]
struct FlareSolverrResponse {
    status: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    solution: Option<FlareSolverrSolution>,
}

#[derive(Debug, Deserialize)]
struct FlareSolverrSolution {
    #[serde(default)]
    response: String,
}

#[derive(Default)]
struct ProxyClientCache {
    map: HashMap<String, Client>,
    order: VecDeque<String>,
}

/// SSRF-hardened HTTP client supporting direct fetches, per-site/global proxies, and FlareSolverr.
#[derive(Clone)]
pub struct SiteHttpClient {
    allow_private: bool,
    direct_client: Client,
    sidecar_client: Client,
    proxy_clients: Arc<RwLock<ProxyClientCache>>,
}

impl Default for SiteHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl SiteHttpClient {
    /// Construct a production SSRF-hardened client that blocks non-public IPs and redirects.
    pub fn new() -> Self {
        Self::build(false)
    }

    /// Construct a test client permitting loopback/private addresses (for `wiremock` tests only).
    pub fn new_allow_private() -> Self {
        Self::build(true)
    }

    fn build(allow_private: bool) -> Self {
        let direct_client =
            build_client(allow_private, None).expect("failed to build direct reqwest client");
        let sidecar_client = Client::builder()
            .dns_resolver(Arc::new(SafeDnsResolver::allow_sidecar()))
            .redirect(redirect::Policy::none())
            .build()
            .expect("failed to build flaresolverr sidecar reqwest client");

        Self {
            allow_private,
            direct_client,
            sidecar_client,
            proxy_clients: Arc::new(RwLock::new(ProxyClientCache::default())),
        }
    }

    /// Fetch text from `url` with zero retries, SSRF enforcement, and a 4 MiB body cap.
    pub async fn fetch_text(
        &self,
        url: &str,
        method: &str,
        headers: &HashMap<String, String>,
        timeout_secs: u64,
        network: &NetworkConfig,
        settings: &NetworkSettings,
    ) -> Result<String, SiteError> {
        let safe_url = net_safety::redact_url_for_log(url);
        let parsed_target = if !self.allow_private {
            Some(
                net_safety::validate_public_url(url)
                    .map_err(|err| SiteError::Http(format!("blocked target url: {err}")))?,
            )
        } else {
            None
        };

        if let Some(fs) = network.flaresolverr.as_ref().filter(|fs| fs.enabled) {
            return self
                .fetch_via_flaresolverr(
                    url,
                    parsed_target.as_ref(),
                    method,
                    headers,
                    fs.url.as_deref(),
                    fs.max_timeout_ms,
                    timeout_secs,
                    settings,
                )
                .await;
        }

        let proxy_url =
            resolve_proxy_url(network.proxy.as_deref(), settings.global_proxy.as_deref());
        let client = match proxy_url {
            Some(proxy) => self.get_or_build_proxy_client(proxy)?,
            None => self.direct_client.clone(),
        };

        let parsed_method = Method::from_bytes(method.trim().to_ascii_uppercase().as_bytes())
            .map_err(|err| SiteError::Http(format!("invalid http method {method:?}: {err}")))?;
        let header_map = build_header_map(headers)?;

        let resp = client
            .request(parsed_method, url)
            .headers(header_map)
            .timeout(Duration::from_secs(timeout_secs.max(1)))
            .send()
            .await
            .map_err(|err| {
                SiteError::Http(format!(
                    "request failed for {safe_url}: {}",
                    err.without_url()
                ))
            })?;

        let status = resp.status();
        if !status.is_success() {
            return Err(SiteError::Http(format!("http {status} from {safe_url}")));
        }

        read_body_capped(resp, &safe_url).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_via_flaresolverr(
        &self,
        target_url: &str,
        parsed_target: Option<&url::Url>,
        method: &str,
        headers: &HashMap<String, String>,
        site_fs_url: Option<&str>,
        max_timeout_ms: u64,
        timeout_secs: u64,
        settings: &NetworkSettings,
    ) -> Result<String, SiteError> {
        let safe_target = net_safety::redact_url_for_log(target_url);
        let upper_method = method.trim().to_ascii_uppercase();
        if upper_method != "GET" {
            return Err(SiteError::Http(format!(
                "flaresolverr does not support http method {upper_method:?}; only GET is supported"
            )));
        }
        if !headers.is_empty() {
            tracing::warn!(
                url = %safe_target,
                count = headers.len(),
                "flaresolverr v3 ignores custom request headers"
            );
        }

        if let Some(target) = parsed_target {
            let host = target.host_str().ok_or_else(|| {
                SiteError::Http(format!("blocked target url {safe_target}: missing host"))
            })?;
            let port = target.port_or_known_default().unwrap_or(80);
            net_safety::resolve_and_validate_host(host, port)
                .await
                .map_err(|err| {
                    SiteError::Http(format!("blocked flaresolverr target {safe_target}: {err}"))
                })?;
        }

        let fs_url = site_fs_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                settings
                    .default_flaresolverr_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .ok_or_else(|| {
                SiteError::Http("flaresolverr enabled but no endpoint url configured".to_string())
            })?;

        let safe_fs_url = net_safety::redact_url_for_log(fs_url);
        let parsed_fs = net_safety::validate_flaresolverr_url(fs_url).map_err(|err| {
            SiteError::Http(format!("invalid flaresolverr url {safe_fs_url}: {err}"))
        })?;
        let fs_host = parsed_fs.host_str().ok_or_else(|| {
            SiteError::Http(format!(
                "invalid flaresolverr url {safe_fs_url}: missing host"
            ))
        })?;
        let fs_port = parsed_fs.port_or_known_default().unwrap_or(80);
        net_safety::resolve_and_validate_sidecar_host(fs_host, fs_port)
            .await
            .map_err(|err| {
                SiteError::Http(format!(
                    "blocked flaresolverr endpoint {safe_fs_url}: {err}"
                ))
            })?;

        let payload = json!({
            "cmd": "request.get",
            "url": target_url,
            "maxTimeout": max_timeout_ms,
        });

        let http_timeout_secs = timeout_secs.max(max_timeout_ms.div_ceil(1000).saturating_add(5));
        let resp = self
            .sidecar_client
            .post(fs_url)
            .json(&payload)
            .timeout(Duration::from_secs(http_timeout_secs))
            .send()
            .await
            .map_err(|err| {
                SiteError::Http(format!(
                    "flaresolverr request failed for {safe_fs_url}: {}",
                    err.without_url()
                ))
            })?;

        let status = resp.status();
        if !status.is_success() {
            return Err(SiteError::Http(format!(
                "flaresolverr returned http {status} from {safe_fs_url}"
            )));
        }

        let body = read_body_capped(resp, &safe_fs_url).await?;
        let parsed: FlareSolverrResponse = serde_json::from_str(&body)
            .map_err(|err| SiteError::Parse(format!("invalid flaresolverr json: {err}")))?;
        if parsed.status != "ok" {
            return Err(SiteError::Http(format!(
                "flaresolverr status {:?}: {}",
                parsed.status, parsed.message
            )));
        }
        let solution = parsed.solution.ok_or_else(|| {
            SiteError::Parse("flaresolverr response missing solution".to_string())
        })?;
        Ok(solution.response)
    }

    fn get_or_build_proxy_client(&self, proxy_url: &str) -> Result<Client, SiteError> {
        let safe_proxy = net_safety::redact_url_for_log(proxy_url);
        net_safety::validate_proxy_or_sidecar_url(proxy_url)
            .map_err(|err| SiteError::Http(format!("invalid proxy url {safe_proxy}: {err}")))?;

        {
            let guard = self
                .proxy_clients
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(client) = guard.map.get(proxy_url) {
                return Ok(client.clone());
            }
        }

        let client = build_client(self.allow_private, Some(proxy_url))?;
        let mut guard = self
            .proxy_clients
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard.map.get(proxy_url) {
            return Ok(existing.clone());
        }
        while guard.map.len() >= MAX_PROXY_CLIENTS {
            let Some(oldest) = guard.order.pop_front() else {
                guard.map.clear();
                break;
            };
            guard.map.remove(&oldest);
        }
        guard.order.push_back(proxy_url.to_string());
        guard.map.insert(proxy_url.to_string(), client.clone());
        Ok(client)
    }
}

fn resolve_proxy_url<'a>(
    site_proxy: Option<&'a str>,
    global_proxy: Option<&'a str>,
) -> Option<&'a str> {
    let trimmed = site_proxy.map(str::trim).filter(|s| !s.is_empty())?;
    if trimmed.eq_ignore_ascii_case("global") {
        global_proxy.map(str::trim).filter(|s| !s.is_empty())
    } else {
        Some(trimmed)
    }
}

fn build_client(allow_private: bool, proxy_url: Option<&str>) -> Result<Client, SiteError> {
    let resolver = if allow_private {
        SafeDnsResolver::allow_private()
    } else if let Some(proxy_raw) = proxy_url {
        if let Some(proxy_host) = url::Url::parse(proxy_raw)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
        {
            SafeDnsResolver::for_proxy_host(proxy_host)
        } else {
            SafeDnsResolver::new()
        }
    } else {
        SafeDnsResolver::new()
    };

    let redirect_policy = redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECT_HOPS {
            return attempt.error("too many redirects (max 5)");
        }
        if !allow_private {
            if let Err(err) = net_safety::validate_public_url(attempt.url().as_str()) {
                return attempt.error(err);
            }
        }
        attempt.follow()
    });

    let mut builder = Client::builder()
        .dns_resolver(Arc::new(resolver))
        .redirect(redirect_policy)
        .user_agent(DEFAULT_USER_AGENT);

    if let Some(proxy_raw) = proxy_url {
        let safe_proxy = net_safety::redact_url_for_log(proxy_raw);
        let proxy = Proxy::all(proxy_raw).map_err(|err| {
            SiteError::Http(format!(
                "failed to configure proxy {safe_proxy:?}: {}",
                err.without_url()
            ))
        })?;
        builder = builder.proxy(proxy);
    }

    builder
        .build()
        .map_err(|err| SiteError::Http(format!("failed to build http client: {err}")))
}

fn build_header_map(headers: &HashMap<String, String>) -> Result<HeaderMap, SiteError> {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let h_name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|err| SiteError::Http(format!("invalid header name {name:?}: {err}")))?;
        let h_val = HeaderValue::from_str(value.trim())
            .map_err(|err| SiteError::Http(format!("invalid header value for {name:?}: {err}")))?;
        map.insert(h_name, h_val);
    }
    if !map.contains_key(USER_AGENT) {
        map.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    }
    Ok(map)
}

async fn read_body_capped(mut resp: Response, url: &str) -> Result<String, SiteError> {
    let safe_url = net_safety::redact_url_for_log(url);
    let mut initial_cap = 0usize;
    if let Some(len_hdr) = resp.headers().get(CONTENT_LENGTH) {
        if let Ok(len_str) = len_hdr.to_str() {
            if let Ok(len) = len_str.trim().parse::<u64>() {
                if len > MAX_RESPONSE_BODY_BYTES as u64 {
                    return Err(SiteError::Http(format!(
                        "response from {safe_url} exceeds 4 MiB limit ({len} bytes)"
                    )));
                }
                initial_cap = (len as usize).min(MAX_PREALLOC_BODY_BYTES);
            }
        }
    }

    let mut buf = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        SiteError::Http(format!(
            "failed reading response body from {safe_url}: {}",
            err.without_url()
        ))
    })? {
        if buf.len().saturating_add(chunk.len()) > MAX_RESPONSE_BODY_BYTES {
            return Err(SiteError::Http(format!(
                "response from {safe_url} exceeds 4 MiB limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }

    match String::from_utf8(buf) {
        Ok(s) => Ok(s),
        Err(err) => Ok(String::from_utf8_lossy(err.as_bytes()).into_owned()),
    }
}
