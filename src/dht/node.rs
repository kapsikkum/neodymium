use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::RngCore;
use thiserror::Error;
use tokio::net::UdpSocket;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::db::DbError;
use crate::dht::info::InfoError;
use crate::dht::krpc::{self, KrpcMessage, KrpcResponse, INFO_HASH_LEN, NODE_ID_LEN};
use crate::dht::peer_wire::PeerWireError;
use crate::dht::stats::DhtStats;
use crate::net_safety::is_globally_routable_ip;

/// Default timeout for waiting on a single KRPC UDP response.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_UDP_PACKET_BYTES: usize = 4096;

/// Boxed `Send` future alias used by object-safe [`Transport`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors emitted by the DHT node, crawler, metadata fetcher, and runner.
#[derive(Debug, Error)]
pub enum DhtError {
    #[error("refusing to contact non-public or port-0 address {0}")]
    DisallowedAddress(SocketAddr),
    #[error("address family mismatch for socket targeting {0}")]
    AddressFamilyMismatch(SocketAddr),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("request timed out")]
    Timeout,
    #[error("remote DHT node returned error")]
    RemoteError,
    #[error("ephemeral DHT packet budget exhausted")]
    PacketBudgetExceeded,
    #[error("peer-wire error: {0}")]
    PeerWire(#[from] PeerWireError),
    #[error("info validation error: {0}")]
    Info(#[from] InfoError),
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("invalid info-hash: {0}")]
    InvalidInfoHash(String),
    #[error("DHT node is shutting down")]
    ShuttingDown,
}

/// Abstract UDP datagram transport allowing deterministic offline tests with zero network I/O.
pub trait Transport: Send + Sync {
    fn send_to<'a>(&'a self, buf: &'a [u8], addr: SocketAddr) -> BoxFuture<'a, io::Result<usize>>;
    fn recv_from<'a>(&'a self, buf: &'a mut [u8])
        -> BoxFuture<'a, io::Result<(usize, SocketAddr)>>;
    fn is_ipv4_only(&self) -> bool {
        true
    }
}

/// Production UDP socket transport.
pub struct UdpTransport {
    socket: UdpSocket,
    ipv4_only: bool,
}

impl UdpTransport {
    /// Bind a UDP socket to the given address.
    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr).await?;
        Ok(Self {
            socket,
            ipv4_only: addr.is_ipv4(),
        })
    }

    /// Bind an IPv4 UDP socket to `0.0.0.0:0`.
    pub async fn bind_v4() -> io::Result<Self> {
        Self::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await
    }
}

impl Transport for UdpTransport {
    fn send_to<'a>(&'a self, buf: &'a [u8], addr: SocketAddr) -> BoxFuture<'a, io::Result<usize>> {
        Box::pin(async move { self.socket.send_to(buf, addr).await })
    }

    fn recv_from<'a>(
        &'a self,
        buf: &'a mut [u8],
    ) -> BoxFuture<'a, io::Result<(usize, SocketAddr)>> {
        Box::pin(async move { self.socket.recv_from(buf).await })
    }

    fn is_ipv4_only(&self) -> bool {
        self.ipv4_only
    }
}

/// Strict global UDP token bucket enforcing a tight steady rate (`max_pps`) with burst = 1.
pub struct TokenBucket {
    rate_per_sec: f64,
    tokens: f64,
    last_refill: Instant,
}

impl TokenBucket {
    pub fn new(max_pps: u32) -> Self {
        Self {
            rate_per_sec: f64::from(max_pps.max(1)),
            tokens: 1.0,
            last_refill: Instant::now(),
        }
    }

    pub async fn acquire(&mut self) {
        loop {
            let now = Instant::now();
            let elapsed = now
                .saturating_duration_since(self.last_refill)
                .as_secs_f64();
            self.last_refill = now;
            self.tokens = (self.tokens + elapsed * self.rate_per_sec).min(1.0);
            if self.tokens >= 1.0 {
                self.tokens -= 1.0;
                return;
            }
            let wait_secs = (1.0 - self.tokens) / self.rate_per_sec;
            tokio::time::sleep(Duration::from_secs_f64(wait_secs.max(0.001))).await;
        }
    }
}

