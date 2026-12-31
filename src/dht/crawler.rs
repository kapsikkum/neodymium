use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use fjall::Readable;
use rand::seq::SliceRandom;
use rand::Rng;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::db::{decode_u64, encode_u64, Store, TorrentFile};
use crate::dht::bloom::BloomFilter;
use crate::dht::classifier::{self, ClassifyOutcome};
use crate::dht::info;
use crate::dht::krpc::{INFO_HASH_LEN, NODE_ID_LEN};
use crate::dht::node::{DhtError, DhtNode, QueryKind};
use crate::dht::peer_wire::{
    self, MetadataFetcherState, EXT_HANDSHAKE_ID, HANDSHAKE_LEN, MAX_WIRE_MESSAGE_LEN,
    MSG_EXTENDED, OUR_UT_METADATA_ID,
};
use crate::dht::stats::DhtStats;
use crate::dht::table::NodeTable;
use crate::net_safety::{is_globally_routable_ip, resolve_and_validate_host};
use crate::torrents::{self, NewTorrent, OutboxCommitterHandle};

/// Built-in public Mainline DHT bootstrap routers.
pub const BOOTSTRAP_ROUTERS: &[(&str, u16)] = &[
    ("router.bittorrent.com", 6881),
    ("dht.transmissionbt.com", 6881),
    ("router.utorrent.com", 6881),
    ("dht.aelitis.com", 6881),
];

/// Backpressure multiplier: sampling pauses when `fetch_queue_len >= max_fetches * 25`.
pub const BACKPRESSURE_QUEUE_MULTIPLIER: usize = 25;
/// Max hashes kept across the 2-generation in-memory seen ring.
pub const SEEN_RING_CAPACITY_PER_GEN: usize = 100_000;
const SAMPLES_PER_RESPONSE: usize = 8;
const MAX_PEERS_TO_RACE: usize = 4;
const MAX_CONCURRENT_PEERS_PER_HASH: usize = 2;
const INDEX_BATCH_SIZE: usize = 50;
const INDEX_FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const TCP_TOTAL_TIMEOUT: Duration = Duration::from_secs(8);
const SCRAPE_INTERVAL: Duration = Duration::from_secs(60);
const SCRAPE_LATEST_LIMIT: usize = 100;
const SCRAPE_FLUSH_BATCH_SIZE: usize = 25;
const KEYWORDS_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const TELEMETRY_LOG_INTERVAL: Duration = Duration::from_secs(30);
const BOOTSTRAP_FIND_NODE_COOLDOWN_SECS: u64 = 10;
const NODE_FIND_NODE_COOLDOWN_SECS: u64 = 30;
const MIN_NODES_FOR_SAMPLING: usize = 16;
const FAST_BOOTSTRAP_TARGET_NODES: usize = 64;
const EXPAND_TARGET_NODES: usize = 256;
const SAVED_NODES_LIMIT: usize = 2_000;
const SEEN_FLAG_CHECKED: u8 = 0x01;
const SEEN_FLAG_INDEXED: u8 = 0x02;
const SEEN_FLAG_SKIPPED: u8 = 0x08;

/// Queued infohash paired with the BEP 51 node that sampled it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedHash {
    pub info_hash: [u8; INFO_HASH_LEN],
    pub source_node: Option<SocketAddr>,
}

struct AbortHandles(Vec<tokio::task::AbortHandle>);

impl Drop for AbortHandles {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

struct ActiveNodeGuard {
    set: Arc<Mutex<HashSet<SocketAddr>>>,
    addr: SocketAddr,
}

impl Drop for ActiveNodeGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock() {
            guard.remove(&self.addr);
        }
    }
}

/// Check whether sampling must pause under queue backpressure.
pub fn is_backpressured(fetch_queue_len: usize, max_fetches: u32) -> bool {
    let limit = (max_fetches.max(1) as usize).saturating_mul(BACKPRESSURE_QUEUE_MULTIPLIER);
    fetch_queue_len >= limit
}

/// Two-generation in-memory seen-hash ring (default capacity: 200,000 hashes).
#[derive(Debug)]
pub struct SeenRing {
    current: HashSet<[u8; INFO_HASH_LEN]>,
    previous: HashSet<[u8; INFO_HASH_LEN]>,
    capacity_per_gen: usize,
}

impl SeenRing {
    pub fn new(capacity_per_gen: usize) -> Self {
        Self {
            current: HashSet::new(),
            previous: HashSet::new(),
            capacity_per_gen: capacity_per_gen.max(1),
        }
    }

    pub fn contains(&self, hash: &[u8; INFO_HASH_LEN]) -> bool {
        self.current.contains(hash) || self.previous.contains(hash)
    }

    pub fn insert(&mut self, hash: [u8; INFO_HASH_LEN]) {
        if self.current.contains(&hash) {
            return;
        }
        if self.current.len() >= self.capacity_per_gen {
            self.previous = std::mem::take(&mut self.current);
        }
        self.current.insert(hash);
    }
}

/// Configuration knobs for a single `DhtCrawler` instance.
pub struct CrawlerConfig {
    pub max_fetches: u32,
    pub seed_nodes: Vec<SocketAddr>,
    pub skip_bootstrap_dns: bool,
    pub skip_periodic_scrape: bool,
}

/// Aggregated result of a BEP 33 `get_peers` + `scrape: 1` lookup.
#[derive(Debug, Clone, Default)]
pub struct SwarmScrapeOutcome {
    pub peers: Vec<SocketAddr>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
}

