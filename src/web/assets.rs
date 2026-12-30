use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{Response, StatusCode, Uri};
use axum::response::IntoResponse;
use rust_embed::RustEmbed;

/// Embedded production Svelte 5 SPA static assets (`web/dist/`).
#[derive(RustEmbed)]
#[folder = "web/dist/"]
pub struct WebAssets;

/// Serve embedded static files with cache headers and SPA fallback for non-`/api` routes.
pub async fn serve_spa(uri: Uri) -> Response<Body> {
    let raw_path = uri.path().trim_start_matches('/');

    if raw_path == "api" || raw_path.starts_with("api/") || raw_path == "healthz" {
        return StatusCode::NOT_FOUND.into_response();
    }

    if !raw_path.is_empty() {
        if let Some(asset) = WebAssets::get(raw_path) {
            return asset_response(raw_path, asset.data.into_owned());
        }
    }

    match WebAssets::get("index.html") {
        Some(index) => asset_response("index.html", index.data.into_owned()),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn asset_response(path: &str, bytes: Vec<u8>) -> Response<Body> {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache_control = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else if path == "index.html" {
        "no-cache"
    } else {
        "public, max-age=3600"
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, mime.as_ref())
        .header(CACHE_CONTROL, cache_control)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