/// Outgoing read-only KRPC query kinds (all carry BEP 43 `"ro": 1`).
#[derive(Debug, Clone, Copy)]
pub enum QueryKind {
    Ping,
    FindNode {
        target: [u8; NODE_ID_LEN],
    },
    SampleInfohashes {
        target: [u8; NODE_ID_LEN],
    },
    GetPeers {
        info_hash: [u8; INFO_HASH_LEN],
        scrape: bool,
    },
}

/// Read-only Mainline DHT node owning the single global UDP token bucket.
///
/// Every outgoing UDP packet MUST pass through [`DhtNode::send_query`].
pub struct DhtNode {
    node_id: [u8; NODE_ID_LEN],
    transport: Arc<dyn Transport>,
    bucket: tokio::sync::Mutex<TokenBucket>,
    pending: Arc<Mutex<HashMap<Vec<u8>, oneshot::Sender<KrpcResponse>>>>,
    next_tx: AtomicU16,
    stats: Arc<DhtStats>,
    remaining_budget: Option<AtomicU32>,
    query_timeout: Duration,
}

impl DhtNode {
    pub fn new(transport: Arc<dyn Transport>, max_pps: u32, stats: Arc<DhtStats>) -> Self {
        Self::with_options(transport, max_pps, stats, None, QUERY_TIMEOUT)
    }

    pub fn with_budget(
        transport: Arc<dyn Transport>,
        max_pps: u32,
        stats: Arc<DhtStats>,
        packet_budget: u32,
        query_timeout: Duration,
    ) -> Self {
        Self::with_options(
            transport,
            max_pps,
            stats,
            Some(packet_budget),
            query_timeout,
        )
    }

    fn with_options(
        transport: Arc<dyn Transport>,
        max_pps: u32,
        stats: Arc<DhtStats>,
        packet_budget: Option<u32>,
        query_timeout: Duration,
    ) -> Self {
        let mut node_id = [0u8; NODE_ID_LEN];
        rand::thread_rng().fill_bytes(&mut node_id);
        Self {
            node_id,
            transport,
            bucket: tokio::sync::Mutex::new(TokenBucket::new(max_pps)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_tx: AtomicU16::new(1),
            stats,
            remaining_budget: packet_budget.map(AtomicU32::new),
            query_timeout,
        }
    }

    pub fn node_id(&self) -> [u8; NODE_ID_LEN] {
        self.node_id
    }

    pub fn is_ipv4_only(&self) -> bool {
        self.transport.is_ipv4_only()
    }

    /// Rate-limit, bogon-check, encode (with BEP 43 `"ro": 1`), send, and await a KRPC response.
    pub async fn send_query(
        &self,
        addr: SocketAddr,
        query: QueryKind,
    ) -> Result<KrpcResponse, DhtError> {
        if addr.port() == 0 || !is_globally_routable_ip(addr.ip()) {
            return Err(DhtError::DisallowedAddress(addr));
        }
        if self.transport.is_ipv4_only() && addr.is_ipv6() {
            return Err(DhtError::AddressFamilyMismatch(addr));
        }
        if let Some(ref budget) = self.remaining_budget {
            let prev = budget.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1));
            if prev.is_err() {
                return Err(DhtError::PacketBudgetExceeded);
            }
        }

        // Single global UDP token bucket — no bypass path exists.
        self.bucket.lock().await.acquire().await;

