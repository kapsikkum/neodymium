use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use tokio::time::{sleep_until, Instant};

use crate::sites::schema::PacingConfig;

const MAX_MIN_INTERVAL_MS: u64 = 60_000;

struct SiteState {
    max_concurrency: usize,
    semaphore: Arc<Semaphore>,
    next_allowed: AsyncMutex<Instant>,
}

/// Per-site concurrency and minimum start-interval pacer shared across all callers.
#[derive(Clone, Default)]
pub struct SitePacer {
    states: Arc<Mutex<HashMap<String, Arc<SiteState>>>>,
}

impl SitePacer {
    /// Create a new empty pacer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquire a per-site concurrency permit and wait for the minimum start spacing slot.
    ///
    /// Dropping or cancelling the returned future or permit releases the semaphore automatically.
    pub async fn acquire(&self, slug: &str, pacing: &PacingConfig) -> OwnedSemaphorePermit {
        let max_concurrency = pacing.max_concurrency.max(1);
        let min_interval = Duration::from_millis(pacing.min_interval_ms.min(MAX_MIN_INTERVAL_MS));
        let state = self.get_or_update_state(slug, max_concurrency);

        let permit = state
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .expect("site pacer semaphore is never closed");

        if !min_interval.is_zero() {
            let target = {
                let mut next_allowed = state.next_allowed.lock().await;
                let now = Instant::now();
                let start = if *next_allowed > now {
                    *next_allowed
                } else {
                    now
                };
                *next_allowed = start.checked_add(min_interval).unwrap_or(start);
                start
            };
            if target > Instant::now() {
                sleep_until(target).await;
            }
        }

        permit
    }

    fn get_or_update_state(&self, slug: &str, max_concurrency: usize) -> Arc<SiteState> {
        let mut map = self
            .states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = map.get(slug) {
            if existing.max_concurrency == max_concurrency {
                return existing.clone();
            }
        }
        let created = Arc::new(SiteState {
            max_concurrency,
            semaphore: Arc::new(Semaphore::new(max_concurrency)),
            next_allowed: AsyncMutex::new(Instant::now()),
        });
        map.insert(slug.to_string(), created.clone());
        created
    }
}
