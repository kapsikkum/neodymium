use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use crate::db::{DhtSettingsRecord, Store, TorrentRecord};
use crate::dht::classifier;
use crate::dht::crawler::{self, CrawlerConfig};
use crate::dht::krpc::INFO_HASH_LEN;
use crate::dht::node::{DhtError, DhtNode, Transport, UdpTransport};
use crate::dht::presets::{normalize_settings, resolve_settings, EffectiveDhtConfig};
use crate::dht::stats::{DhtEvent, DhtRateSample, DhtStats, DhtStatsSnapshot};
use crate::dht::table::NodeTable;
use crate::torrents::{self, OutboxCommitterHandle};

const EPHEMERAL_MAX_PPS: u32 = 10;
const EPHEMERAL_PACKET_BUDGET: u32 = 15;
const EPHEMERAL_DEADLINE: Duration = Duration::from_secs(5);
const EPHEMERAL_SCRAPE_BUDGET: Duration = Duration::from_secs(2);
const EPHEMERAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const STATS_EMIT_INTERVAL: Duration = Duration::from_secs(1);

type TransportFactory = Arc<dyn Fn() -> Result<Arc<dyn Transport>, DhtError> + Send + Sync>;

struct ActiveCrawler {
    shutdown_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
    node: Arc<DhtNode>,
    table: Arc<Mutex<NodeTable>>,
}

struct RunnerInner {
    active: Option<ActiveCrawler>,
    ticker_shutdown: Option<watch::Sender<bool>>,
    ticker_handle: Option<JoinHandle<()>>,
}

/// Long-lived orchestrator managing the optional DHT crawler and on-demand torrent refresh.
#[derive(Clone)]
pub struct DhtRunner {
    store: Store,
    committer: OutboxCommitterHandle,
    stats: Arc<DhtStats>,
    inner: Arc<tokio::sync::Mutex<RunnerInner>>,
    dht_bind_addr: SocketAddr,
    transport_factory: Option<TransportFactory>,
    test_seed_nodes: Vec<SocketAddr>,
    offline_mode: bool,
}

impl DhtRunner {
    /// Boot the runner from persisted `dht_settings` (defaults to `off`).
    pub async fn start(
        store: Store,
        committer: OutboxCommitterHandle,
        dht_bind_ip: IpAddr,
        dht_port: u16,
    ) -> Self {
        let runner = Self::new_internal(
            store,
            committer,
            SocketAddr::new(dht_bind_ip, dht_port),
            None,
            Vec::new(),
            false,
        );
        runner.init_from_store().await;
        runner
    }

    #[cfg(test)]
    pub(crate) async fn start_offline(
        store: Store,
        committer: OutboxCommitterHandle,
        transport_factory: TransportFactory,
        seed_nodes: Vec<SocketAddr>,
    ) -> Self {
        let runner = Self::new_internal(
            store,
            committer,
            SocketAddr::from(([0, 0, 0, 0], 0)),
            Some(transport_factory),
            seed_nodes,
            true,
        );
        runner.init_from_store().await;
        runner
    }

    fn new_internal(
        store: Store,
        committer: OutboxCommitterHandle,
        dht_bind_addr: SocketAddr,
        transport_factory: Option<TransportFactory>,
        test_seed_nodes: Vec<SocketAddr>,
        offline_mode: bool,
    ) -> Self {
        Self {
            store,
            committer,
            stats: Arc::new(DhtStats::new()),
            inner: Arc::new(tokio::sync::Mutex::new(RunnerInner {
                active: None,
                ticker_shutdown: None,
                ticker_handle: None,
            })),
            dht_bind_addr,
            transport_factory,
            test_seed_nodes,
            offline_mode,
        }
    }

    async fn init_from_store(&self) {
        let settings = self
            .store
            .blocking(|s| s.get_dht_settings())
            .await
            .unwrap_or_else(|_| DhtSettingsRecord {
                enabled: false,
                preset: "off".to_string(),
                max_pps: 20,
                max_fetches: 8,
                updated_at: Utc::now().timestamp(),
            });

        let eff = resolve_settings(&settings);
        self.start_stats_ticker().await;
        if let Err(err) = self.apply_config(eff).await {
            tracing::warn!(error = %err, "failed to start DHT crawler from persisted settings");
            self.stats.set_config(false, EffectiveDhtConfig::default());
        }
    }

