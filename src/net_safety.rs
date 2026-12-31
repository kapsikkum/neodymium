use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use thiserror::Error;
use url::{Host, Url};

/// Errors returned when validating URLs, IP addresses, or DNS resolutions for SSRF safety.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum NetSafetyError {
    #[error("invalid url {url:?}: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("disallowed url scheme: {0}")]
    DisallowedScheme(String),
    #[error("url host must not be empty")]
    EmptyHost,
    #[error("disallowed host: {0}")]
    DisallowedHost(String),
    #[error("resolved to non-public ip address: {0}")]
    NonPublicIp(IpAddr),
    #[error("dns resolution failed for {host:?}: {reason}")]
    DnsResolutionFailed { host: String, reason: String },
    #[error("dns resolution returned no addresses for {0:?}")]
    NoResolvedAddresses(String),
}

/// Return `true` only if `ip` is globally routable on the public internet.
///
/// Rejects RFC1918, loopback, link-local, CGNAT, documentation, multicast,
/// reserved/broadcast, ULA, unspecified, and non-public IPv4-mapped IPv6 addresses.
pub fn is_globally_routable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_globally_routable_ipv4(v4),
        IpAddr::V6(v6) => is_globally_routable_ipv6(v6),
    }
}

fn is_globally_routable_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let blocked = a == 0 // 0.0.0.0/8 ("this network" / unspecified)
        || a == 10 // 10.0.0.0/8 (RFC1918)
        || (a == 100 && (64..=127).contains(&b)) // 100.64.0.0/10 (CGNAT)
        || a == 127 // 127.0.0.0/8 (loopback)
        || (a == 169 && b == 254) // 169.254.0.0/16 (link-local / cloud metadata)
        || (a == 172 && (16..=31).contains(&b)) // 172.16.0.0/12 (RFC1918)
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 (IETF protocol assignments)
        || (a == 192 && b == 0 && c == 2) // 192.0.2.0/24 (TEST-NET-1)
        || (a == 192 && b == 168) // 192.168.0.0/16 (RFC1918)
        || (a == 198 && (18..=19).contains(&b)) // 198.18.0.0/15 (benchmarking)
        || (a == 198 && b == 51 && c == 100) // 198.51.100.0/24 (TEST-NET-2)
        || (a == 203 && b == 0 && c == 113) // 203.0.113.0/24 (TEST-NET-3)
        || a >= 224; // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved/broadcast)
    !blocked
}

fn is_globally_routable_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped_v4) = ip.to_ipv4_mapped() {
        return is_globally_routable_ipv4(mapped_v4);
    }

    let segs = ip.segments();
    let blocked = ip.is_unspecified() // ::
        || ip.is_loopback() // ::1
        || ip.is_multicast() // ff00::/8
        || segs[0..6] == [0; 6] // ::/96 (deprecated IPv4-compatible)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0; 4]) // 64:ff9b::/96 (NAT64 well-known)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001) // 64:ff9b:1::/48 (NAT64 local-use)
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0) // 100::/64 (discard-only)
        || (segs[0] == 0x2001 && segs[1] == 0x0000) // 2001::/32 (Teredo)
        || (segs[0] == 0x2001 && segs[1] == 0x0002 && segs[2] == 0x0000) // 2001:2::/48 (benchmarking)
        || (segs[0] == 0x2001 && segs[1] == 0x0db8) // 2001:db8::/32 (documentation)
        || segs[0] == 0x2002 // 2002::/16 (6to4)
        || (segs[0] & 0xfe00) == 0xfc00 // fc00::/7 (ULA)
        || (segs[0] & 0xffc0) == 0xfe80 // fe80::/10 (link-local)
        || (segs[0] & 0xffc0) == 0xfec0; // fec0::/10 (site-local)
    !blocked
}

fn is_link_local_or_metadata_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 0 // 0.0.0.0/8 (unspecified / "this network")
        || (a == 169 && b == 254) // 169.254.0.0/16 (link-local / cloud metadata)
        || ip.is_multicast() // 224.0.0.0/4
}

fn is_link_local_or_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_link_local_or_metadata_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return is_link_local_or_metadata_ipv4(mapped_v4);
            }
            let segs = v6.segments();
            v6.is_unspecified() // ::
                || v6.is_multicast() // ff00::/8
                || (segs[0] & 0xffc0) == 0xfe80 // fe80::/10 (link-local)
                || (segs[0..6] == [0; 6] && !v6.is_loopback()) // deprecated IPv4-compatible ::/96
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) // AWS EC2 IPv6 IMDS (fd00:ec2::254)
        }
    }
}

