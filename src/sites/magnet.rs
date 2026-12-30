use url::form_urlencoded;

/// Standard public BitTorrent trackers appended to synthesized magnet URIs.
pub const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://open.demonii.com:1337/announce",
];

const ZERO_HASH: &str = "0000000000000000000000000000000000000000";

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

/// Build a full magnet URI with URL-encoded display name and standard public trackers.
pub fn build_magnet_url(infohash: &str, name: &str) -> String {
    let norm = normalize_btih(infohash).unwrap_or_else(|| infohash.trim().to_ascii_lowercase());
    let mut uri = format!(
        "magnet:?xt=urn:btih:{norm}&dn={}",
        percent_encode(name.trim())
    );
    for tracker in DEFAULT_TRACKERS {
        uri.push_str("&tr=");
        uri.push_str(&percent_encode(tracker));
    }
    uri
}

/// Resolve `(magnet_hash_40hex, magnet_url)` from optional scraped magnet URI and/or hash.
pub fn ensure_magnet(
    magnet_url: Option<&str>,
    magnet_hash: Option<&str>,
    name: &str,
) -> Option<(String, String)> {
    if let Some(url) = magnet_url.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(hash) = extract_infohash(url) {
            return Some((hash, url.to_string()));
        }
        if let Some(hash) = normalize_btih(url) {
            return Some((hash.clone(), build_magnet_url(&hash, name)));
        }
    }

    if let Some(raw_hash) = magnet_hash.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(hash) = normalize_btih(raw_hash) {
            return Some((hash.clone(), build_magnet_url(&hash, name)));
        }
    }

    None
}