        let tx_id = self
            .next_tx
            .fetch_add(1, Ordering::Relaxed)
            .to_be_bytes()
            .to_vec();
        let pkt = match query {
            QueryKind::Ping => krpc::encode_ping(&tx_id, self.node_id),
            QueryKind::FindNode { target } => krpc::encode_find_node(&tx_id, self.node_id, target),
            QueryKind::SampleInfohashes { target } => {
                krpc::encode_sample_infohashes(&tx_id, self.node_id, target)
            }
            QueryKind::GetPeers { info_hash, scrape } => {
                krpc::encode_get_peers(&tx_id, self.node_id, info_hash, scrape)
            }
        };

        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().map_err(|_| DhtError::ShuttingDown)?;
            guard.insert(tx_id.clone(), tx);
        }

        if let Err(err) = self.transport.send_to(&pkt, addr).await {
            if let Ok(mut guard) = self.pending.lock() {
                guard.remove(&tx_id);
            }
            return Err(DhtError::Io(err));
        }
        self.stats.record_packet_out(addr.ip(), pkt.len());

        match tokio::time::timeout(self.query_timeout, rx).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => Err(DhtError::RemoteError),
            Err(_) => {
                if let Ok(mut guard) = self.pending.lock() {
                    guard.remove(&tx_id);
                }
                Err(DhtError::Timeout)
            }
        }
    }

    /// Spawn the UDP receive loop; silently ignores incoming queries (BEP 43) and bogon sources.
    pub fn spawn_recv_loop(&self, mut shutdown: watch::Receiver<bool>) -> JoinHandle<()> {
        let transport = Arc::clone(&self.transport);
        let pending = Arc::clone(&self.pending);
        let stats = Arc::clone(&self.stats);

        tokio::spawn(async move {
            let mut buf = vec![0u8; MAX_UDP_PACKET_BYTES];
            loop {
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    recv = transport.recv_from(&mut buf) => {
                        match recv {
                            Ok((len, from)) => {
                                if !is_globally_routable_ip(from.ip()) {
                                    continue;
                                }
                                stats.record_packet_in(len);
                                match krpc::decode_message(&buf[..len]) {
                                    Ok(KrpcMessage::Response { tx_id, body }) => {
                                        let waiter = pending
                                            .lock()
                                            .ok()
                                            .and_then(|mut map| map.remove(&tx_id));
                                        if let Some(tx) = waiter {
                                            let _ = tx.send(*body);
                                        }
                                    }
                                    Ok(KrpcMessage::Error { tx_id, .. }) => {
                                        if let Ok(mut map) = pending.lock() {
                                            map.remove(&tx_id);
                                        }
                                    }
                                    Ok(KrpcMessage::IncomingQuery) => {
                                        // BEP 43 read-only node: never reply to incoming queries.
                                    }
                                    Err(_) => {}
                                }
                            }
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        }
                    }
                }
            }
            if let Ok(mut map) = pending.lock() {
                map.clear();
            }
        })
    }
}

/// Deterministic in-memory UDP transport for offline DHT unit tests.
#[cfg(test)]
pub mod fake {
    use std::collections::BTreeMap;

    use tokio::sync::{mpsc, Mutex as AsyncMutex};

    use super::*;
    use crate::dht::bencode::{self, BValue};

    pub type FakeResponder = Arc<dyn Fn(SocketAddr, &[u8]) -> Option<Vec<u8>> + Send + Sync>;
    pub type SentPackets = Arc<Mutex<Vec<(Instant, SocketAddr, Vec<u8>)>>>;

    pub struct FakeTransport {
        pub sent: SentPackets,
        inbound_tx: mpsc::UnboundedSender<(SocketAddr, Vec<u8>)>,
        inbound_rx: AsyncMutex<mpsc::UnboundedReceiver<(SocketAddr, Vec<u8>)>>,
        responder: Option<FakeResponder>,
    }

    impl FakeTransport {
        pub fn new(responder: Option<FakeResponder>) -> Self {
            let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
            Self {
                sent: Arc::new(Mutex::new(Vec::new())),
                inbound_tx,
                inbound_rx: AsyncMutex::new(inbound_rx),
                responder,
            }
        }

        pub fn inject(&self, from: SocketAddr, packet: Vec<u8>) {
            let _ = self.inbound_tx.send((from, packet));
        }

        pub fn sent_count(&self) -> usize {
            self.sent.lock().map(|g| g.len()).unwrap_or(0)
        }