/// Look up peer endpoints for `info_hash` using `get_peers` with `scrape: false`.
///
/// Queries `source_node` first, feeds any discovered `nodes` back into `table`, does 1 hop to up
/// to 3 nodes from `resp.nodes` if no peers were returned, and tries up to 2 `fallback_nodes` if
/// `source_node` failed or was absent. Returns `(peers, answering_nodes)`.
pub async fn find_peers_for_hash(
    node: &DhtNode,
    table: Option<&Arc<Mutex<NodeTable>>>,
    info_hash: [u8; INFO_HASH_LEN],
    source_node: Option<SocketAddr>,
    fallback_nodes: &[SocketAddr],
    deadline: Instant,
) -> (Vec<SocketAddr>, Vec<SocketAddr>) {
    let mut seen_peers = HashSet::new();
    let mut peers = Vec::new();
    let mut answering_nodes = Vec::new();
    let mut tried = HashSet::new();
    let mut first_hop_nodes = Vec::new();
    let mut source_failed = false;

    let query_one = |addr: SocketAddr| {
        let dl = tokio::time::Instant::from_std(deadline);
        async move {
            tokio::time::timeout_at(
                dl,
                node.send_query(
                    addr,
                    QueryKind::GetPeers {
                        info_hash,
                        scrape: false,
                    },
                ),
            )
            .await
        }
    };

    if let Some(src) = source_node {
        tried.insert(src);
        match query_one(src).await {
            Ok(Ok(resp)) => {
                answering_nodes.push(src);
                let now = Utc::now().timestamp().max(0) as u64;
                if let Some(tbl_arc) = table {
                    if let Ok(mut tbl) = tbl_arc.lock() {
                        tbl.mark_verified(src, now);
                        for n in &resp.nodes {
                            tbl.insert_discovered(n.addr, Some(n.id), now);
                        }
                    }
                }
                first_hop_nodes = resp.nodes.into_iter().map(|n| n.addr).collect();
                for p in resp.values {
                    if seen_peers.insert(p) {
                        peers.push(p);
                    }
                }
            }
            Ok(Err(DhtError::PacketBudgetExceeded)) => return (peers, answering_nodes),
            _ => {
                source_failed = true;
            }
        }
    }

    if peers.is_empty() && !first_hop_nodes.is_empty() {
        let mut hops = 0usize;
        for addr in first_hop_nodes {
            if hops >= 3 || Instant::now() >= deadline {
                break;
            }
            if !tried.insert(addr) {
                continue;
            }
            hops += 1;
            match query_one(addr).await {
                Ok(Ok(resp)) => {
                    answering_nodes.push(addr);
                    let now = Utc::now().timestamp().max(0) as u64;
                    if let Some(tbl_arc) = table {
                        if let Ok(mut tbl) = tbl_arc.lock() {
                            tbl.mark_verified(addr, now);
                            for n in &resp.nodes {
                                tbl.insert_discovered(n.addr, Some(n.id), now);
                            }
                        }
                    }
                    for p in resp.values {
                        if seen_peers.insert(p) {
                            peers.push(p);
                        }
                    }
                }
                Ok(Err(DhtError::PacketBudgetExceeded)) => return (peers, answering_nodes),
                _ => {}
            }
        }
    }

    if peers.is_empty() && (source_node.is_none() || source_failed) {
        let mut tries = 0usize;
        for &addr in fallback_nodes {
            if tries >= 2 || Instant::now() >= deadline {
                break;
            }
            if !tried.insert(addr) {
                continue;
            }
            tries += 1;
            match query_one(addr).await {
                Ok(Ok(resp)) => {
                    answering_nodes.push(addr);
                    let now = Utc::now().timestamp().max(0) as u64;
                    if let Some(tbl_arc) = table {
                        if let Ok(mut tbl) = tbl_arc.lock() {
                            tbl.mark_verified(addr, now);
                            for n in &resp.nodes {
                                tbl.insert_discovered(n.addr, Some(n.id), now);
                            }
                        }
                    }
                    for p in resp.values {
                        if seen_peers.insert(p) {
                            peers.push(p);
                        }
                    }
                }
                Ok(Err(DhtError::PacketBudgetExceeded)) => return (peers, answering_nodes),
                _ => {}
            }
        }
    }

    (peers, answering_nodes)
}

/// Perform bounded `get_peers(scrape: 1)` queries across `nodes`, merging BEP 33 Bloom filters.
pub async fn scrape_swarm_on_nodes(
    node: &DhtNode,
    info_hash: [u8; INFO_HASH_LEN],
    nodes: &[SocketAddr],
    deadline: Instant,
) -> SwarmScrapeOutcome {
    let mut seen_peers = HashSet::new();
    let mut peers = Vec::new();
    let mut merged_sd: Option<BloomFilter> = None;
    let mut merged_pe: Option<BloomFilter> = None;

    for &addr in nodes {
        if Instant::now() >= deadline {
            break;
        }
        let resp = match tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            node.send_query(
                addr,
                QueryKind::GetPeers {
                    info_hash,
                    scrape: true,
                },
            ),
        )
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(DhtError::PacketBudgetExceeded)) => break,
            _ => continue,
        };
        for p in resp.values {
            if seen_peers.insert(p) {
                peers.push(p);
            }
        }
        if let Some(bf) = resp.bfsd {
            match &mut merged_sd {
                Some(acc) => acc.merge(&bf),
                None => merged_sd = Some(bf),
            }
        }
        if let Some(bf) = resp.bfpe {
            match &mut merged_pe {
                Some(acc) => acc.merge(&bf),
                None => merged_pe = Some(bf),
            }
        }
    }

    SwarmScrapeOutcome {
        peers,
        seeders: merged_sd.map(|b| b.estimate_count()),
        leechers: merged_pe.map(|b| b.estimate_count()),
    }
}

/// Perform bounded concurrent `get_peers(scrape: 1)` queries across `nodes`, merging BEP 33
/// Bloom filters under a single hard deadline.
pub async fn scrape_swarm_concurrent(
    node: &Arc<DhtNode>,
    info_hash: [u8; INFO_HASH_LEN],
    nodes: &[SocketAddr],
    deadline: Instant,
) -> SwarmScrapeOutcome {
    if nodes.is_empty() || Instant::now() >= deadline {
        return SwarmScrapeOutcome::default();
    }

    let dl = tokio::time::Instant::from_std(deadline);
    let mut set = JoinSet::new();
    for &addr in nodes {
        let n = Arc::clone(node);
        set.spawn(async move {
            tokio::time::timeout_at(
                dl,
                n.send_query(
                    addr,
                    QueryKind::GetPeers {
                        info_hash,
                        scrape: true,
                    },
                ),
            )
            .await
        });
    }

    let mut seen_peers = HashSet::new();
    let mut peers = Vec::new();
    let mut merged_sd: Option<BloomFilter> = None;
    let mut merged_pe: Option<BloomFilter> = None;

    let timed_out = tokio::time::timeout_at(dl, async {
        while let Some(joined) = set.join_next().await {
            let Ok(Ok(Ok(resp))) = joined else {
                continue;
            };
            for p in resp.values {
                if seen_peers.insert(p) {
                    peers.push(p);
                }
            }
            if let Some(bf) = resp.bfsd {
                match &mut merged_sd {
                    Some(acc) => acc.merge(&bf),
                    None => merged_sd = Some(bf),
                }
            }
            if let Some(bf) = resp.bfpe {
                match &mut merged_pe {
                    Some(acc) => acc.merge(&bf),
                    None => merged_pe = Some(bf),
                }
            }
        }
    })
    .await
    .is_err();

    if timed_out {
        set.abort_all();
    }

    SwarmScrapeOutcome {
        peers,
        seeders: merged_sd.map(|b| b.estimate_count()),
        leechers: merged_pe.map(|b| b.estimate_count()),
    }
}

/// Resolve public bootstrap router addresses using `resolve_and_validate_host`.
pub async fn resolve_bootstrap_routers() -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for &(host, port) in BOOTSTRAP_ROUTERS {
        if let Ok(addrs) = resolve_and_validate_host(host, port).await {
            for addr in addrs {
                if addr.is_ipv4() && is_globally_routable_ip(addr.ip()) {
                    out.push(addr);
                }
            }
        }
    }
    out
}

/// Race BEP 3/9/10 metadata fetches across up to 4 globally-routable peers.
///
/// Acquires at most 1 permit from `semaphore` (if supplied) for the entire infohash fetch and
/// limits concurrent TCP attempts per infohash to avoid permit starvation when `max_fetches < 4`.
/// Applies `SO_LINGER(0)` to release router conntrack immediately.
pub async fn fetch_metadata_from_peers(
    info_hash: [u8; INFO_HASH_LEN],
    peers: Vec<SocketAddr>,
    semaphore: Option<Arc<Semaphore>>,
    stats: Option<Arc<DhtStats>>,
    connect_timeout: Duration,
    total_timeout: Duration,
) -> Option<Vec<u8>> {
    let mut targets: VecDeque<SocketAddr> = peers
        .into_iter()
        .filter(|a| a.port() != 0 && is_globally_routable_ip(a.ip()))
        .take(MAX_PEERS_TO_RACE)
        .collect();
    if targets.is_empty() {
        return None;
    }

    let deadline = tokio::time::Instant::now() + total_timeout;
    let _permit = match semaphore {
        Some(s) => match tokio::time::timeout_at(deadline, s.acquire_owned()).await {
            Ok(Ok(p)) => Some(p),
            _ => return None,
        },
        None => None,
    };

    let mut set = JoinSet::new();
    let spawn_next = |set: &mut JoinSet<Option<Vec<u8>>>, peer: SocketAddr| {
        if let Some(ref s) = stats {
            s.record_peer_contact(peer.ip());
        }
        set.spawn(async move {
            tokio::time::timeout_at(
                deadline,
                fetch_metadata_single_peer(info_hash, peer, connect_timeout),
            )
            .await
            .ok()
            .and_then(Result::ok)
        });
    };

    while set.len() < MAX_CONCURRENT_PEERS_PER_HASH {
        let Some(peer) = targets.pop_front() else {
            break;
        };
        spawn_next(&mut set, peer);
    }

    while let Some(joined) = set.join_next().await {
        if let Ok(Some(raw_info)) = joined {
            set.abort_all();
            return Some(raw_info);
        }
        if let Some(next_peer) = targets.pop_front() {
            spawn_next(&mut set, next_peer);
        }
    }
    None
}

