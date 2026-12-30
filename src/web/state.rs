use std::sync::Arc;

use crate::auth::LoginRateLimiter;
use crate::config::Config;
use crate::db::Store;
use crate::dht::DhtRunner;
use crate::search::SearchCoordinator;
use crate::sites::{SiteHttpClient, SitePacer, SiteRegistry};

/// Shared application state passed to all Axum HTTP handlers.
#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub store: Store,
    pub registry: SiteRegistry,
    pub search: Arc<SearchCoordinator>,
    pub dht: Arc<DhtRunner>,
    pub rate_limiter: LoginRateLimiter,
    pub http_client: SiteHttpClient,
    pub pacer: SitePacer,
}

impl AppState {
    /// Construct a new `AppState` instance from initialized backend services.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        store: Store,
        registry: SiteRegistry,
        search: Arc<SearchCoordinator>,
        dht: Arc<DhtRunner>,
        rate_limiter: LoginRateLimiter,
        http_client: SiteHttpClient,
        pacer: SitePacer,
    ) -> Self {
        Self {
            config,
            store,
            registry,
            search,
            dht,
            rate_limiter,
            http_client,
            pacer,
        }
    }
}
