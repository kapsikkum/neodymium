use std::borrow::Cow;

use axum::body::{Body, Bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode, Uri};
use axum::response::IntoResponse;
use rust_embed::{EmbeddedFile, RustEmbed};

/// Embedded production Svelte 5 SPA static assets (`web/dist/`).
#[derive(RustEmbed)]
#[folder = "web/dist/"]
pub struct WebAssets;

/// Serve embedded static files with ETag/304, zero-copy static bodies, cache headers, and SPA
/// fallback for non-`/api` routes.
pub async fn serve_spa(uri: Uri, headers: HeaderMap) -> Response<Body> {
    let raw_path = uri.path().trim_start_matches('/');

    if raw_path == "api" || raw_path.starts_with("api/") || raw_path == "healthz" {
        return StatusCode::NOT_FOUND.into_response();
    }

    if !raw_path.is_empty() {
        if let Some(asset) = WebAssets::get(raw_path) {
            return asset_response(raw_path, asset, &headers);
        }
    }

    match WebAssets::get("index.html") {
        Some(index) => asset_response("index.html", index, &headers),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn asset_response(path: &str, asset: EmbeddedFile, headers: &HeaderMap) -> Response<Body> {
    let cache_control = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else if path == "index.html" {
        "no-cache"
    } else {
        "public, max-age=3600"
    };
    let etag = format!("\"{}\"", hex::encode(asset.metadata.sha256_hash()));
    let matches_etag = headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|val| if_none_match_matches(val, &etag));

    if matches_etag {
        let mut builder = Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(CACHE_CONTROL, cache_control);
        if let Ok(val) = HeaderValue::from_str(&etag) {
            builder = builder.header(ETAG, val);
        }
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let body = match asset.data {
        Cow::Borrowed(bytes) => Body::from(Bytes::from_static(bytes)),
        Cow::Owned(vec) => Body::from(vec),
    };

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, mime.as_ref())
        .header(CACHE_CONTROL, cache_control);
    if let Ok(val) = HeaderValue::from_str(&etag) {
        builder = builder.header(ETAG, val);
    }
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn if_none_match_matches(header_val: &str, etag: &str) -> bool {
    header_val.split(',').any(|raw| {
        let tag = raw.trim();
        if tag == "*" {
            return true;
        }
        let normalized = tag.strip_prefix("W/").unwrap_or(tag).trim();
        normalized == etag
    })
}
