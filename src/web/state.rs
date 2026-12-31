use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::auth::LoginRateLimiter;
use crate::config::Config;
use crate::db::Store;
use crate::dht::DhtRunner;
use crate::search::SearchCoordinator;
use crate::sites::{SiteHttpClient, SitePacer, SiteRegistry};

const MAX_REFRESH_INFLIGHT: usize = 4_096;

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
    pub refresh_inflight: Arc<Mutex<HashMap<u64, Instant>>>,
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
            refresh_inflight: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Atomically claim a background refresh slot for `torrent_id` with a cooldown window.
    ///
    /// Returns `false` if a refresh is already within `cooldown` or the inflight map is full.
    pub fn try_claim_refresh(&self, torrent_id: u64, cooldown: Duration) -> bool {
        let now = Instant::now();
        let mut map = self
            .refresh_inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(&claimed_at) = map.get(&torrent_id) {
            if now.duration_since(claimed_at) < cooldown {
                return false;
            }
        }
        if map.len() >= MAX_REFRESH_INFLIGHT {
            map.retain(|_, &mut claimed_at| now.duration_since(claimed_at) < cooldown);
            if map.len() >= MAX_REFRESH_INFLIGHT && !map.contains_key(&torrent_id) {
                return false;
            }
        }
        map.insert(torrent_id, now);
        true
    }
}
