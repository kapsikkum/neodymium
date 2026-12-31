use std::net::IpAddr;

use url::{form_urlencoded, Host, Url};

use crate::net_safety;

/// Standard public BitTorrent trackers appended to synthesized magnet URIs.
pub const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://open.demonii.com:1337/announce",
];

const ZERO_HASH: &str = "0000000000000000000000000000000000000000";
const MAX_MAGNET_LEN: usize = 4096;
const MAX_DISPLAY_NAME_CHARS: usize = 256;
const MAX_TRACKERS: usize = 16;

/// RFC 3986 percent-encoding (spaces encoded as `%20`).
pub(crate) fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

/// `application/x-www-form-urlencoded` encoding (spaces encoded as `+`).
pub(crate) fn form_urlencode(input: &str) -> String {
    form_urlencoded::byte_serialize(input.as_bytes()).collect()
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => unreachable!(),
    }
}

/// Decode a 32-character RFC 4648 base32 BitTorrent v1 info-hash into 20 raw bytes.
pub fn decode_base32_btih(raw: &str) -> Option<[u8; 20]> {
    let cleaned = raw.trim().trim_end_matches('=');
    if cleaned.len() != 32 {
        return None;
    }

    let mut out = [0u8; 20];
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;
    let mut idx = 0usize;

    for byte in cleaned.bytes() {
        let val = match byte.to_ascii_uppercase() {
            b'A'..=b'Z' => (byte.to_ascii_uppercase() - b'A') as u32,
            b'2'..=b'7' => (byte - b'2' + 26) as u32,
            _ => return None,
        };
        buffer = (buffer << 5) | val;
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            if idx >= out.len() {
                return None;
            }
            out[idx] = ((buffer >> bits_left) & 0xff) as u8;
            idx += 1;
        }
    }

    if idx == 20 && bits_left == 0 {
        Some(out)
    } else {
        None
    }
}

/// Normalize a raw v1 BTIH (40-char hex or 32-char base32) to lowercase 40-char hex.
///
/// Rejects the all-zero placeholder hash returned by APIs such as TPB when empty.
pub fn normalize_btih(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let lower = trimmed.to_ascii_lowercase();
        if lower == ZERO_HASH {
            return None;
        }
        return Some(lower);
    }

    let decoded = decode_base32_btih(trimmed)?;
    let lower = hex::encode(decoded);
    if lower == ZERO_HASH {
        return None;
    }
    Some(lower)
}

/// Extract a normalized 40-character lowercase hex info-hash from a `magnet:` URI.
///
/// Handles both 40-character hex and 32-character base32 `xt=urn:btih:...` values.
pub fn extract_infohash(magnet_url: &str) -> Option<String> {
    let trimmed = magnet_url.trim();
    if !trimmed.to_ascii_lowercase().starts_with("magnet:?") {
        return None;
    }
    let query = &trimmed["magnet:?".len()..];
    for part in query.split(['&', ';']) {
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("xt") {
            continue;
        }
        let val_trimmed = val.trim();
        if let Some(orig_btih) = val_trimmed
            .get(..9)
            .filter(|prefix| prefix.eq_ignore_ascii_case("urn:btih:"))
            .map(|_| &val_trimmed[9..])
        {
            if let Some(hash) = normalize_btih(orig_btih) {
                return Some(hash);
            }
        }
    }
    None
}

fn sanitize_display_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DISPLAY_NAME_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn is_valid_public_tracker(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Ok(url) = Url::parse(trimmed) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https" | "udp") {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.host() {
        Some(Host::Ipv4(v4)) => net_safety::is_globally_routable_ip(IpAddr::V4(v4)),
        Some(Host::Ipv6(v6)) => net_safety::is_globally_routable_ip(IpAddr::V6(v6)),
        Some(Host::Domain(domain)) => {
            let trimmed_domain = domain.trim_end_matches('.');
            if trimmed_domain.is_empty() || net_safety::is_disallowed_hostname(trimmed_domain) {
                return false;
            }
            if let Ok(ip) = trimmed_domain.parse::<IpAddr>() {
                return net_safety::is_globally_routable_ip(ip);
            }
            true
        }
        None => false,
    }
}

