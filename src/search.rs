use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Notify};
use tokio::task::JoinSet;

use crate::db::Store;
use crate::sites::engine::execute_site;
use crate::sites::http::SiteHttpClient;
use crate::sites::pacer::SitePacer;
use crate::sites::registry::{LoadedSite, SiteRegistry};
use crate::torrents::{self, ParsedQuery};

/// Default TTL for completed per-term remote searches (15 minutes).
pub const CACHE_TTL: Duration = Duration::from_secs(15 * 60);

/// Default hard global timeout for a live multi-site search (20 seconds).
pub const GLOBAL_SEARCH_TIMEOUT: Duration = Duration::from_secs(20);

const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Lifecycle state reported for a single site during a live search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatusKind {
    Queued,
    Fetching,
    Done,
    Cached,
    Error,
    TimedOut,
}

/// Per-site progress and result summary returned by [`SearchCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub slug: String,
    pub name: String,
    pub status: SourceStatusKind,
    pub indexed: usize,
    pub raw_count: usize,
    pub latency_ms: u64,
    pub error: Option<String>,
    pub cached: bool,
}

/// Live SSE event emitted by [`SearchCoordinator`] while executing a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SearchEvent {
    SourceQueued {
        slug: String,
        name: String,
    },
    SourceFetching {
        slug: String,
        name: String,
    },
    SourceDone {
        slug: String,
        name: String,
        indexed: usize,
        latency_ms: u64,
    },
    SourceError {
        slug: String,
        name: String,
        error: String,
    },
    SearchComplete {
        statuses: Vec<SourceStatus>,
    },
}

struct CachedTerm {
    completed_at: Instant,
    statuses: Vec<SourceStatus>,
}

struct InFlightTerm {
    tx: broadcast::Sender<SearchEvent>,
    notify: Arc<Notify>,
    result: Mutex<Option<Vec<SourceStatus>>>,
}

struct CoordinatorState {
    cache: HashMap<String, CachedTerm>,
    in_flight: HashMap<String, Arc<InFlightTerm>>,
}

struct CoordinatorInner {
    store: Store,
    registry: SiteRegistry,
    http: SiteHttpClient,
    pacer: SitePacer,
    cache_ttl: Duration,
    search_timeout: Duration,
    state: Mutex<CoordinatorState>,
}

/// On-demand live multi-site search coordinator with 15m TTL cache, in-flight deduplication,
/// hard 20s global timeout, immediate Tantivy indexing, and SSE broadcast streaming.
#[derive(Clone)]
pub struct SearchCoordinator {
    inner: Arc<CoordinatorInner>,
}

impl SearchCoordinator {
    /// Construct a coordinator using the default 15-minute cache TTL and 20-second timeout.
    pub fn new(
        store: Store,
        registry: SiteRegistry,
        http: SiteHttpClient,
        pacer: SitePacer,
    ) -> Self {
        Self::with_limits(
            store,
            registry,
            http,
            pacer,
            CACHE_TTL,
            GLOBAL_SEARCH_TIMEOUT,
        )
    }