async fn fetch_metadata_single_peer(
    info_hash: [u8; INFO_HASH_LEN],
    peer: SocketAddr,
    connect_timeout: Duration,
) -> Result<Vec<u8>, DhtError> {
    if peer.port() == 0 || !is_globally_routable_ip(peer.ip()) {
        return Err(DhtError::DisallowedAddress(peer));
    }

    let mut stream = tokio::time::timeout(connect_timeout, TcpStream::connect(peer))
        .await
        .map_err(|_| DhtError::Timeout)??;
    // Safe zero-unsafe TCP RST on close to release router conntrack entries immediately.
    // Duration::ZERO sends an RST without blocking on drop.
    #[allow(deprecated)]
    let _ = stream.set_linger(Some(Duration::ZERO));

    let mut peer_id = [0u8; 20];
    rand::rng().fill_bytes(&mut peer_id);
    let handshake = peer_wire::encode_handshake(info_hash, peer_id);
    stream.write_all(&handshake).await?;
    stream.flush().await?;

    let mut reply_hs = [0u8; HANDSHAKE_LEN];
    stream.read_exact(&mut reply_hs).await?;
    peer_wire::parse_handshake(&reply_hs, info_hash)?;

    let ext_hs = peer_wire::encode_extended_handshake();
    stream.write_all(&ext_hs).await?;
    stream.flush().await?;

    let mut state = MetadataFetcherState::new(info_hash);
    let mut len_buf = [0u8; 4];
    loop {
        stream.read_exact(&mut len_buf).await?;
        let msg_len = u32::from_be_bytes(len_buf);
        if msg_len == 0 {
            continue; // keep-alive
        }
        if msg_len > MAX_WIRE_MESSAGE_LEN {
            return Err(DhtError::PeerWire(
                peer_wire::PeerWireError::InvalidFrameLength(msg_len),
            ));
        }
        let mut msg = vec![0u8; msg_len as usize];
        stream.read_exact(&mut msg).await?;
        if msg[0] != MSG_EXTENDED {
            continue;
        }
        let (ext_id, body) = peer_wire::parse_extended_payload(&msg[1..])?;
        if ext_id == EXT_HANDSHAKE_ID {
            let pieces = state.on_extended_handshake(body)?;
            let peer_ut_id = state.peer_ut_metadata_id().ok_or(DhtError::PeerWire(
                peer_wire::PeerWireError::MissingUtMetadata,
            ))?;
            for piece in pieces {
                let req = peer_wire::encode_metadata_request(peer_ut_id, piece);
                stream.write_all(&req).await?;
            }
            stream.flush().await?;
        } else if ext_id == OUR_UT_METADATA_ID {
            if let Some(assembled) = state.on_ut_metadata(body)? {
                return Ok(assembled);
            }
        }
    }
}

struct PendingIndexed {
    torrent: NewTorrent,
    hash_hex: String,
    ts: i64,
}

