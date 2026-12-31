pub mod admin_api;
pub mod app_api;
pub mod assets;
pub mod error;
pub mod json_api;
pub mod middleware;
pub mod state;
pub mod torznab;

#[cfg(test)]
mod tests;

use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn;
use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;

pub use state::AppState;

const DEFAULT_BODY_LIMIT_BYTES: usize = 256 * 1024;
const RESTORE_BODY_LIMIT_BYTES: usize = 128 * 1024 * 1024;

/// Build the complete Axum HTTP router with API routes, middleware, body limits, and SPA fallback.
pub fn build_router(state: AppState) -> Router {
    let restore_router = Router::new()
        .route("/api/v1/admin/restore", post(admin_api::import_backup))
        .layer(DefaultBodyLimit::max(RESTORE_BODY_LIMIT_BYTES));

    let api_router = Router::new()
        .route("/healthz", get(app_api::healthz))
        // Torznab XML
        .route("/api", get(torznab::handle_torznab))
        .route("/api/torznab", get(torznab::handle_torznab))
        // Magnetissimo-compatible JSON API
        .route("/api/latest", get(json_api::get_latest))
        .route("/api/search/{term}", get(json_api::get_search))
        // Internal SPA v1 Auth
        .route("/api/v1/auth/status", get(app_api::auth_status))
        .route("/api/v1/auth/setup", post(app_api::auth_setup))
        .route("/api/v1/auth/login", post(app_api::auth_login))
        .route("/api/v1/auth/logout", post(app_api::auth_logout))
        // Internal SPA v1 Torrents, Meta & SSE
        .route("/api/v1/meta", get(app_api::get_meta))
        .route("/api/v1/torrents", get(app_api::list_or_search_torrents))
        .route(
            "/api/v1/torrents/{id}",
            get(app_api::get_torrent_detail).patch(app_api::patch_torrent),
        )
        .route(
            "/api/v1/torrents/{id}/refresh",
            post(app_api::refresh_torrent),
        )
        .route("/api/v1/events/search", get(app_api::search_events))
        // Internal SPA v1 DHT
        .route("/api/v1/dht/status", get(app_api::get_dht_status))
        .route("/api/v1/dht/settings", put(app_api::put_dht_settings))
        .route("/api/v1/events/dht", get(app_api::dht_events))
        // Admin Console
        .route(
            "/api/v1/admin/sites",
            get(admin_api::list_sites).post(admin_api::create_site),
        )
        .route("/api/v1/admin/sites/reload", post(admin_api::reload_sites))
        .route("/api/v1/admin/sites/test", post(admin_api::test_site))
        .route(
            "/api/v1/admin/sites/{slug}",
            put(admin_api::update_site).delete(admin_api::delete_site),
        )
        .route(
            "/api/v1/admin/sites/{slug}/enabled",
            patch(admin_api::set_site_enabled),
        )
        .route(
            "/api/v1/admin/api-keys",
            get(admin_api::list_api_keys).post(admin_api::create_api_key),
        )
        .route(
            "/api/v1/admin/api-keys/{id}",
            delete(admin_api::revoke_api_key),
        )
        .route(
            "/api/v1/admin/settings",
            get(admin_api::get_settings).put(admin_api::put_settings),
        )
        .route("/api/v1/admin/password", post(admin_api::change_password))
        .route("/api/v1/admin/storage", get(admin_api::get_storage))
        .route("/api/v1/admin/backup", get(admin_api::export_backup))
        .route("/api/v1/admin/reindex", post(admin_api::reindex))
        .layer(DefaultBodyLimit::max(DEFAULT_BODY_LIMIT_BYTES));

    Router::new()
        .merge(restore_router)
        .merge(api_router)
        .fallback(assets::serve_spa)
        .with_state(state)
        .layer(CompressionLayer::new().compress_when(
            DefaultPredicate::new().and(NotForContentType::const_new("text/event-stream")),
        ))
        .layer(from_fn(middleware::security_headers))
        .layer(TraceLayer::new_for_http())
}