    /// Construct a coordinator with explicit cache TTL and global timeout (useful for tests).
    pub fn with_limits(
        store: Store,
        registry: SiteRegistry,
        http: SiteHttpClient,
        pacer: SitePacer,
        cache_ttl: Duration,
        search_timeout: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(CoordinatorInner {
                store,
                registry,
                http,
                pacer,
                cache_ttl,
                search_timeout,
                state: Mutex::new(CoordinatorState {
                    cache: HashMap::new(),
                    in_flight: HashMap::new(),
                }),
            }),
        }
    }

    /// Normalize a term order-insensitively (sorted lowercase whitespace-delimited words).
    pub fn normalize_term(term: &str) -> String {
        let mut words: Vec<String> = term
            .split_whitespace()
            .map(|w| w.to_lowercase())
            .filter(|w| !w.is_empty())
            .collect();
        words.sort();
        words.join(" ")
    }

    /// Execute or join live searches for all remote terms in `query`, waiting up to
    /// `search_timeout` (default 20s) or returning immediately when all terms are cached.
    pub async fn await_search(&self, query: &ParsedQuery) -> Vec<SourceStatus> {
        let terms = normalized_unique_terms(query);
        if terms.is_empty() {
            return Vec::new();
        }

        let mut cached_groups = Vec::new();
        let mut waiting = Vec::new();

        for (norm_key, raw_term) in terms {
            match self.acquire_term(norm_key, raw_term, false) {
                TermAcquisition::Cached(statuses) => cached_groups.push(statuses),
                TermAcquisition::InFlight { handle, .. } => waiting.push(handle),
            }
        }

        if !waiting.is_empty() {
            let timeout = self.inner.search_timeout;
            let wait_fut = async {
                let mut collected = Vec::with_capacity(waiting.len());
                for handle in &waiting {
                    collected.push(wait_for_term(handle).await);
                }
                collected
            };
            match tokio::time::timeout(timeout, wait_fut).await {
                Ok(groups) => cached_groups.extend(groups),
                Err(_) => {
                    for handle in &waiting {
                        if let Some(done) = handle
                            .result
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone()
                        {
                            cached_groups.push(done);
                        } else {
                            let enabled = self.inner.registry.enabled_definitions();
                            cached_groups.push(
                                enabled
                                    .into_iter()
                                    .map(|s| SourceStatus {
                                        slug: s.slug,
                                        name: s.name,
                                        status: SourceStatusKind::TimedOut,
                                        indexed: 0,
                                        raw_count: 0,
                                        latency_ms: timeout.as_millis() as u64,
                                        error: Some("search timed out".to_string()),
                                        cached: false,
                                    })
                                    .collect(),
                            );
                        }
                    }
                }
            }
        }

        merge_statuses(cached_groups)
    }

    /// Start (or attach to) live searches for `query`, returning the immediate status snapshot
    /// and an optional broadcast receiver for live SSE updates (`None` if fully cached).
    pub fn start_and_subscribe(
        &self,
        query: &ParsedQuery,
    ) -> (Vec<SourceStatus>, Option<broadcast::Receiver<SearchEvent>>) {
        let terms = normalized_unique_terms(query);
        if terms.is_empty() {
            return (Vec::new(), None);
        }

        let mut cached_groups = Vec::new();
        let mut active_receivers: Vec<broadcast::Receiver<SearchEvent>> = Vec::new();
        let mut active_handles: Vec<Arc<InFlightTerm>> = Vec::new();

        for (norm_key, raw_term) in terms {
            match self.acquire_term(norm_key, raw_term, true) {
                TermAcquisition::Cached(statuses) => cached_groups.push(statuses),
                TermAcquisition::InFlight { handle, rx } => {
                    active_handles.push(handle);
                    if let Some(receiver) = rx {
                        active_receivers.push(receiver);
                    }
                }
            }
        }

        if active_handles.is_empty() {
            return (merge_statuses(cached_groups), None);
        }

        let initial_statuses = {
            let mut groups = cached_groups.clone();
            let enabled = self.inner.registry.enabled_definitions();
            for _ in &active_handles {
                groups.push(
                    enabled
                        .iter()
                        .map(|s| SourceStatus {
                            slug: s.slug.clone(),
                            name: s.name.clone(),
                            status: SourceStatusKind::Queued,
                            indexed: 0,
                            raw_count: 0,
                            latency_ms: 0,
                            error: None,
                            cached: false,
                        })
                        .collect(),
                );
            }
            merge_statuses(groups)
        };

        if active_handles.len() == 1 && cached_groups.is_empty() {
            return (initial_statuses, active_receivers.into_iter().next());
        }

        let (combined_tx, combined_rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let timeout = self.inner.search_timeout;
        let base_cached = cached_groups;

        tokio::spawn(async move {
            let mut forwarders = JoinSet::new();
            for mut rx in active_receivers {
                let tx = combined_tx.clone();
                forwarders.spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(SearchEvent::SearchComplete { .. }) => break,
                            Ok(evt) => {
                                let _ = tx.send(evt);
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }

            let _ = tokio::time::timeout(timeout, async {
                while forwarders.join_next().await.is_some() {}
            })
            .await;

            let mut final_groups = base_cached;
            for handle in &active_handles {
                if let Some(res) = handle
                    .result
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
                {
                    final_groups.push(res);
                }
            }
            let _ = combined_tx.send(SearchEvent::SearchComplete {
                statuses: merge_statuses(final_groups),
            });
        });

        (initial_statuses, Some(combined_rx))
    }

    fn acquire_term(&self, norm_key: String, raw_term: String, subscribe: bool) -> TermAcquisition {
        let mut to_spawn: Option<(String, String, Arc<InFlightTerm>, Vec<LoadedSite>)> = None;

        let acquisition = {
            let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());

            // Evict expired cache entries opportunistically.
            let ttl = self.inner.cache_ttl;
            state
                .cache
                .retain(|_, entry| entry.completed_at.elapsed() < ttl);

            if let Some(entry) = state.cache.get(&norm_key) {
                let cached_statuses = entry
                    .statuses
                    .iter()
                    .map(|s| {
                        let mut c = s.clone();
                        c.cached = true;
                        if c.status == SourceStatusKind::Done {
                            c.status = SourceStatusKind::Cached;
                        }
                        c
                    })
                    .collect();
                return TermAcquisition::Cached(cached_statuses);
            }

            if let Some(existing) = state.in_flight.get(&norm_key) {
                let rx = if subscribe {
                    Some(existing.tx.subscribe())
                } else {
                    None
                };
                TermAcquisition::InFlight {
                    handle: existing.clone(),
                    rx,
                }
            } else {
                let (tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
                let rx = if subscribe {
                    Some(tx.subscribe())
                } else {
                    None
                };
                let handle = Arc::new(InFlightTerm {
                    tx,
                    notify: Arc::new(Notify::new()),
                    result: Mutex::new(None),
                });
                let enabled = self.inner.registry.enabled_definitions();
                state.in_flight.insert(norm_key.clone(), handle.clone());
                to_spawn = Some((norm_key, raw_term, handle.clone(), enabled));
                TermAcquisition::InFlight { handle, rx }
            }
        };

        if let Some((norm_key, raw_term, handle, sites)) = to_spawn {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                run_term_search(inner, norm_key, raw_term, handle, sites).await;
            });
        }

        acquisition
    }
}