/// Spawn the full Mainline DHT crawler runtime (`recv`, `sampler`, `fetcher`, `indexer`, `scraper`).
pub fn spawn_crawler(
    node: Arc<DhtNode>,
    table: Arc<Mutex<NodeTable>>,
    store: Store,
    committer: OutboxCommitterHandle,
    stats: Arc<DhtStats>,
    config: CrawlerConfig,
    shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    spawn_crawler_with_queue(
        node,
        table,
        store,
        committer,
        stats,
        config,
        VecDeque::new(),
        shutdown,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_crawler_with_queue(
    node: Arc<DhtNode>,
    table: Arc<Mutex<NodeTable>>,
    store: Store,
    committer: OutboxCommitterHandle,
    stats: Arc<DhtStats>,
    config: CrawlerConfig,
    initial_queue: VecDeque<QueuedHash>,
    shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    let fetch_queue: Arc<tokio::sync::Mutex<VecDeque<QueuedHash>>> =
        Arc::new(tokio::sync::Mutex::new(initial_queue));
    let fetch_notify = Arc::new(Notify::new());
    let seen_ring = Arc::new(Mutex::new(SeenRing::new(SEEN_RING_CAPACITY_PER_GEN)));
    let active_nodes = Arc::new(Mutex::new(HashSet::<SocketAddr>::new()));
    let active_get_peers_nodes = Arc::new(Mutex::new(HashSet::<SocketAddr>::new()));
    let bootstrap_ips = Arc::new(Mutex::new(HashSet::<IpAddr>::new()));
    let peers_found = Arc::new(AtomicU64::new(0));
    let banned_keywords = Arc::new(Mutex::new(Vec::<String>::new()));

    let (index_tx, mut index_rx) = tokio::sync::mpsc::channel::<PendingIndexed>(256);
    let (seen_tx, mut seen_rx) = tokio::sync::mpsc::channel::<(String, i64, u8)>(512);

    let stats_gen = stats.current_generation();
    let recv_handle = node.spawn_recv_loop(shutdown.clone());

    tokio::spawn(async move {
        let mut abort_guard = AbortHandles(vec![recv_handle.abort_handle()]);
        let now_secs = Utc::now().timestamp().max(0) as u64;
        // Load persisted nodes + initial custom banned keywords + DHT source ID.
        let (saved_nodes, kw_raw, dht_source_id) = store
            .blocking(|s| {
                let nodes = s.load_dht_nodes(SAVED_NODES_LIMIT).unwrap_or_default();
                let kw = s
                    .get_app_setting("custom_banned_keywords")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                let src_id = s
                    .get_source_by_slug("dht")
                    .ok()
                    .flatten()
                    .map(|r| r.id)
                    .unwrap_or(1);
                Ok((nodes, kw, src_id))
            })
            .await
            .unwrap_or_else(|_| (Vec::new(), String::new(), 1));

        if let Ok(mut kw) = banned_keywords.lock() {
            *kw = classifier::parse_custom_banned_keywords(&kw_raw);
        }
        {
            if let Ok(mut t) = table.lock() {
                t.load_from_db(&saved_nodes, now_secs);
                for addr in &config.seed_nodes {
                    t.insert_discovered(*addr, None, now_secs);
                }
                stats.set_known_nodes(t.len());
            }
        }
        if !config.skip_bootstrap_dns {
            let routers = resolve_bootstrap_routers().await;
            tracing::info!(count = routers.len(), "resolved DHT bootstrap routers");
            if let Ok(mut bips) = bootstrap_ips.lock() {
                for addr in &routers {
                    bips.insert(addr.ip());
                }
            }
            if let Ok(mut t) = table.lock() {
                for addr in routers {
                    t.insert_discovered(addr, None, now_secs);
                }
                stats.set_known_nodes(t.len());
            }
        }

        // Indexer batch task (flushes every 1s or 50 items via crash-safe outbox).
        let idx_store = store.clone();
        let idx_committer = committer.clone();
        let idx_stats = Arc::clone(&stats);
        let mut idx_shutdown = shutdown.clone();
        let indexer_handle = tokio::spawn(async move {
            let mut buffer: Vec<PendingIndexed> = Vec::new();
            let mut seen_buf: Vec<(String, i64, u8)> = Vec::new();
            let mut tick = tokio::time::interval(INDEX_FLUSH_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;

            loop {
                tokio::select! {
                    maybe_item = index_rx.recv() => {
                        match maybe_item {
                            Some(item) => {
                                buffer.push(item);
                                if buffer.len() >= INDEX_BATCH_SIZE {
                                    flush_buffers(
                                        &idx_store,
                                        &idx_committer,
                                        &idx_stats,
                                        &mut buffer,
                                        &mut seen_buf,
                                    ).await;
                                }
                            }
                            None => {
                                flush_buffers(
                                    &idx_store,
                                    &idx_committer,
                                    &idx_stats,
                                    &mut buffer,
                                    &mut seen_buf,
                                ).await;
                                break;
                            }
                        }
                    }
                    maybe_seen = seen_rx.recv() => {
                        if let Some(entry) = maybe_seen {
                            seen_buf.push(entry);
                            if seen_buf.len() >= 100 {
                                flush_seen_only(&idx_store, &mut seen_buf).await;
                            }
                        }
                    }
                    _ = tick.tick() => {
                        flush_buffers(
                            &idx_store,
                            &idx_committer,
                            &idx_stats,
                            &mut buffer,
                            &mut seen_buf,
                        ).await;
                    }
                    changed = idx_shutdown.changed() => {
                        if changed.is_err() || *idx_shutdown.borrow() {
                            while let Ok(item) = index_rx.try_recv() {
                                buffer.push(item);
                            }
                            while let Ok(entry) = seen_rx.try_recv() {
                                seen_buf.push(entry);
                            }
                            flush_buffers(
                                &idx_store,
                                &idx_committer,
                                &idx_stats,
                                &mut buffer,
                                &mut seen_buf,
                            ).await;
                            break;
                        }
                    }
                }
            }
        });
        abort_guard.0.push(indexer_handle.abort_handle());

        // Sampler + Triage loop.
        let s_node = Arc::clone(&node);
        let s_table = Arc::clone(&table);
        let s_store = store.clone();
        let s_queue = Arc::clone(&fetch_queue);
        let s_fetch_notify = Arc::clone(&fetch_notify);
        let s_seen = Arc::clone(&seen_ring);
        let s_active = Arc::clone(&active_nodes);
        let s_bootstrap_ips = Arc::clone(&bootstrap_ips);
        let s_stats = Arc::clone(&stats);
        let mut s_shutdown = shutdown.clone();
        let max_fetches = config.max_fetches.max(1);
        let sampler_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut sample_tasks = JoinSet::new();
            let mut find_node_cooldowns: HashMap<SocketAddr, u64> = HashMap::new();

            loop {
                tokio::select! {
                    changed = s_shutdown.changed() => {
                        if changed.is_err() || *s_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = sample_tasks.join_next(), if !sample_tasks.is_empty() => {}
                    _ = interval.tick() => {
                        let q_len = s_queue.lock().await.len();
                        s_stats.set_fetch_queue_len(q_len);
                        if is_backpressured(q_len, max_fetches) {
                            s_stats.set_sampling_paused(true);
                            continue;
                        }
                        s_stats.set_sampling_paused(false);

                        let now = Utc::now().timestamp().max(0) as u64;
                        find_node_cooldowns.retain(|_, until| *until > now);

                        let (table_len, bootstrap_targets, sample_targets) = {
                            let Ok(t) = s_table.lock() else { continue };
                            let Ok(active) = s_active.lock() else { continue };
                            let Ok(bips) = s_bootstrap_ips.lock() else { continue };
                            let find_limit = if t.len() < FAST_BOOTSTRAP_TARGET_NODES {
                                4
                            } else if t.len() < EXPAND_TARGET_NODES {
                                2
                            } else {
                                0
                            };
                            let b = if find_limit > 0 {
                                t.pick_find_node_candidates(
                                    find_limit,
                                    now,
                                    &active,
                                    &find_node_cooldowns,
                                )
                            } else {
                                Vec::new()
                            };
                            let s = if t.len() >= MIN_NODES_FOR_SAMPLING {
                                t.pick_sample_candidates_excluding(4, now, &active, &bips)
                            } else {
                                Vec::new()
                            };
                            (t.len(), b, s)
                        };
                        s_stats.set_known_nodes(table_len);

                        for addr in bootstrap_targets {
                            if s_active.lock().map(|mut a| !a.insert(addr)).unwrap_or(true) {
                                continue;
                            }
                            let is_boot = s_bootstrap_ips
                                .lock()
                                .map(|b| b.contains(&addr.ip()))
                                .unwrap_or(false);
                            let cd = if is_boot {
                                BOOTSTRAP_FIND_NODE_COOLDOWN_SECS
                            } else {
                                NODE_FIND_NODE_COOLDOWN_SECS
                            };
                            find_node_cooldowns.insert(addr, now.saturating_add(cd));

                            let n = Arc::clone(&s_node);
                            let t = Arc::clone(&s_table);
                            let a = Arc::clone(&s_active);
                            let st = Arc::clone(&s_stats);
                            sample_tasks.spawn(async move {
                                let _guard = ActiveNodeGuard { set: a, addr };
                                let mut target = [0u8; NODE_ID_LEN];
                                rand::rng().fill_bytes(&mut target);
                                let res = n.send_query(addr, QueryKind::FindNode { target }).await;
                                let now = Utc::now().timestamp().max(0) as u64;
                                if let Ok(mut tbl) = t.lock() {
                                    match res {
                                        Ok(resp) => {
                                            tbl.mark_verified(addr, now);
                                            for node_info in resp.nodes {
                                                tbl.insert_discovered(node_info.addr, Some(node_info.id), now);
                                            }
                                        }
                                        Err(_) => {
                                            // Do not penalize or evict well-known bootstrap routers.
                                            if !is_boot {
                                                tbl.mark_failed(addr, now);
                                            }
                                        }
                                    }
                                    st.set_known_nodes(tbl.len());
                                }
                            });
                        }

                        for addr in sample_targets {
                            if s_active.lock().map(|mut a| !a.insert(addr)).unwrap_or(true) {
                                continue;
                            }
                            let n = Arc::clone(&s_node);
                            let t = Arc::clone(&s_table);
                            let st_db = s_store.clone();
                            let q = Arc::clone(&s_queue);
                            let fn_notify = Arc::clone(&s_fetch_notify);
                            let ring = Arc::clone(&s_seen);
                            let active = Arc::clone(&s_active);
                            let st = Arc::clone(&s_stats);
                            sample_tasks.spawn(async move {
                                let _guard = ActiveNodeGuard { set: active, addr };
                                let mut target = [0u8; NODE_ID_LEN];
                                rand::rng().fill_bytes(&mut target);
                                let res = n
                                    .send_query(addr, QueryKind::SampleInfohashes { target })
                                    .await;
                                let now = Utc::now().timestamp().max(0) as u64;
                                let mut samples = Vec::new();
                                if let Ok(mut tbl) = t.lock() {
                                    match res {
                                        Ok(resp) => {
                                            for node_info in resp.nodes {
                                                tbl.insert_discovered(
                                                    node_info.addr,
                                                    Some(node_info.id),
                                                    now,
                                                );
                                            }
                                            tbl.mark_sampled(addr, resp.interval, now);
                                            samples = resp.samples;
                                        }
                                        Err(_) => tbl.mark_failed(addr, now),
                                    }
                                    st.set_known_nodes(tbl.len());
                                }
                                if !samples.is_empty() {
                                    tracing::debug!(
                                        node = %addr,
                                        count = samples.len(),
                                        "sampled infohashes"
                                    );
                                    st.add_hashes_sampled(samples.len() as u64);
                                    triage_samples(
                                        samples,
                                        Some(addr),
                                        &st_db,
                                        &ring,
                                        &q,
                                        &fn_notify,
                                        &st,
                                        max_fetches,
                                    )
                                    .await;
                                }
                            });
                        }
                    }
                }
            }
            sample_tasks.abort_all();
        });
        abort_guard.0.push(sampler_handle.abort_handle());

        // Metadata Fetcher dispatcher (bounded globally by Semaphore(max_fetches)).
        let f_node = Arc::clone(&node);
        let f_table = Arc::clone(&table);
        let f_queue = Arc::clone(&fetch_queue);
        let f_notify = Arc::clone(&fetch_notify);
        let f_active_gp = Arc::clone(&active_get_peers_nodes);
        let f_peers_found = Arc::clone(&peers_found);
        let f_stats = Arc::clone(&stats);
        let f_banned = Arc::clone(&banned_keywords);
        let f_index_tx = index_tx.clone();
        let f_seen_tx = seen_tx.clone();
        let mut f_shutdown = shutdown.clone();
        let semaphore = Arc::new(Semaphore::new(max_fetches as usize));
        let fetcher_handle = tokio::spawn(async move {
            let mut in_flight = JoinSet::new();
            let mut idle_tick = tokio::time::interval(Duration::from_secs(1));
            idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let should_drain = tokio::select! {
                    changed = f_shutdown.changed() => {
                        if changed.is_err() || *f_shutdown.borrow() {
                            break;
                        }
                        false
                    }
                    _ = in_flight.join_next(), if !in_flight.is_empty() => true,
                    _ = f_notify.notified() => true,
                    _ = idle_tick.tick() => true,
                };
                if !should_drain {
                    continue;
                }
                while in_flight.len() < max_fetches as usize {
                    let next_item = {
                        let mut q = f_queue.lock().await;
                        let chosen_idx = {
                            let Ok(busy) = f_active_gp.lock() else {
                                break;
                            };
                            q.iter().position(|item| {
                                item.source_node.is_none_or(|src| !busy.contains(&src))
                            })
                        };
                        let item = chosen_idx.and_then(|idx| q.remove(idx));
                        f_stats.set_fetch_queue_len(q.len());
                        item
                    };
                    let Some(queued) = next_item else {
                        break;
                    };

                    let info_hash = queued.info_hash;
                    let source_node = queued.source_node;
                    let gp_guard = source_node.and_then(|src| {
                        let mut busy = f_active_gp.lock().ok()?;
                        if busy.insert(src) {
                            Some(ActiveNodeGuard {
                                set: Arc::clone(&f_active_gp),
                                addr: src,
                            })
                        } else {
                            None
                        }
                    });
                    if source_node.is_some() && gp_guard.is_none() {
                        let mut q = f_queue.lock().await;
                        q.push_front(queued);
                        f_stats.set_fetch_queue_len(q.len());
                        break;
                    }

                    let fallback_nodes = f_table
                        .lock()
                        .map(|t| t.pick_bootstrap_candidates(3))
                        .unwrap_or_default();
                    let n = Arc::clone(&f_node);
                    let tbl = Arc::clone(&f_table);
                    let sem = Arc::clone(&semaphore);
                    let pf = Arc::clone(&f_peers_found);
                    let st = Arc::clone(&f_stats);
                    let kw = Arc::clone(&f_banned);
                    let idx_tx = f_index_tx.clone();
                    let sn_tx = f_seen_tx.clone();
                    in_flight.spawn(async move {
                        let hash_hex = hex::encode(info_hash);
                        let now = Utc::now().timestamp();
                        let (peers, answering_nodes) = find_peers_for_hash(
                            &n,
                            Some(&tbl),
                            info_hash,
                            source_node,
                            &fallback_nodes,
                            Instant::now() + Duration::from_secs(5),
                        )
                        .await;
                        // Release per-node get_peers pacing lock before TCP fetch.
                        drop(gp_guard);

                        if !peers.is_empty() {
                            pf.fetch_add(peers.len() as u64, Ordering::Relaxed);
                            tracing::debug!(
                                hash = %hash_hex,
                                peers = peers.len(),
                                "found peers for infohash"
                            );
                        }

                        let _fetch_permit = match sem.acquire_owned().await {
                            Ok(p) => p,
                            Err(_) => return,
                        };
                        struct ActiveFetchGuard {
                            stats: Arc<DhtStats>,
                            generation: u64,
                            active: bool,
                        }
                        impl Drop for ActiveFetchGuard {
                            fn drop(&mut self) {
                                if self.active {
                                    self.stats.dec_active_fetches_for_gen(self.generation);
                                }
                            }
                        }
                        let active = st.inc_active_fetches_for_gen(stats_gen);
                        let _fetch_guard = ActiveFetchGuard {
                            stats: Arc::clone(&st),
                            generation: stats_gen,
                            active,
                        };
                        let Some(raw_info) = fetch_metadata_from_peers(
                            info_hash,
                            peers,
                            None,
                            Some(Arc::clone(&st)),
                            TCP_CONNECT_TIMEOUT,
                            TCP_TOTAL_TIMEOUT,
                        )
                        .await
                        else {
                            drop(_fetch_guard);
                            drop(_fetch_permit);
                            st.inc_metadata_timeouts();
                            let _ = sn_tx.send((hash_hex, now, SEEN_FLAG_CHECKED)).await;
                            return;
                        };
                        drop(_fetch_guard);
                        drop(_fetch_permit);

                        let parsed = match info::parse_info_bytes(&raw_info) {
                            Ok(p) => p,
                            Err(err) => {
                                tracing::debug!(
                                    hash = %hash_hex,
                                    error = %err,
                                    "rejected fetched info dict"
                                );
                                let _ = sn_tx.send((hash_hex, now, SEEN_FLAG_SKIPPED)).await;
                                return;
                            }
                        };

                        let custom_kw = kw.lock().map(|g| g.clone()).unwrap_or_default();
                        let category_id = match classifier::classify_torrent(
                            &parsed.name,
                            &parsed.files,
                            &custom_kw,
                        ) {
                            ClassifyOutcome::Blocked => {
                                // Safety invariant: NEVER write blocked hashes to fjall or tantivy.
                                st.add_torrents_blocked(1);
                                return;
                            }
                            ClassifyOutcome::Category(cat) => cat,
                        };

                        // Separate BEP 33 swarm scrape ONLY after metadata & safety pass.
                        let mut scrape_targets = Vec::with_capacity(3);
                        if let Some(src) = source_node {
                            scrape_targets.push(src);
                        }
                        for ans in answering_nodes {
                            if scrape_targets.len() >= 3 {
                                break;
                            }
                            if !scrape_targets.contains(&ans) {
                                scrape_targets.push(ans);
                            }
                        }
                        let scrape = if !scrape_targets.is_empty() {
                            scrape_swarm_on_nodes(
                                &n,
                                info_hash,
                                &scrape_targets,
                                Instant::now() + Duration::from_secs(2),
                            )
                            .await
                        } else {
                            SwarmScrapeOutcome::default()
                        };

                        let magnet_url = format!("magnet:?xt=urn:btih:{hash_hex}");
                        let new_torrent = NewTorrent {
                            magnet_hash: hash_hex.clone(),
                            magnet_url,
                            name: parsed.name,
                            description: None,
                            canonical_url: None,
                            published_at: now,
                            size_in_bytes: parsed.total_size,
                            seeders: scrape.seeders,
                            leechers: scrape.leechers,
                            category_id,
                            source_id: dht_source_id,
                            is_dht: true,
                            files: parsed.files,
                        };
                        let _ = idx_tx
                            .send(PendingIndexed {
                                torrent: new_torrent,
                                hash_hex,
                                ts: now,
                            })
                            .await;
                    });
                }
            }
            in_flight.abort_all();
        });
        abort_guard.0.push(fetcher_handle.abort_handle());

        // Periodic BEP 33 swarm scrape, telemetry log, & custom keyword reload loop.
        let sc_node = Arc::clone(&node);
        let sc_table = Arc::clone(&table);
        let sc_store = store.clone();
        let sc_banned = Arc::clone(&banned_keywords);
        let sc_stats = Arc::clone(&stats);
        let sc_peers_found = Arc::clone(&peers_found);
        let mut sc_shutdown = shutdown.clone();
        let skip_scrape = config.skip_periodic_scrape;
        let maintenance_handle = tokio::spawn(async move {
            struct ActiveScrapeGuard(Option<tokio::task::JoinHandle<()>>);

            impl ActiveScrapeGuard {
                fn abort_and_clear(&mut self) {
                    if let Some(handle) = self.0.take() {
                        handle.abort();
                    }
                }
            }

            impl Drop for ActiveScrapeGuard {
                fn drop(&mut self) {
                    self.abort_and_clear();
                }
            }

            let mut kw_tick = tokio::time::interval(KEYWORDS_REFRESH_INTERVAL);
            kw_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            kw_tick.tick().await;
            let mut log_tick = tokio::time::interval(TELEMETRY_LOG_INTERVAL);
            log_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            log_tick.tick().await;
            let mut scrape_tick = tokio::time::interval(SCRAPE_INTERVAL);
            scrape_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            scrape_tick.tick().await;
            let mut active_scrape = ActiveScrapeGuard(None);

            loop {
                tokio::select! {
                    changed = sc_shutdown.changed() => {
                        if changed.is_err() || *sc_shutdown.borrow() {
                            active_scrape.abort_and_clear();
                            break;
                        }
                    }
                    _ = log_tick.tick() => {
                        let snap = sc_stats.snapshot();
                        tracing::info!(
                            known_nodes = snap.known_nodes,
                            hashes_sampled = snap.hashes_sampled,
                            peers_found = sc_peers_found.load(Ordering::Relaxed),
                            torrents_indexed = snap.torrents_indexed,
                            torrents_blocked = snap.torrents_blocked,
                            metadata_timeouts = snap.metadata_timeouts,
                            fetch_queue_len = snap.fetch_queue_len,
                            active_fetches = snap.active_fetches,
                            conntrack_2m = snap.conntrack_estimate_2m,
                            "dht crawler stats"
                        );
                    }
                    _ = kw_tick.tick() => {
                        if let Ok(raw) = sc_store
                            .blocking(|s| Ok(s.get_app_setting("custom_banned_keywords")?.unwrap_or_default()))
                            .await
                        {
                            if let Ok(mut kw) = sc_banned.lock() {
                                *kw = classifier::parse_custom_banned_keywords(&raw);
                            }
                        }
                    }
                    _ = scrape_tick.tick(), if !skip_scrape => {
                        if active_scrape
                            .0
                            .as_ref()
                            .is_some_and(|handle| !handle.is_finished())
                        {
                            continue;
                        }
                        active_scrape.0 = None;

                        let task_node = Arc::clone(&sc_node);
                        let task_table = Arc::clone(&sc_table);
                        let task_store = sc_store.clone();
                        let mut task_shutdown = sc_shutdown.clone();
                        active_scrape.0 = Some(tokio::spawn(async move {
                            #[derive(Deserialize)]
                            struct ScrapeTargetProbe {
                                id: u64,
                                magnet_hash: String,
                            }

                            let targets = tokio::select! {
                                _ = task_shutdown.wait_for(|done| *done) => return,
                                res = task_store.blocking(|s| {
                                    let ks = s.keyspaces();
                                    let snapshot = s.database().snapshot();
                                    let mut out = Vec::new();
                                    for guard in snapshot.iter(&ks.latest_dht).take(SCRAPE_LATEST_LIMIT) {
                                        let Ok(id_bytes) = guard.value() else { continue };
                                        let Some(id) = decode_u64(&id_bytes) else { continue };
                                        if let Ok(Some(raw)) = snapshot.get(&ks.torrents, encode_u64(id)) {
                                            if let Ok(probe) = serde_json::from_slice::<ScrapeTargetProbe>(&raw) {
                                                out.push((probe.id, probe.magnet_hash));
                                            }
                                        }
                                    }
                                    Ok(out)
                                }) => res.unwrap_or_default(),
                            };

                            let mut updates: Vec<(u64, Option<u32>, Option<u32>)> = Vec::new();
                            for (id, hash_hex) in targets {
                                if *task_shutdown.borrow() {
                                    break;
                                }
                                let Ok(raw) = hex::decode(&hash_hex) else { continue };
                                let Ok(info_hash) = <[u8; INFO_HASH_LEN]>::try_from(raw.as_slice()) else {
                                    continue;
                                };
                                let nodes = task_table
                                    .lock()
                                    .map(|t| t.pick_bootstrap_candidates(3))
                                    .unwrap_or_default();
                                if nodes.is_empty() {
                                    break;
                                }
                                let outcome = tokio::select! {
                                    _ = task_shutdown.wait_for(|done| *done) => break,
                                    outcome = scrape_swarm_on_nodes(
                                        &task_node,
                                        info_hash,
                                        &nodes,
                                        Instant::now() + Duration::from_secs(4),
                                    ) => outcome,
                                };
                                if outcome.seeders.is_some() || outcome.leechers.is_some() {
                                    updates.push((id, outcome.seeders, outcome.leechers));
                                    if updates.len() >= SCRAPE_FLUSH_BATCH_SIZE {
                                        let batch = std::mem::take(&mut updates);
                                        let _ = task_store
                                            .blocking(move |s| {
                                                torrents::apply_scrape_updates_batch(&s, &batch)
                                            })
                                            .await;
                                    }
                                }
                            }
                            if !updates.is_empty() {
                                let _ = task_store
                                    .blocking(move |s| {
                                        torrents::apply_scrape_updates_batch(&s, &updates)
                                    })
                                    .await;
                            }
                        }));
                    }
                }
            }
        });
        abort_guard.0.push(maintenance_handle.abort_handle());

        let mut end_shutdown = shutdown;
        let _ = end_shutdown.wait_for(|done| *done).await;

        drop(index_tx);
        drop(seen_tx);
        let _ = sampler_handle.await;
        let _ = fetcher_handle.await;
        let _ = maintenance_handle.await;
        let _ = indexer_handle.await;
        let _ = recv_handle.await;

        // Graceful shutdown: persist best nodes into dht_nodes.
        let snapshot = table
            .lock()
            .map(|t| t.snapshot_for_db(SAVED_NODES_LIMIT))
            .unwrap_or_default();
        if !snapshot.is_empty() {
            let _ = store.blocking(move |s| s.save_dht_nodes(&snapshot)).await;
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn triage_samples(
    mut samples: Vec<[u8; INFO_HASH_LEN]>,
    source_node: Option<SocketAddr>,
    store: &Store,
    seen_ring: &Arc<Mutex<SeenRing>>,
    fetch_queue: &Arc<tokio::sync::Mutex<VecDeque<QueuedHash>>>,
    fetch_notify: &Notify,
    stats: &Arc<DhtStats>,
    max_fetches: u32,
) {
    samples.shuffle(&mut rand::rng());
    samples.truncate(SAMPLES_PER_RESPONSE);

    let mut fresh = Vec::new();
    {
        let Ok(ring) = seen_ring.lock() else { return };
        for h in samples {
            if !ring.contains(&h) {
                fresh.push(h);
            }
        }
    }
    if fresh.is_empty() {
        return;
    }

    let hex_batch = Arc::new(fresh.iter().map(hex::encode).collect::<Vec<String>>());
    let hex_for_db = Arc::clone(&hex_batch);
    let (db_seen, db_existing) = store
        .blocking(move |s| {
            let seen = s.seen_hashes(&hex_for_db)?;
            let existing = torrents::existing_hashes(&s, &hex_for_db)?;
            Ok((seen, existing))
        })
        .await
        .unwrap_or_default();

    let mut to_enqueue = Vec::new();
    {
        let Ok(mut ring) = seen_ring.lock() else {
            return;
        };
        for (h, hx) in fresh.into_iter().zip(hex_batch.iter()) {
            ring.insert(h);
            if !db_seen.contains(hx) && !db_existing.contains(hx) {
                to_enqueue.push(QueuedHash {
                    info_hash: h,
                    source_node,
                });
            }
        }
    }

    if !to_enqueue.is_empty() {
        let mut pushed = false;
        {
            let mut q = fetch_queue.lock().await;
            for item in to_enqueue {
                if is_backpressured(q.len(), max_fetches) {
                    stats.set_sampling_paused(true);
                    break;
                }
                q.push_front(item);
                pushed = true;
            }
            stats.set_fetch_queue_len(q.len());
        }
        if pushed {
            fetch_notify.notify_one();
        }
    }
}

async fn flush_seen_only(store: &Store, seen_buf: &mut Vec<(String, i64, u8)>) {
    if seen_buf.is_empty() {
        return;
    }
    let batch = std::mem::take(seen_buf);
    if let Err(err) = store.blocking(move |s| s.mark_seen(&batch)).await {
        tracing::warn!(error = %err, "failed to flush dht seen hashes");
    }
}

async fn flush_buffers(
    store: &Store,
    committer: &OutboxCommitterHandle,
    stats: &Arc<DhtStats>,
    buffer: &mut Vec<PendingIndexed>,
    seen_buf: &mut Vec<(String, i64, u8)>,
) {
    if buffer.is_empty() && seen_buf.is_empty() {
        return;
    }
    let pending = std::mem::take(buffer);
    let mut seen_entries = std::mem::take(seen_buf);
    let mut torrents_batch = Vec::with_capacity(pending.len());
    for item in pending {
        seen_entries.push((item.hash_hex, item.ts, SEEN_FLAG_INDEXED));
        torrents_batch.push(item.torrent);
    }

    if torrents_batch.is_empty() {
        if let Err(err) = store.blocking(move |s| s.mark_seen(&seen_entries)).await {
            tracing::warn!(error = %err, "failed to flush dht seen hashes");
        }
        return;
    }

    match store
        .blocking(move |s| {
            let recs = torrents::index_torrents_deferred(&s, torrents_batch)?;
            if !seen_entries.is_empty() {
                s.mark_seen(&seen_entries)?;
            }
            Ok(recs)
        })
        .await
    {
        Ok(records) => {
            let count = records.len();
            committer.notify_written(count);
            stats.add_torrents_indexed(count as u64);
            for rec in records {
                stats.emit_discovered(rec);
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to flush deferred dht torrent batch");
        }
    }
}

/// Extract validated `TorrentFile` entries from raw info bytes, checking privacy and CSAM safety.
pub(crate) fn validate_refreshed_files(
    raw_info: &[u8],
    custom_banned_keywords: &[String],
) -> Option<Vec<TorrentFile>> {
    let parsed = info::parse_info_bytes(raw_info).ok()?;
    match classifier::classify_torrent(&parsed.name, &parsed.files, custom_banned_keywords) {
        ClassifyOutcome::Blocked => None,
        ClassifyOutcome::Category(_) => Some(parsed.files),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::dht::bencode::{self, BValue};
    use crate::dht::node::fake::FakeTransport;

    #[test]
    fn backpressure_and_seen_ring_rotate_correctly() {
        assert!(!is_backpressured(199, 8));
        assert!(is_backpressured(200, 8));
        assert!(!is_backpressured(599, 24));
        assert!(is_backpressured(600, 24));

        let mut ring = SeenRing::new(2);
        let h1 = [1u8; 20];
        let h2 = [2u8; 20];
        let h3 = [3u8; 20];
        let h4 = [4u8; 20];
        let h5 = [5u8; 20];
        ring.insert(h1);
        ring.insert(h2);
        ring.insert(h3);
        assert!(ring.contains(&h1));
        assert!(ring.contains(&h3));
        ring.insert(h4);
        ring.insert(h5);
        assert!(!ring.contains(&h1));
        assert!(ring.contains(&h5));
    }

    #[tokio::test]
    async fn sampler_pauses_under_backpressure_and_resumes_when_drained() {
        let (store, _dir) = Store::open_temp().unwrap();
        let (comm_stop_tx, comm_stop_rx) = watch::channel(false);
        let committer = torrents::spawn_outbox_committer(
            store.clone(),
            Duration::from_secs(10),
            10,
            comm_stop_rx,
        );

        let responder = Arc::new(|_addr: SocketAddr, pkt: &[u8]| {
            let val = bencode::decode(pkt).ok()?;
            let tx = val.dict_get_bytes(b"t")?;
            let q = val.dict_get_bytes(b"q")?;
            let mut r = BTreeMap::new();
            if q == b"sample_infohashes" {
                r.insert(b"interval".to_vec(), BValue::Int(600));
                r.insert(b"samples".to_vec(), BValue::Bytes(vec![]));
            }
            Some(FakeTransport::encode_ok_response(tx, r))
        });
        let transport = Arc::new(FakeTransport::new(Some(responder)));
        let stats = Arc::new(DhtStats::new());
        let node = Arc::new(DhtNode::new(transport.clone(), 50, Arc::clone(&stats)));
        let table = Arc::new(Mutex::new(NodeTable::new()));
        let max_fetches = 1u32;

        // Pre-seed 25 fake hashes via queue test: fill via sample response then verify pause.
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let seed_addr: SocketAddr = "1.1.1.1:6881".parse().unwrap();

        // Populate store with 1 already-known hash so triage checks fjall seen/existing.
        let existing_hash = [0xABu8; 20];
        let existing_hex = hex::encode(existing_hash);
        store
            .mark_seen(&[(
                existing_hex.clone(),
                Utc::now().timestamp(),
                SEEN_FLAG_CHECKED,
            )])
            .unwrap();

        // Inject a response returning 25+ hashes? BEP 51 triage takes up to 8 per response, so
        // test triage + queue pause directly using is_backpressured + full crawler with 1 node.
        let samples: Vec<[u8; 20]> = (0u8..8).map(|i| [i + 1; 20]).collect();
        let ring = Arc::new(Mutex::new(SeenRing::new(100)));
        let queue = Arc::new(tokio::sync::Mutex::new(VecDeque::new()));
        let notify = Notify::new();
        triage_samples(
            vec![existing_hash, samples[0]],
            Some(seed_addr),
            &store,
            &ring,
            &queue,
            &notify,
            &stats,
            max_fetches,
        )
        .await;
        assert_eq!(queue.lock().await.len(), 1);
        assert_eq!(queue.lock().await[0].info_hash, samples[0]);
        assert_eq!(queue.lock().await[0].source_node, Some(seed_addr));

        // Fill queue to max_fetches * 25 (25) -> triage refuses to enqueue beyond cap & pauses.
        for i in 0..25u8 {
            triage_samples(
                vec![[0xD0 + i; 20]],
                Some(seed_addr),
                &store,
                &ring,
                &queue,
                &notify,
                &stats,
                max_fetches,
            )
            .await;
        }
        assert_eq!(queue.lock().await.len(), 25);
        assert!(stats.snapshot().sampling_paused_backpressure);

        // Pre-fill queue above max_fetches * 25 (25) so even after the single fetch worker pops 1,
        // queue stays >= 25 and the real sampler loop pauses (0 sample_infohashes UDP packets).
        let full_queue: VecDeque<QueuedHash> = (0u8..30)
            .map(|i| QueuedHash {
                info_hash: [0xD0 + i; 20],
                source_node: None,
            })
            .collect();
        let bp_transport = Arc::new(FakeTransport::new(None));
        let bp_stats = Arc::new(DhtStats::new());
        let bp_node = Arc::new(DhtNode::new(
            bp_transport.clone(),
            50,
            Arc::clone(&bp_stats),
        ));
        let bp_table = Arc::new(Mutex::new(NodeTable::new()));
        let (bp_tx, bp_rx) = watch::channel(false);
        let bp_handle = spawn_crawler_with_queue(
            bp_node,
            bp_table,
            store.clone(),
            committer.clone(),
            Arc::clone(&bp_stats),
            CrawlerConfig {
                max_fetches: 1,
                seed_nodes: vec![seed_addr],
                skip_bootstrap_dns: true,
                skip_periodic_scrape: true,
            },
            full_queue,
            bp_rx,
        );
        tokio::time::sleep(Duration::from_millis(320)).await;
        assert!(bp_stats.snapshot().sampling_paused_backpressure);
        let sent_sample_queries = bp_transport
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, pkt)| {
                bencode::decode(pkt)
                    .ok()
                    .and_then(|v| v.dict_get_bytes(b"q").map(|q| q == b"sample_infohashes"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(sent_sample_queries, 0);
        let _ = bp_tx.send(true);
        let _ = bp_handle.await;

        // Verify crawler shuts down cleanly and saves seed node without any DNS/network calls.
        let handle = spawn_crawler(
            node,
            table,
            store.clone(),
            committer.clone(),
            stats,
            CrawlerConfig {
                max_fetches: 1,
                seed_nodes: vec![seed_addr],
                skip_bootstrap_dns: true,
                skip_periodic_scrape: true,
            },
            shutdown_rx,
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _ = shutdown_tx.send(true);
        let _ = handle.await;

        let saved = store.load_dht_nodes(10).unwrap();
        assert!(saved.contains(&seed_addr.to_string()));

        let _ = comm_stop_tx.send(true);
        committer.wait_stopped().await;
    }

    #[test]
    fn blocked_hash_never_written_to_fjall_or_tantivy() {
        let (store, _dir) = Store::open_temp().unwrap();
        let bad_hash = "b".repeat(40);
        let mut bad_info = BTreeMap::new();
        bad_info.insert(b"length".to_vec(), BValue::Int(4096));
        bad_info.insert(b"name".to_vec(), BValue::Bytes(b"csam.pack.mp4".to_vec()));
        assert!(validate_refreshed_files(&bencode::encode(&BValue::Dict(bad_info)), &[]).is_none());

        assert!(store
            .seen_hashes(std::slice::from_ref(&bad_hash))
            .unwrap()
            .is_empty());
        assert!(torrents::get_torrent_by_hash(&store, &bad_hash)
            .unwrap()
            .is_none());
        assert!(store.keyspaces().outbox.is_empty().unwrap());
        assert_eq!(store.check_index_health().unwrap(), 0);
    }

    #[tokio::test]
    async fn find_peers_uses_scrape_false_source_first_and_one_hop_fallback() {
        let src: SocketAddr = "1.1.1.1:6881".parse().unwrap();
        let hop: SocketAddr = "8.8.8.8:6881".parse().unwrap();
        let target_peer: SocketAddr = "9.9.9.9:51413".parse().unwrap();

        let responder = Arc::new(move |addr: SocketAddr, pkt: &[u8]| {
            let val = bencode::decode_lenient(pkt).ok()?;
            assert_eq!(val.dict_get_int(b"ro"), Some(1));
            assert!(val
                .dict_get_dict(b"a")
                .and_then(|a| a.get(b"scrape".as_slice()))
                .is_none());
            let tx = val.dict_get_bytes(b"t")?;
            let mut r = BTreeMap::new();
            if addr == src {
                let mut nodes = Vec::new();
                nodes.extend_from_slice(&[5u8; 20]);
                nodes.extend_from_slice(&[8, 8, 8, 8]);
                nodes.extend_from_slice(&6881u16.to_be_bytes());
                r.insert(b"nodes".to_vec(), BValue::Bytes(nodes));
            } else if addr == hop {
                r.insert(
                    b"values".to_vec(),
                    BValue::List(vec![BValue::Bytes(vec![9, 9, 9, 9, 0xC8, 0xD5])]),
                );
            }
            Some(FakeTransport::encode_ok_response(tx, r))
        });

        let transport = Arc::new(FakeTransport::new(Some(responder)));
        let stats = Arc::new(DhtStats::new());
        let node = Arc::new(DhtNode::new(transport.clone(), 100, stats));
        let table = Arc::new(Mutex::new(NodeTable::new()));
        let (tx, rx) = watch::channel(false);
        let recv = node.spawn_recv_loop(rx);

        let (peers, answering) = find_peers_for_hash(
            &node,
            Some(&table),
            [0x33; 20],
            Some(src),
            &[],
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert_eq!(peers, vec![target_peer]);
        assert_eq!(answering, vec![src, hop]);
        assert_eq!(table.lock().unwrap().len(), 1);

        let _ = tx.send(true);
        let _ = recv.await;
    }

    #[test]
    fn validate_refreshed_files_blocks_csam_and_private() {
        let mut bad = BTreeMap::new();
        bad.insert(b"length".to_vec(), BValue::Int(4096));
        bad.insert(b"name".to_vec(), BValue::Bytes(b"csam.pack.mp4".to_vec()));
        assert!(validate_refreshed_files(&bencode::encode(&BValue::Dict(bad)), &[]).is_none());

        let mut priv_t = BTreeMap::new();
        priv_t.insert(b"length".to_vec(), BValue::Int(4096));
        priv_t.insert(b"name".to_vec(), BValue::Bytes(b"safe.mkv".to_vec()));
        priv_t.insert(b"private".to_vec(), BValue::Int(1));
        assert!(validate_refreshed_files(&bencode::encode(&BValue::Dict(priv_t)), &[]).is_none());

        let mut ok = BTreeMap::new();
        ok.insert(b"length".to_vec(), BValue::Int(4096));
        ok.insert(b"name".to_vec(), BValue::Bytes(b"safe.mkv".to_vec()));
        assert_eq!(
            validate_refreshed_files(&bencode::encode(&BValue::Dict(ok)), &[])
                .unwrap()
                .len(),
            1
        );
    }
}