pub(crate) fn is_disallowed_hostname(host: &str) -> bool {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
}

fn is_disallowed_sidecar_hostname(host: &str) -> bool {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    normalized == "metadata.google.internal"
        || normalized.ends_with(".metadata.google.internal")
        || normalized == "metadata.goog"
}

/// Redact credentials and query parameters from a URL string for safe logging and errors.
pub fn redact_url_for_log(raw: &str) -> String {
    let trimmed = raw.trim();
    match Url::parse(trimmed) {
        Ok(mut url) => {
            let had_user = !url.username().is_empty();
            let had_pass = url.password().is_some();
            if had_user && url.set_username("").is_err() {
                return "<redacted-url>".to_string();
            }
            if had_pass && url.set_password(None).is_err() {
                return "<redacted-url>".to_string();
            }
            url.set_query(None);
            url.to_string()
        }
        Err(_) if trimmed.contains('@') || trimmed.contains('?') => "<redacted-url>".to_string(),
        Err(_) => trimmed.to_string(),
    }
}

fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

/// Validate that `raw_url` is an `http` or `https` URL targeting a public host.
pub fn validate_public_url(raw_url: &str) -> Result<Url, NetSafetyError> {
    let trimmed = raw_url.trim();
    let url = Url::parse(trimmed).map_err(|err| NetSafetyError::InvalidUrl {
        url: redact_url_for_log(trimmed),
        reason: err.to_string(),
    })?;

    match url.scheme() {
        "http" | "https" => {}
        other => return Err(NetSafetyError::DisallowedScheme(other.to_string())),
    }

    let host = url.host().ok_or(NetSafetyError::EmptyHost)?;
    match host {
        Host::Ipv4(v4) => {
            let ip = IpAddr::V4(v4);
            if !is_globally_routable_ip(ip) {
                return Err(NetSafetyError::NonPublicIp(ip));
            }
        }
        Host::Ipv6(v6) => {
            let ip = IpAddr::V6(v6);
            if !is_globally_routable_ip(ip) {
                return Err(NetSafetyError::NonPublicIp(ip));
            }
        }
        Host::Domain(domain) => {
            let trimmed_domain = domain.trim_end_matches('.');
            if trimmed_domain.is_empty() {
                return Err(NetSafetyError::EmptyHost);
            }
            if is_disallowed_hostname(trimmed_domain) {
                return Err(NetSafetyError::DisallowedHost(domain.to_string()));
            }
            if let Ok(ip) = trimmed_domain.parse::<IpAddr>() {
                if !is_globally_routable_ip(ip) {
                    return Err(NetSafetyError::NonPublicIp(ip));
                }
            }
        }
    }

    Ok(url)
}