    async fn start_stats_ticker(&self) {
        let (tx, mut rx) = watch::channel(false);
        let stats = Arc::clone(&self.stats);
        let handle = tokio::spawn(async move {
            let mut tick = tokio::time::interval(STATS_EMIT_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            break;
                        }
                    }
                    _ = tick.tick() => {
                        stats.emit_stats();
                    }
                }
            }
        });
        let mut inner = self.inner.lock().await;
        inner.ticker_shutdown = Some(tx);
        inner.ticker_handle = Some(handle);
    }

    /// Return the latest non-blocking DHT telemetry snapshot.
    pub fn status(&self) -> DhtStatsSnapshot {
        self.stats.snapshot()
    }

    /// Return recent emitted rates in chronological order.
    pub fn history(&self) -> Vec<DhtRateSample> {
        self.stats.history()
    }

    /// Subscribe to live `DhtEvent::Stats` and `DhtEvent::Discovered` SSE updates.
    pub fn subscribe(&self) -> broadcast::Receiver<DhtEvent> {
        self.stats.subscribe()
    }

    /// Persist validated settings and live start, stop, or restart the DHT crawler.
    pub async fn update_settings(
        &self,
        new_settings: DhtSettingsRecord,
    ) -> Result<DhtStatsSnapshot, DhtError> {
        let normalized = normalize_settings(&new_settings, Utc::now().timestamp());
        let to_save = normalized.clone();
        self.store
            .blocking(move |s| s.save_dht_settings(&to_save))
            .await?;

        let eff = resolve_settings(&normalized);
        self.apply_config(eff).await?;
        Ok(self.stats.emit_stats())
    }

    async fn apply_config(&self, eff: EffectiveDhtConfig) -> Result<(), DhtError> {
        let mut inner = self.inner.lock().await;
        if let Some(prev) = inner.active.take() {
            stop_active_crawler(prev).await;
        }

        if !eff.enabled {
            self.stats.set_config(false, eff);
            return Ok(());
        }

        let transport_res: Result<Arc<dyn Transport>, DhtError> = match &self.transport_factory {
            Some(factory) => factory(),
            None => UdpTransport::bind(self.dht_bind_addr)
                .await
                .map(|t| Arc::new(t) as Arc<dyn Transport>)
                .map_err(DhtError::from),
        };
        let transport = match transport_res {
            Ok(t) => t,
            Err(err) => {
                self.stats.set_config(false, EffectiveDhtConfig::default());
                return Err(err);
            }
        };
        let node = Arc::new(DhtNode::new(
            transport,
            eff.max_pps,
            Arc::clone(&self.stats),
        ));
        let table = Arc::new(Mutex::new(NodeTable::new()));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        self.stats.set_config(true, eff.clone());
        let handle = crawler::spawn_crawler(
            Arc::clone(&node),
            Arc::clone(&table),
            self.store.clone(),
            self.committer.clone(),
            Arc::clone(&self.stats),
            CrawlerConfig {
                max_fetches: eff.max_fetches,
                seed_nodes: self.test_seed_nodes.clone(),
                skip_bootstrap_dns: self.offline_mode,
                skip_periodic_scrape: self.offline_mode,
            },
            shutdown_rx,
        );

        inner.active = Some(ActiveCrawler {
            shutdown_tx,
            handle,
            node,
            table,
        });
        Ok(())
    }

    /// Gracefully stop the crawler (saving nodes and flushing deferred torrents) and stats ticker.
    pub async fn shutdown(&self) {
        let (active, ticker_tx, ticker_handle) = {
            let mut inner = self.inner.lock().await;
            (
                inner.active.take(),
                inner.ticker_shutdown.take(),
                inner.ticker_handle.take(),
            )
        };
        if let Some(tx) = ticker_tx {
            let _ = tx.send(true);
        }
        if let Some(active) = active {
            stop_active_crawler(active).await;
        }
        if let Some(handle) = ticker_handle {
            let _ = handle.await;
        }
        self.stats.set_config(false, EffectiveDhtConfig::default());
        self.stats.emit_stats();
    }

    /// Perform a single bounded BEP 33 swarm scrape (and metadata file fetch if `files` is empty).
    ///
    /// Reuses the running `DhtNode` when active, or binds a short-lived read-only UDP socket
    /// capped at 15 packets / 5s deadline when background DHT is off.
    pub async fn refresh_torrent(
        &self,
        torrent_id: u64,
    ) -> Result<Option<TorrentRecord>, DhtError> {
        let Some(rec) = self
            .store
            .blocking(move |s| torrents::get_torrent(&s, torrent_id))
            .await?
        else {
            return Ok(None);
        };

        let raw_hash = hex::decode(&rec.magnet_hash)
            .map_err(|err| DhtError::InvalidInfoHash(err.to_string()))?;
        let info_hash: [u8; INFO_HASH_LEN] = raw_hash
            .as_slice()
            .try_into()
            .map_err(|_| DhtError::InvalidInfoHash("expected 20-byte info-hash".to_string()))?;

        let deadline = Instant::now() + EPHEMERAL_DEADLINE;
        let active_ctx = {
            let inner = self.inner.lock().await;
            inner.active.as_ref().map(|a| {
                let nodes = a
                    .table
                    .lock()
                    .map(|t| t.pick_bootstrap_candidates(6))
                    .unwrap_or_default();
                (Arc::clone(&a.node), nodes)
            })
        };

        let (node, mut seed_nodes, ephemeral_guard) = match active_ctx {
            Some((n, nodes)) => (n, nodes, None),
            None => {
                let transport: Arc<dyn Transport> = match &self.transport_factory {
                    Some(factory) => factory()?,
                    None => {
                        let eph_addr = SocketAddr::new(self.dht_bind_addr.ip(), 0);
                        Arc::new(UdpTransport::bind(eph_addr).await?)
                    }
                };
                let eph = Arc::new(DhtNode::with_budget(
                    transport,
                    EPHEMERAL_MAX_PPS,
                    Arc::clone(&self.stats),
                    EPHEMERAL_PACKET_BUDGET,
                    Duration::from_secs(3),
                ));
                let (tx, rx) = watch::channel(false);
                let recv = eph.spawn_recv_loop(rx);
                (eph, self.test_seed_nodes.clone(), Some((tx, recv)))
            }
        };

        if seed_nodes.len() < 6 {
            let saved = self
                .store
                .blocking(|s| s.load_dht_nodes(16))
                .await
                .unwrap_or_default();
            for raw in saved {
                if let Ok(addr) = raw.parse::<SocketAddr>() {
                    if !seed_nodes.contains(&addr) {
                        seed_nodes.push(addr);
                    }
                }
            }
        }
        if seed_nodes.is_empty() && !self.offline_mode {
            seed_nodes = crawler::resolve_bootstrap_routers().await;
        }
        seed_nodes.truncate(6);

        let scrape_deadline = deadline.min(Instant::now() + EPHEMERAL_SCRAPE_BUDGET);
        let scrape =
            crawler::scrape_swarm_concurrent(&node, info_hash, &seed_nodes, scrape_deadline).await;

        let mut fetched_files = None;
        if rec.files.is_empty() {
            let mut peers = scrape.peers.clone();
            if peers.is_empty() && Instant::now() < deadline {
                let (found_peers, _) = crawler::find_peers_for_hash(
                    &node,
                    None,
                    info_hash,
                    seed_nodes.first().copied(),
                    seed_nodes.get(1..).unwrap_or(&[]),
                    deadline,
                )
                .await;
                peers = found_peers;
            }
            if !peers.is_empty() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining >= Duration::from_millis(200) {
                    if let Some(raw_info) = crawler::fetch_metadata_from_peers(
                        info_hash,
                        peers,
                        None,
                        Some(Arc::clone(&self.stats)),
                        EPHEMERAL_CONNECT_TIMEOUT.min(remaining),
                        remaining,
                    )
                    .await
                    {
                        let kw_raw = self
                            .store
                            .blocking(|s| {
                                Ok(s.get_app_setting("custom_banned_keywords")?
                                    .unwrap_or_default())
                            })
                            .await
                            .unwrap_or_default();
                        let kw = classifier::parse_custom_banned_keywords(&kw_raw);
                        fetched_files = crawler::validate_refreshed_files(&raw_info, &kw);
                    }
                }
            }
        }

        if let Some((tx, recv)) = ephemeral_guard {
            let _ = tx.send(true);
            let _ = recv.await;
        }

        let detail = if fetched_files.is_some() {
            "on-demand dht scrape + metadata refresh"
        } else {
            "on-demand dht scrape"
        };
        let detail_owned = detail.to_string();
        let updated = self
            .store
            .blocking(move |s| {
                torrents::apply_scrape_update(
                    &s,
                    torrent_id,
                    scrape.seeders,
                    scrape.leechers,
                    fetched_files,
                    &detail_owned,
                )
            })
            .await?;
        Ok(updated)
    }
}