fn sanitize_magnet_uri(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_MAGNET_LEN || trimmed.chars().any(char::is_control) {
        return None;
    }
    if !trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("magnet:?"))
    {
        return None;
    }

    let query = &trimmed[8..];
    let mut infohash: Option<String> = None;
    let mut display_name: Option<String> = None;
    let mut trackers: Vec<String> = Vec::new();

    for part in query.split(['&', ';']) {
        let Some((raw_key, raw_val)) = part.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        match key.as_str() {
            "xt" if infohash.is_none() => {
                let val_trimmed = raw_val.trim();
                if let Some(btih) = val_trimmed
                    .get(..9)
                    .filter(|prefix| prefix.eq_ignore_ascii_case("urn:btih:"))
                    .map(|_| &val_trimmed[9..])
                {
                    infohash = normalize_btih(btih);
                }
            }
            "dn" if display_name.is_none() => {
                if let Some((_, decoded)) = form_urlencoded::parse(part.as_bytes()).next() {
                    display_name = sanitize_display_name(&decoded);
                }
            }
            "tr" if trackers.len() < MAX_TRACKERS => {
                if let Some((_, decoded)) = form_urlencoded::parse(part.as_bytes()).next() {
                    let candidate = decoded.trim();
                    if is_valid_public_tracker(candidate)
                        && !trackers.iter().any(|t| t == candidate)
                    {
                        trackers.push(candidate.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    let hash = infohash?;
    let mut uri = format!("magnet:?xt=urn:btih:{hash}");
    if let Some(dn) = display_name {
        let encoded_dn = percent_encode(&dn);
        if uri.len() + 4 + encoded_dn.len() <= MAX_MAGNET_LEN {
            uri.push_str("&dn=");
            uri.push_str(&encoded_dn);
        }
    }
    for tracker in trackers {
        let encoded_tr = percent_encode(&tracker);
        if uri.len() + 4 + encoded_tr.len() > MAX_MAGNET_LEN {
            break;
        }
        uri.push_str("&tr=");
        uri.push_str(&encoded_tr);
    }

    Some((hash, uri))
}

/// Build a full magnet URI with URL-encoded display name and standard public trackers.
pub fn build_magnet_url(infohash: &str, name: &str) -> String {
    let norm = normalize_btih(infohash).unwrap_or_else(|| infohash.trim().to_ascii_lowercase());
    let mut uri = format!("magnet:?xt=urn:btih:{norm}");
    if let Some(dn) = sanitize_display_name(name) {
        uri.push_str("&dn=");
        uri.push_str(&percent_encode(&dn));
    }
    for tracker in DEFAULT_TRACKERS {
        uri.push_str("&tr=");
        uri.push_str(&percent_encode(tracker));
    }
    uri
}

/// Resolve `(magnet_hash_40hex, magnet_url)` from optional scraped magnet URI and/or hash.
///
/// Rejects control characters and magnets exceeding 4096 bytes, and rebuilds a canonical
/// magnet URI retaining only `xt=urn:btih:<hash>`, sanitized bounded `dn`, and validated
/// public `http`/`https`/`udp` `tr` parameters.
pub fn ensure_magnet(
    magnet_url: Option<&str>,
    magnet_hash: Option<&str>,
    name: &str,
) -> Option<(String, String)> {
    if let Some(url) = magnet_url.map(str::trim).filter(|s| !s.is_empty()) {
        if url.len() > MAX_MAGNET_LEN || url.chars().any(char::is_control) {
            return None;
        }
        if let Some(sanitized) = sanitize_magnet_uri(url) {
            return Some(sanitized);
        }
        if let Some(hash) = normalize_btih(url) {
            return Some((hash.clone(), build_magnet_url(&hash, name)));
        }
    }

    if let Some(raw_hash) = magnet_hash.map(str::trim).filter(|s| !s.is_empty()) {
        if raw_hash.chars().any(char::is_control) {
            return None;
        }
        if let Some(hash) = normalize_btih(raw_hash) {
            return Some((hash.clone(), build_magnet_url(&hash, name)));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn ensure_magnet_rejects_control_chars_and_oversized_inputs() {
        let with_nl = format!("magnet:?xt=urn:btih:{HASH}&dn=ok\r\nevil");
        assert!(ensure_magnet(Some(&with_nl), None, "ok").is_none());
        let with_nul = format!("magnet:?xt=urn:btih:{HASH}&dn=ok\0");
        assert!(ensure_magnet(Some(&with_nul), None, "ok").is_none());

        let huge = format!(
            "magnet:?xt=urn:btih:{HASH}&dn={}",
            "a".repeat(MAX_MAGNET_LEN)
        );
        assert!(ensure_magnet(Some(&huge), None, "ok").is_none());
    }

    #[test]
    fn ensure_magnet_rebuilds_canonical_uri_and_strips_unsafe_params() {
        let dirty = format!(
            "magnet:?xt=urn:btih:{UPPER}&dn=Hello%20World&ws=http://evil.example/a&xs=http://x.example&as=http://y.example&tr=http://127.0.0.1:8080/ann&tr=udp://10.0.0.1:80/ann&tr=http://169.254.169.254/latest&tr=ftp://tracker.example.com/a&tr=udp://tracker.opentrackr.org:1337/announce&tr=https%3A%2F%2Ftracker.example.com%2Fann%26injected%3D1",
            UPPER = HASH.to_uppercase()
        );
        let (hash, uri) = ensure_magnet(Some(&dirty), None, "fallback").expect("valid magnet");
        assert_eq!(hash, HASH);
        assert!(uri.starts_with(&format!("magnet:?xt=urn:btih:{HASH}&dn=Hello%20World")));
        assert!(uri.contains("&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce"));
        assert!(!uri.contains("ws="));
        assert!(!uri.contains("xs="));
        assert!(!uri.contains("as="));
        assert!(!uri.contains("127.0.0.1"));
        assert!(!uri.contains("10.0.0.1"));
        assert!(!uri.contains("169.254.169.254"));
        assert!(!uri.contains("ftp"));
        assert!(!uri.contains("&injected="));

        // Display name is bounded.
        let long_dn = format!("magnet:?xt=urn:btih:{HASH}&dn={}", "x".repeat(600));
        let (_, bounded) = ensure_magnet(Some(&long_dn), None, "fallback").expect("bounded");
        assert_eq!(
            bounded,
            format!("magnet:?xt=urn:btih:{HASH}&dn={}", "x".repeat(256))
        );
    }
}