/// Resolve `host:port` and verify that at least one address exists and every
/// resolved IP is globally routable.
pub async fn resolve_and_validate_host(
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, NetSafetyError> {
    let clean_host = strip_ipv6_brackets(host.trim()).trim_end_matches('.');
    if clean_host.is_empty() {
        return Err(NetSafetyError::EmptyHost);
    }

    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        if !is_globally_routable_ip(ip) {
            return Err(NetSafetyError::NonPublicIp(ip));
        }
        return Ok(vec![SocketAddr::new(ip, port)]);
    }

    if is_disallowed_hostname(clean_host) {
        return Err(NetSafetyError::DisallowedHost(host.to_string()));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((clean_host, port))
        .await
        .map_err(|err| NetSafetyError::DnsResolutionFailed {
            host: host.to_string(),
            reason: err.to_string(),
        })?
        .collect();

    if addrs.is_empty() {
        return Err(NetSafetyError::NoResolvedAddresses(host.to_string()));
    }

    for addr in &addrs {
        if !is_globally_routable_ip(addr.ip()) {
            return Err(NetSafetyError::NonPublicIp(addr.ip()));
        }
    }

    Ok(addrs)
}

/// Resolve `host:port` for an admin-configured sidecar, allowing loopback/RFC1918/LAN
/// while rejecting link-local, cloud metadata, unspecified, and multicast addresses.
pub async fn resolve_and_validate_sidecar_host(
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, NetSafetyError> {
    let clean_host = strip_ipv6_brackets(host.trim()).trim_end_matches('.');
    if clean_host.is_empty() {
        return Err(NetSafetyError::EmptyHost);
    }

    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        if is_link_local_or_metadata_ip(ip) {
            return Err(NetSafetyError::NonPublicIp(ip));
        }
        return Ok(vec![SocketAddr::new(ip, port)]);
    }

    if is_disallowed_sidecar_hostname(clean_host) {
        return Err(NetSafetyError::DisallowedHost(host.to_string()));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((clean_host, port))
        .await
        .map_err(|err| NetSafetyError::DnsResolutionFailed {
            host: host.to_string(),
            reason: err.to_string(),
        })?
        .collect();

    if addrs.is_empty() {
        return Err(NetSafetyError::NoResolvedAddresses(host.to_string()));
    }

    for addr in &addrs {
        if is_link_local_or_metadata_ip(addr.ip()) {
            return Err(NetSafetyError::NonPublicIp(addr.ip()));
        }
    }

    Ok(addrs)
}

/// Validate an admin-configured proxy or sidecar (e.g. FlareSolverr) endpoint URL.
///
/// Permits `http`, `https`, `socks5`, and `socks5h` schemes, including LAN or
/// container hostnames and private IP addresses, while rejecting link-local,
/// cloud metadata, unspecified, and multicast targets.
pub fn validate_proxy_or_sidecar_url(raw_url: &str) -> Result<Url, NetSafetyError> {
    validate_sidecar_url_with_schemes(raw_url, true)
}

/// Validate an admin-configured FlareSolverr endpoint URL.
///
/// Permits only `http` and `https` schemes and applies the same link-local,
/// cloud metadata, unspecified, and multicast rejections as [`validate_proxy_or_sidecar_url`].
pub fn validate_flaresolverr_url(raw_url: &str) -> Result<Url, NetSafetyError> {
    validate_sidecar_url_with_schemes(raw_url, false)
}

fn validate_sidecar_url_with_schemes(
    raw_url: &str,
    allow_socks: bool,
) -> Result<Url, NetSafetyError> {
    let trimmed = raw_url.trim();
    let url = Url::parse(trimmed).map_err(|err| NetSafetyError::InvalidUrl {
        url: redact_url_for_log(trimmed),
        reason: err.to_string(),
    })?;

    match url.scheme() {
        "http" | "https" => {}
        "socks5" | "socks5h" if allow_socks => {}
        other => return Err(NetSafetyError::DisallowedScheme(other.to_string())),
    }

    let host = url.host().ok_or(NetSafetyError::EmptyHost)?;
    match host {
        Host::Ipv4(v4) => {
            let ip = IpAddr::V4(v4);
            if is_link_local_or_metadata_ip(ip) {
                return Err(NetSafetyError::NonPublicIp(ip));
            }
        }
        Host::Ipv6(v6) => {
            let ip = IpAddr::V6(v6);
            if is_link_local_or_metadata_ip(ip) {
                return Err(NetSafetyError::NonPublicIp(ip));
            }
        }
        Host::Domain(domain) => {
            let trimmed_domain = domain.trim_end_matches('.');
            if trimmed_domain.is_empty() {
                return Err(NetSafetyError::EmptyHost);
            }
            if is_disallowed_sidecar_hostname(trimmed_domain) {
                return Err(NetSafetyError::DisallowedHost(domain.to_string()));
            }
            if let Ok(ip) = trimmed_domain.parse::<IpAddr>() {
                if is_link_local_or_metadata_ip(ip) {
                    return Err(NetSafetyError::NonPublicIp(ip));
                }
            }
        }
    }

    Ok(url)
}

#[derive(Debug, Clone, Default)]
enum DnsPolicy {
    #[default]
    PublicOnly,
    PublicExceptSidecarHost(String),
    AllowSidecar,
    AllowPrivate,
}

fn normalize_host_for_policy(host: &str) -> String {
    strip_ipv6_brackets(host.trim())
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// DNS resolver for `reqwest::Client` that rejects non-public IP addresses on
/// hostname lookups unless explicitly constructed with `for_proxy_host()`,
/// `allow_sidecar()`, or `allow_private()`.
///
/// Note: `reqwest` bypasses DNS resolvers for raw IP literals, so callers
/// should also validate initial request URLs and redirect targets with
/// [`validate_public_url`].
#[derive(Debug, Clone, Default)]
pub struct SafeDnsResolver {
    policy: DnsPolicy,
}

impl SafeDnsResolver {
    /// Construct a resolver that enforces public-IP checks on all resolutions.
    pub fn new() -> Self {
        Self {
            policy: DnsPolicy::PublicOnly,
        }
    }

    /// Construct a resolver that enforces public-IP checks on all lookups except
    /// `host`, which uses sidecar validation (allowing loopback/RFC1918/LAN
    /// while blocking link-local, cloud metadata, unspecified, and multicast targets).
    pub fn for_proxy_host(host: impl Into<String>) -> Self {
        let normalized = normalize_host_for_policy(&host.into());
        if normalized.is_empty() {
            Self::new()
        } else {
            Self {
                policy: DnsPolicy::PublicExceptSidecarHost(normalized),
            }
        }
    }

    /// Construct a resolver that permits loopback/RFC1918/LAN addresses while
    /// still blocking link-local, cloud metadata, unspecified, and multicast targets.
    pub fn allow_sidecar() -> Self {
        Self {
            policy: DnsPolicy::AllowSidecar,
        }
    }

    /// Construct a resolver that permits private and loopback addresses.
    ///
    /// Intended only for offline test harnesses such as `wiremock` on `127.0.0.1`.
    pub fn allow_private() -> Self {
        Self {
            policy: DnsPolicy::AllowPrivate,
        }
    }
}

impl Resolve for SafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let policy = self.policy.clone();
        let fut: Pin<Box<dyn Future<Output = _> + Send>> = Box::pin(async move {
            let addrs = match policy {
                DnsPolicy::AllowPrivate => {
                    let clean_host = strip_ipv6_brackets(host.trim()).trim_end_matches('.');
                    if clean_host.is_empty() {
                        return Err(Box::new(NetSafetyError::EmptyHost)
                            as Box<dyn std::error::Error + Send + Sync>);
                    }
                    if let Ok(ip) = clean_host.parse::<IpAddr>() {
                        vec![SocketAddr::new(ip, 0)]
                    } else {
                        let resolved: Vec<SocketAddr> = tokio::net::lookup_host((clean_host, 0))
                            .await
                            .map_err(|err| {
                                Box::new(NetSafetyError::DnsResolutionFailed {
                                    host: host.clone(),
                                    reason: err.to_string(),
                                })
                                    as Box<dyn std::error::Error + Send + Sync>
                            })?
                            .collect();
                        if resolved.is_empty() {
                            return Err(Box::new(NetSafetyError::NoResolvedAddresses(host))
                                as Box<dyn std::error::Error + Send + Sync>);
                        }
                        resolved
                    }
                }
                DnsPolicy::AllowSidecar => resolve_and_validate_sidecar_host(&host, 0)
                    .await
                    .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?,
                DnsPolicy::PublicExceptSidecarHost(allowed_host) => {
                    if normalize_host_for_policy(&host) == allowed_host {
                        resolve_and_validate_sidecar_host(&host, 0)
                            .await
                            .map_err(|err| {
                                Box::new(err) as Box<dyn std::error::Error + Send + Sync>
                            })?
                    } else {
                        resolve_and_validate_host(&host, 0).await.map_err(|err| {
                            Box::new(err) as Box<dyn std::error::Error + Send + Sync>
                        })?
                    }
                }
                DnsPolicy::PublicOnly => resolve_and_validate_host(&host, 0)
                    .await
                    .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?,
            };

            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        });
        fut
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn rejects_non_public_ipv4_ranges() {
        let blocked = [
            "0.0.0.0",
            "0.255.255.255",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.10",
            "203.0.113.42",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
        ];

        for raw in blocked {
            let ip: IpAddr = raw.parse().expect("valid ipv4");
            assert!(!is_globally_routable_ip(ip), "expected {raw} to be blocked");
        }
    }

    #[test]
    fn accepts_public_ipv4_addresses() {
        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "9.9.9.9",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "192.0.1.1",
            "192.0.3.1",
            "192.167.255.255",
            "192.169.0.1",
            "198.17.255.255",
            "198.20.0.1",
            "223.255.255.254",
        ];

        for raw in allowed {
            let ip: IpAddr = raw.parse().expect("valid ipv4");
            assert!(is_globally_routable_ip(ip), "expected {raw} to be allowed");
        }
    }

    #[test]
    fn validates_ipv6_and_mapped_ipv4_addresses() {
        let blocked = [
            "::",
            "::1",
            "ff02::1",
            "fe80::1",
            "febf::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "2001:db8::1",
            "::127.0.0.1",
            "::2",
            "64:ff9b::127.0.0.1",
            "64:ff9b::1.1.1.1",
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:2::1",
            "2002:7f00:1::1",
            "fec0::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:169.254.169.254",
            "::ffff:192.168.1.1",
            "::ffff:100.64.0.1",
        ];

        for raw in blocked {
            let ip: IpAddr = raw.parse().expect("valid ipv6");
            assert!(!is_globally_routable_ip(ip), "expected {raw} to be blocked");
        }

        let allowed = [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "::ffff:1.1.1.1",
            "::ffff:8.8.8.8",
        ];

        for raw in allowed {
            let ip: IpAddr = raw.parse().expect("valid ipv6");
            assert!(is_globally_routable_ip(ip), "expected {raw} to be allowed");
        }
    }

    #[test]
    fn validates_public_urls_and_rejects_internal_targets() {
        assert!(validate_public_url("https://example.com/path?q=1").is_ok());
        assert!(validate_public_url("http://1.1.1.1:8080/api").is_ok());
        assert!(validate_public_url("https://[2606:4700:4700::1111]/").is_ok());

        let rejected = [
            "ftp://example.com/file",
            "file:///etc/passwd",
            "gopher://example.com/",
            "javascript:alert(1)",
            "http://localhost/admin",
            "http://LOCALHOST./admin",
            "http://api.localhost/v1",
            "http://printer.local/",
            "http://metadata.google.internal/",
            "http://127.0.0.1:4000/",
            "http://2130706433/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://10.0.0.1/",
            "",
        ];

        for raw in rejected {
            assert!(
                validate_public_url(raw).is_err(),
                "expected {raw:?} to be rejected"
            );
        }
    }

    #[test]
    fn validates_proxy_and_sidecar_urls() {
        let allowed = [
            "http://127.0.0.1:8191/v1",
            "https://flaresolverr.local:8191/v1",
            "http://192.168.1.50:8080",
            "http://proxy.internal:3128",
            "socks5://10.0.0.2:1080",
            "socks5h://gluetun:1080",
        ];
        for raw in allowed {
            assert!(
                validate_proxy_or_sidecar_url(raw).is_ok(),
                "expected {raw:?} to be allowed"
            );
        }

        let rejected = [
            "ftp://127.0.0.1:21",
            "file:///tmp/sock",
            "socks4://127.0.0.1:1080",
            "socks5:///no-host",
            "http://",
            "http://169.254.169.254/latest/meta-data/",
            "http://[fe80::1]:8191/v1",
            "http://0.0.0.0:8191/v1",
            "http://[::]:8191/v1",
            "http://224.0.0.1:8191/v1",
            "http://[ff02::1]:8191/v1",
            "http://[::ffff:169.254.169.254]/v1",
            "http://[fd00:ec2::254]/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "not a url",
        ];
        for raw in rejected {
            assert!(
                validate_proxy_or_sidecar_url(raw).is_err(),
                "expected {raw:?} to be rejected"
            );
        }
    }

    #[test]
    fn validates_flaresolverr_urls_and_redacts_secrets() {
        assert!(validate_flaresolverr_url("http://127.0.0.1:8191/v1").is_ok());
        assert!(validate_flaresolverr_url("https://flaresolverr.local:8191/v1").is_ok());
        for bad in [
            "socks5://127.0.0.1:1080",
            "socks5h://gluetun:1080",
            "http://169.254.169.254/v1",
            "http://metadata.google.internal/v1",
            "http://[fe80::1]:8191/v1",
            "http://[fd00:ec2::254]/v1",
            "http://0.0.0.0:8191/v1",
        ] {
            assert!(
                validate_flaresolverr_url(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }

        assert_eq!(
            redact_url_for_log("http://alice:s3cr3t@example.com:8080/search?apikey=xyz&q=dune"),
            "http://example.com:8080/search"
        );
        assert_eq!(
            redact_url_for_log("socks5://user:pass@gluetun:1080"),
            "socks5://gluetun:1080"
        );
        assert_eq!(
            redact_url_for_log("not a url?token=secret"),
            "<redacted-url>"
        );
        assert_eq!(redact_url_for_log("not a url@host"), "<redacted-url>");
        assert_eq!(redact_url_for_log("plain-error"), "plain-error");
    }

    #[tokio::test]
    async fn resolve_and_validate_sidecar_host_blocks_metadata_and_allows_loopback() {
        assert!(resolve_and_validate_sidecar_host("127.0.0.1", 8191)
            .await
            .is_ok());
        for bad in [
            "169.254.169.254",
            "[fe80::1]",
            "0.0.0.0",
            "[::]",
            "224.0.0.1",
            "fd00:ec2::254",
            "metadata.google.internal",
        ] {
            assert!(
                resolve_and_validate_sidecar_host(bad, 80).await.is_err(),
                "expected {bad:?} to be blocked"
            );
        }
    }

    #[tokio::test]
    async fn resolve_and_validate_host_blocks_loopback_and_localhost() {
        assert!(matches!(
            resolve_and_validate_host("127.0.0.1", 80).await,
            Err(NetSafetyError::NonPublicIp(_))
        ));
        assert!(matches!(
            resolve_and_validate_host("[::1]", 80).await,
            Err(NetSafetyError::NonPublicIp(_))
        ));
        assert!(matches!(
            resolve_and_validate_host("localhost", 80).await,
            Err(NetSafetyError::DisallowedHost(_))
        ));

        let public = resolve_and_validate_host("1.1.1.1", 443)
            .await
            .expect("public ip should pass");
        assert_eq!(public, vec!["1.1.1.1:443".parse().unwrap()]);
    }

    #[tokio::test]
    async fn safe_dns_resolver_blocks_private_by_default_and_allows_in_test_mode() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        // Raw IP literals bypass reqwest DNS resolvers and must be rejected by validate_public_url.
        assert!(matches!(
            validate_public_url(&server.uri()),
            Err(NetSafetyError::NonPublicIp(_))
        ));

        // Hostname requests go through SafeDnsResolver and are blocked in strict mode.
        let localhost_uri = server.uri().replace("127.0.0.1", "localhost");
        let strict_client = reqwest::Client::builder()
            .dns_resolver(Arc::new(SafeDnsResolver::new()))
            .build()
            .expect("build strict client");
        let strict_res = strict_client.get(&localhost_uri).send().await;
        assert!(
            strict_res.is_err(),
            "strict resolver must block localhost via reqwest"
        );

        // Test resolver trait directly for strict rejection on localhost and loopback literal.
        let strict_resolver = SafeDnsResolver::new();
        let localhost_name: Name = "localhost".parse().expect("valid dns name");
        assert!(strict_resolver.resolve(localhost_name).await.is_err());
        let loopback_name: Name = "127.0.0.1".parse().expect("valid ip name");
        assert!(strict_resolver.resolve(loopback_name).await.is_err());

        // Offline test harness mode allows loopback via both hostname and IP literal.
        let test_client = reqwest::Client::builder()
            .dns_resolver(Arc::new(SafeDnsResolver::allow_private()))
            .build()
            .expect("build test client");
        let resp = test_client
            .get(&localhost_uri)
            .send()
            .await
            .expect("allow_private should reach wiremock via localhost");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let resp_ip = test_client
            .get(server.uri())
            .send()
            .await
            .expect("allow_private should reach wiremock via ip");
        assert_eq!(resp_ip.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn safe_dns_resolver_for_proxy_host_only_relaxes_matching_host() {
        let resolver = SafeDnsResolver::for_proxy_host("LOCALHOST.");

        let allowed_name: Name = "localhost".parse().expect("valid dns name");
        let addrs: Vec<SocketAddr> = resolver
            .resolve(allowed_name)
            .await
            .expect("configured proxy host localhost should resolve")
            .collect();
        assert!(!addrs.is_empty());

        let allowed_trailing: Name = "localhost.".parse().expect("valid dns name");
        assert!(resolver.resolve(allowed_trailing).await.is_ok());

        for blocked in [
            "api.localhost",
            "other.local",
            "127.0.0.1",
            "metadata.google.internal",
        ] {
            let name: Name = blocked.parse().expect("valid host");
            assert!(
                resolver.resolve(name).await.is_err(),
                "expected {blocked:?} to be rejected by proxy-host resolver"
            );
        }

        let metadata_resolver = SafeDnsResolver::for_proxy_host("metadata.google.internal");
        let meta_name: Name = "metadata.google.internal".parse().expect("valid dns name");
        assert!(metadata_resolver.resolve(meta_name).await.is_err());

        let empty_resolver = SafeDnsResolver::for_proxy_host("");
        let localhost_name: Name = "localhost".parse().expect("valid dns name");
        assert!(empty_resolver.resolve(localhost_name).await.is_err());
    }
}