enum TermAcquisition {
    Cached(Vec<SourceStatus>),
    InFlight {
        handle: Arc<InFlightTerm>,
        rx: Option<broadcast::Receiver<SearchEvent>>,
    },
}

fn normalized_unique_terms(query: &ParsedQuery) -> Vec<(String, String)> {
    let mut seen = HashMap::new();
    let mut out = Vec::new();
    for term in query.remote_terms() {
        let norm = SearchCoordinator::normalize_term(&term);
        if norm.is_empty() {
            continue;
        }
        if seen.insert(norm.clone(), ()).is_none() {
            out.push((norm, term));
        }
    }
    out
}

async fn wait_for_term(handle: &Arc<InFlightTerm>) -> Vec<SourceStatus> {
    loop {
        let notified = handle.notify.notified();
        if let Some(done) = handle
            .result
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return done;
        }
        notified.await;
    }
}

async fn run_term_search(
    inner: Arc<CoordinatorInner>,
    norm_key: String,
    raw_term: String,
    handle: Arc<InFlightTerm>,
    sites: Vec<LoadedSite>,
) {
    let mut statuses: BTreeMap<String, SourceStatus> = BTreeMap::new();
    let mut join_set = JoinSet::new();

    for site in sites {
        let _ = handle.tx.send(SearchEvent::SourceQueued {
            slug: site.slug.clone(),
            name: site.name.clone(),
        });
        statuses.insert(
            site.slug.clone(),
            SourceStatus {
                slug: site.slug.clone(),
                name: site.name.clone(),
                status: SourceStatusKind::Queued,
                indexed: 0,
                raw_count: 0,
                latency_ms: 0,
                error: None,
                cached: false,
            },
        );

        let http = inner.http.clone();
        let pacer = inner.pacer.clone();
        let store = inner.store.clone();
        let tx = handle.tx.clone();
        let term = raw_term.clone();
        join_set.spawn(async move {
            let started = Instant::now();
            let _ = tx.send(SearchEvent::SourceFetching {
                slug: site.slug.clone(),
                name: site.name.clone(),
            });
            let result = execute_site(
                &site.definition,
                site.source_id,
                &term,
                &http,
                &pacer,
                &store,
            )
            .await;
            let elapsed = started.elapsed().as_millis() as u64;
            match result {
                Ok(output) => {
                    let raw_count = output.raw_count;
                    let latency_ms = output.latency_ms.max(elapsed);
                    let items = output.torrents;
                    let index_res = if items.is_empty() {
                        Ok(Vec::new())
                    } else {
                        store
                            .blocking(move |s| torrents::index_torrents(&s, items))
                            .await
                    };
                    match index_res {
                        Ok(records) => {
                            Ok((site.slug, site.name, records.len(), raw_count, latency_ms))
                        }
                        Err(err) => Err((
                            site.slug,
                            site.name,
                            format!("index error: {err}"),
                            latency_ms,
                        )),
                    }
                }
                Err(err) => Err((site.slug, site.name, err.to_string(), elapsed)),
            }
        });
    }

    let timeout = inner.search_timeout;
    let timed_out = tokio::time::timeout(timeout, async {
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(Ok((slug, name, indexed, raw_count, latency_ms))) => {
                    let _ = handle.tx.send(SearchEvent::SourceDone {
                        slug: slug.clone(),
                        name: name.clone(),
                        indexed,
                        latency_ms,
                    });
                    statuses.insert(
                        slug.clone(),
                        SourceStatus {
                            slug,
                            name,
                            status: SourceStatusKind::Done,
                            indexed,
                            raw_count,
                            latency_ms,
                            error: None,
                            cached: false,
                        },
                    );
                }
                Ok(Err((slug, name, error, latency_ms))) => {
                    let _ = handle.tx.send(SearchEvent::SourceError {
                        slug: slug.clone(),
                        name: name.clone(),
                        error: error.clone(),
                    });
                    statuses.insert(
                        slug.clone(),
                        SourceStatus {
                            slug,
                            name,
                            status: SourceStatusKind::Error,
                            indexed: 0,
                            raw_count: 0,
                            latency_ms,
                            error: Some(error),
                            cached: false,
                        },
                    );
                }
                Err(join_err) => {
                    tracing::error!(error = %join_err, "site search task panicked or cancelled");
                }
            }
        }
    })
    .await
    .is_err();

    if timed_out {
        join_set.abort_all();
        for status in statuses.values_mut() {
            if matches!(
                status.status,
                SourceStatusKind::Queued | SourceStatusKind::Fetching
            ) {
                status.status = SourceStatusKind::TimedOut;
                status.latency_ms = timeout.as_millis() as u64;
                status.error = Some("search timed out".to_string());
                let _ = handle.tx.send(SearchEvent::SourceError {
                    slug: status.slug.clone(),
                    name: status.name.clone(),
                    error: "search timed out".to_string(),
                });
            }
        }
    }

    let final_statuses: Vec<SourceStatus> = statuses.into_values().collect();
    *handle.result.lock().unwrap_or_else(|p| p.into_inner()) = Some(final_statuses.clone());

    {
        let mut state = inner.state.lock().unwrap_or_else(|p| p.into_inner());
        state.in_flight.remove(&norm_key);
        state.cache.insert(
            norm_key,
            CachedTerm {
                completed_at: Instant::now(),
                statuses: final_statuses.clone(),
            },
        );
    }

    let _ = handle.tx.send(SearchEvent::SearchComplete {
        statuses: final_statuses,
    });
    handle.notify.notify_waiters();
}