async fn stop_active_crawler(mut prev: ActiveCrawler) {
    let _ = prev.shutdown_tx.send(true);
    if tokio::time::timeout(Duration::from_secs(5), &mut prev.handle)
        .await
        .is_err()
    {
        prev.handle.abort();
        let _ = tokio::time::timeout(Duration::from_millis(500), &mut prev.handle).await;
    }
    // Drop node/table handles deterministically before any socket rebind.
    drop(prev);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;
    use crate::dht::bencode::{self, BValue};
    use crate::dht::bloom::BloomFilter;
    use crate::dht::node::fake::FakeTransport;
    use crate::torrents::NewTorrent;

    #[tokio::test]
    async fn runner_lifecycle_and_ephemeral_refresh_work_offline() {
        let (store, _dir) = Store::open_temp().unwrap();
        let (comm_stop_tx, comm_stop_rx) = watch::channel(false);
        let committer = torrents::spawn_outbox_committer(
            store.clone(),
            Duration::from_secs(10),
            10,
            comm_stop_rx,
        );

        let factory: TransportFactory = Arc::new(|| {
            let responder = Arc::new(|_addr: SocketAddr, pkt: &[u8]| {
                let val = bencode::decode(pkt).ok()?;
                let tx = val.dict_get_bytes(b"t")?;
                let q = val.dict_get_bytes(b"q")?;
                let mut r = BTreeMap::new();
                if q == b"get_peers" {
                    let mut sd = BloomFilter::empty();
                    let mut pe = BloomFilter::empty();
                    for i in 1..=10u8 {
                        sd.insert_ip(IpAddr::V4(Ipv4Addr::new(1, 2, 3, i)));
                    }
                    for i in 1..=4u8 {
                        pe.insert_ip(IpAddr::V4(Ipv4Addr::new(4, 5, 6, i)));
                    }
                    r.insert(b"BFsd".to_vec(), BValue::Bytes(sd.as_bytes().to_vec()));
                    r.insert(b"BFpe".to_vec(), BValue::Bytes(pe.as_bytes().to_vec()));
                } else if q == b"sample_infohashes" {
                    r.insert(b"interval".to_vec(), BValue::Int(600));
                    r.insert(b"samples".to_vec(), BValue::Bytes(vec![]));
                }
                Some(FakeTransport::encode_ok_response(tx, r))
            });
            Ok(Arc::new(FakeTransport::new(Some(responder))) as Arc<dyn Transport>)
        });

        let seed: SocketAddr = "1.1.1.1:6881".parse().unwrap();
        let runner =
            DhtRunner::start_offline(store.clone(), committer.clone(), factory, vec![seed]).await;

        // Default persisted state is off.
        let initial = runner.status();
        assert!(!initial.running);
        assert_eq!(initial.preset, "off");

        // On-demand refresh while DHT background crawler is OFF uses ephemeral socket.
        let hash = "a".repeat(40);
        let inserted = store
            .blocking({
                let hash = hash.clone();
                move |s| {
                    torrents::index_torrents(
                        &s,
                        vec![NewTorrent {
                            magnet_hash: hash.clone(),
                            magnet_url: format!("magnet:?xt=urn:btih:{hash}"),
                            name: "Test.Ubuntu.ISO".to_string(),
                            description: None,
                            canonical_url: None,
                            published_at: 1000,
                            size_in_bytes: 2048,
                            seeders: None,
                            leechers: None,
                            category_id: 4020,
                            source_id: 1,
                            is_dht: true,
                            files: Vec::new(),
                        }],
                    )
                }
            })
            .await
            .unwrap();
        let tid = inserted[0].id;
        let refreshed = runner
            .refresh_torrent(tid)
            .await
            .unwrap()
            .expect("torrent exists");
        assert!(refreshed.seeders.unwrap_or(0) >= 8);
        assert!(refreshed.leechers.unwrap_or(0) >= 3);
        assert!(refreshed.last_scraped_at.is_some());

        // Switch off -> gentle -> custom (clamped) -> off.
        let gentle = runner
            .update_settings(DhtSettingsRecord {
                enabled: true,
                preset: "gentle".to_string(),
                max_pps: 999,
                max_fetches: 999,
                updated_at: 0,
            })
            .await
            .unwrap();
        assert!(gentle.running);
        assert_eq!(gentle.preset, "gentle");
        assert_eq!((gentle.max_pps, gentle.max_fetches), (20, 8));

        let custom = runner
            .update_settings(DhtSettingsRecord {
                enabled: true,
                preset: "custom".to_string(),
                max_pps: 999,
                max_fetches: 999,
                updated_at: 0,
            })
            .await
            .unwrap();
        assert!(custom.running);
        assert_eq!(custom.preset, "custom");
        assert_eq!((custom.max_pps, custom.max_fetches), (500, 128));

        let off = runner
            .update_settings(DhtSettingsRecord {
                enabled: false,
                preset: "off".to_string(),
                max_pps: 20,
                max_fetches: 8,
                updated_at: 0,
            })
            .await
            .unwrap();
        assert!(!off.running);
        assert_eq!(off.preset, "off");

        runner.shutdown().await;
        let _ = comm_stop_tx.send(true);
        committer.wait_stopped().await;
    }

    #[tokio::test]
    async fn apply_config_clears_running_state_on_bind_error() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (store, _dir) = Store::open_temp().unwrap();
        let (comm_stop_tx, comm_stop_rx) = watch::channel(false);
        let committer = torrents::spawn_outbox_committer(
            store.clone(),
            Duration::from_secs(10),
            10,
            comm_stop_rx,
        );

        let fail_next = Arc::new(AtomicBool::new(false));
        let fail_flag = Arc::clone(&fail_next);
        let factory: TransportFactory = Arc::new(move || {
            if fail_flag.load(Ordering::Acquire) {
                return Err(DhtError::Io(std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    "simulated bind failure",
                )));
            }
            Ok(Arc::new(FakeTransport::new(None)) as Arc<dyn Transport>)
        });

        let runner = DhtRunner::start_offline(store, committer.clone(), factory, Vec::new()).await;

        let started = runner
            .update_settings(DhtSettingsRecord {
                enabled: true,
                preset: "gentle".to_string(),
                max_pps: 20,
                max_fetches: 8,
                updated_at: 0,
            })
            .await
            .expect("initial start succeeds");
        assert!(started.running);

        fail_next.store(true, Ordering::Release);
        let err = runner
            .update_settings(DhtSettingsRecord {
                enabled: true,
                preset: "custom".to_string(),
                max_pps: 40,
                max_fetches: 16,
                updated_at: 0,
            })
            .await;
        assert!(err.is_err());
        assert!(!runner.status().running);

        runner.shutdown().await;
        let _ = comm_stop_tx.send(true);
        committer.wait_stopped().await;
    }
}