        pub fn encode_ok_response(tx_id: &[u8], extra: BTreeMap<Vec<u8>, BValue>) -> Vec<u8> {
            let mut r = extra;
            r.entry(b"id".to_vec())
                .or_insert_with(|| BValue::Bytes(vec![0x77; 20]));
            let mut root = BTreeMap::new();
            root.insert(b"r".to_vec(), BValue::Dict(r));
            root.insert(b"t".to_vec(), BValue::Bytes(tx_id.to_vec()));
            root.insert(b"y".to_vec(), BValue::Bytes(b"r".to_vec()));
            bencode::encode(&BValue::Dict(root))
        }
    }

    impl Transport for FakeTransport {
        fn send_to<'a>(
            &'a self,
            buf: &'a [u8],
            addr: SocketAddr,
        ) -> BoxFuture<'a, io::Result<usize>> {
            let payload = buf.to_vec();
            Box::pin(async move {
                if let Ok(mut guard) = self.sent.lock() {
                    guard.push((Instant::now(), addr, payload.clone()));
                }
                if let Some(ref responder) = self.responder {
                    if let Some(reply) = responder(addr, &payload) {
                        let _ = self.inbound_tx.send((addr, reply));
                    }
                }
                Ok(payload.len())
            })
        }

        fn recv_from<'a>(
            &'a self,
            buf: &'a mut [u8],
        ) -> BoxFuture<'a, io::Result<(usize, SocketAddr)>> {
            Box::pin(async move {
                let mut rx = self.inbound_rx.lock().await;
                match rx.recv().await {
                    Some((addr, data)) => {
                        let n = data.len().min(buf.len());
                        buf[..n].copy_from_slice(&data[..n]);
                        Ok((n, addr))
                    }
                    None => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed")),
                }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeTransport;
    use super::*;
    use crate::dht::bencode;

    #[tokio::test]
    async fn token_bucket_enforces_global_rate_cap_and_rejects_bogon_ips() {
        let responder = Arc::new(|_addr: SocketAddr, pkt: &[u8]| {
            let val = bencode::decode(pkt).ok()?;
            let tx = val.dict_get_bytes(b"t")?;
            Some(FakeTransport::encode_ok_response(tx, Default::default()))
        });
        let transport = Arc::new(FakeTransport::new(Some(responder)));
        let stats = Arc::new(DhtStats::new());
        let node = Arc::new(DhtNode::new(transport.clone(), 20, stats.clone()));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let recv_handle = node.spawn_recv_loop(shutdown_rx);

        // Bogon destinations are rejected before touching transport or token bucket.
        for bad in ["127.0.0.1:6881", "192.168.1.1:6881", "10.0.0.1:6881"] {
            let addr: SocketAddr = bad.parse().unwrap();
            assert!(matches!(
                node.send_query(addr, QueryKind::Ping).await,
                Err(DhtError::DisallowedAddress(_))
            ));
        }
        assert_eq!(transport.sent_count(), 0);

        // 6 queries at 20 pkt/s with burst=1 require >= 5 * 50ms = 250ms total.
        let pub_addr: SocketAddr = "1.1.1.1:6881".parse().unwrap();
        let start = Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..6 {
            let n = Arc::clone(&node);
            tasks.push(tokio::spawn(async move {
                n.send_query(pub_addr, QueryKind::Ping).await
            }));
        }
        for t in tasks {
            assert!(t.await.unwrap().is_ok());
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(200),
            "expected rate-limited elapsed >= 200ms, got {elapsed:?}"
        );
        assert_eq!(transport.sent_count(), 6);
        assert_eq!(stats.snapshot().conntrack_estimate_2m, 1);

        // Incoming query produces zero reply packets (BEP 43).
        let incoming = krpc::encode_ping(b"in", [0x12; 20]);
        transport.inject(pub_addr, incoming);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(transport.sent_count(), 6);

        let _ = shutdown_tx.send(true);
        let _ = recv_handle.await;
    }
}