fn merge_statuses(groups: Vec<Vec<SourceStatus>>) -> Vec<SourceStatus> {
    let mut merged: BTreeMap<String, SourceStatus> = BTreeMap::new();
    for group in groups {
        for status in group {
            merged
                .entry(status.slug.clone())
                .and_modify(|existing| {
                    existing.indexed = existing.indexed.saturating_add(status.indexed);
                    existing.raw_count = existing.raw_count.saturating_add(status.raw_count);
                    existing.latency_ms = existing.latency_ms.max(status.latency_ms);
                    existing.cached = existing.cached && status.cached;
                    if existing.error.is_none() && status.error.is_some() {
                        existing.error = status.error.clone();
                    }
                    existing.status = merge_status_kind(existing.status, status.status);
                })
                .or_insert(status);
        }
    }
    merged.into_values().collect()
}

fn merge_status_kind(a: SourceStatusKind, b: SourceStatusKind) -> SourceStatusKind {
    use SourceStatusKind::*;
    match (a, b) {
        (Fetching, _) | (_, Fetching) => Fetching,
        (Queued, _) | (_, Queued) => Queued,
        (Done, _) | (_, Done) => Done,
        (Cached, _) | (_, Cached) => Cached,
        (TimedOut, _) | (_, TimedOut) => TimedOut,
        (Error, Error) => Error,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::torrents::SearchFilters;

    fn test_json_site(slug: &str, name: &str, base_url: &str, query_path: &str) -> String {
        format!(
            r#"slug: {slug}
name: {name}
base_url: {base_url}
enabled: true
pacing:
  max_concurrency: 2
  min_interval_ms: 0
  timeout_secs: 5
request:
  method: GET
  url: "{{{{base_url}}}}{query_path}?q={{{{query_encoded}}}}"
response:
  format: json
fields:
  name:
    selector: name
  magnet_hash:
    selector: info_hash
  size_in_bytes:
    selector: size
    transforms: [parse_int]
  seeders:
    selector: seeders
    transforms: [parse_int]
categories:
  fallback: 2000
  map: {{}}
"#
        )
    }

    fn setup_coordinator(
        cache_ttl: Duration,
        search_timeout: Duration,
    ) -> (Store, TempDir, SiteRegistry, TempDir, SearchCoordinator) {
        let (store, db_dir) = Store::open_temp().expect("temp store");
        let sites_dir = TempDir::new().expect("sites dir");
        let registry = SiteRegistry::open(store.clone(), sites_dir.path().to_path_buf())
            .expect("open registry");
        // Disable built-in sites so tests hit only mock servers.
        for site in registry.list_definitions() {
            registry.set_enabled(&site.slug, false).expect("disable");
        }
        let coordinator = SearchCoordinator::with_limits(
            store.clone(),
            registry.clone(),
            SiteHttpClient::new_allow_private(),
            SitePacer::new(),
            cache_ttl,
            search_timeout,
        );
        (store, db_dir, registry, sites_dir, coordinator)
    }

    #[test]
    fn normalize_term_is_order_and_case_insensitive() {
        assert_eq!(
            SearchCoordinator::normalize_term("  The   Matrix "),
            SearchCoordinator::normalize_term("matrix the")
        );
    }

    #[tokio::test]
    async fn deduplicates_in_flight_caches_and_indexes_immediately() {
        let (store, _db_dir, registry, _sites_dir, coordinator) =
            setup_coordinator(Duration::from_secs(900), Duration::from_secs(5));
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/fast"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(120))
                    .set_body_json(json!([
                        {
                            "name": "The Matrix 1999 1080p",
                            "info_hash": "1234567890abcdef1234567890abcdef12345678",
                            "size": 2048,
                            "seeders": 42
                        }
                    ])),
            )
            .expect(1)
            .mount(&server)
            .await;

        registry
            .save_definition(
                &test_json_site("mock_fast", "Mock Fast", &server.uri(), "/fast"),
                Some(true),
            )
            .expect("save mock_fast");

        let q1 = ParsedQuery::plain("the matrix");
        let q2 = ParsedQuery::plain("matrix the");
        let (s1, s2) = tokio::join!(coordinator.await_search(&q1), coordinator.await_search(&q2));
        assert_eq!(s1.len(), 1);
        assert_eq!(s1[0].status, SourceStatusKind::Done);
        assert_eq!(s1[0].indexed, 1);
        assert_eq!(s2[0].indexed, 1);

        // Immediately searchable in Tantivy.
        let found =
            torrents::search_torrents(&store, &q1, &SearchFilters::default()).expect("search");
        assert_eq!(found.total, 1);

        // Cached call does not hit upstream again and returns no SSE stream.
        let (cached_statuses, rx) = coordinator.start_and_subscribe(&q2);
        assert!(rx.is_none());
        assert_eq!(cached_statuses[0].status, SourceStatusKind::Cached);
        assert!(cached_statuses[0].cached);
    }

    #[tokio::test]
    async fn streams_events_handles_partial_errors_and_enforces_timeout() {
        let (_store, _db_dir, registry, _sites_dir, coordinator) =
            setup_coordinator(Duration::from_secs(900), Duration::from_millis(900));
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/ok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "name": "Fast Hit 2025",
                    "info_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "size": 100,
                    "seeders": 5
                }
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/err"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(5))
                    .set_body_json(json!([])),
            )
            .mount(&server)
            .await;

        registry
            .save_definition(
                &test_json_site("s_ok", "OK", &server.uri(), "/ok"),
                Some(true),
            )
            .expect("save ok");
        registry
            .save_definition(
                &test_json_site("s_err", "ERR", &server.uri(), "/err"),
                Some(true),
            )
            .expect("save err");
        registry
            .save_definition(
                &test_json_site("s_slow", "SLOW", &server.uri(), "/slow"),
                Some(true),
            )
            .expect("save slow");

        let started = Instant::now();
        let (_init, maybe_rx) = coordinator.start_and_subscribe(&ParsedQuery::plain("hit"));
        let mut rx = maybe_rx.expect("sse stream expected");

        let mut saw_done = false;
        let mut saw_err = false;
        let mut final_statuses = None;
        while let Ok(evt) = rx.recv().await {
            match evt {
                SearchEvent::SourceDone { slug, indexed, .. } if slug == "s_ok" && indexed == 1 => {
                    saw_done = true;
                }
                SearchEvent::SourceError { slug, .. } if slug == "s_err" => {
                    saw_err = true;
                }
                SearchEvent::SearchComplete { statuses } => {
                    final_statuses = Some(statuses);
                    break;
                }
                _ => {}
            }
        }

        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(saw_done);
        assert!(saw_err);
        let statuses = final_statuses.expect("SearchComplete received");
        let slow = statuses
            .iter()
            .find(|s| s.slug == "s_slow")
            .expect("slow status");
        assert_eq!(slow.status, SourceStatusKind::TimedOut);
    }
}
