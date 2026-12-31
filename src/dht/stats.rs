use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::Serialize;
use tokio::sync::broadcast;

use crate::db::TorrentRecord;
use crate::dht::presets::EffectiveDhtConfig;

const CONNTRACK_WINDOW: Duration = Duration::from_secs(120);
const RATE_WINDOW: Duration = Duration::from_secs(5);
const HISTORY_WINDOW_SECS: i64 = 120;
const HISTORY_CAPACITY: usize = 121;
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Live snapshot of DHT crawler throughput, backpressure, and router conntrack metrics.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DhtStatsSnapshot {
    pub sampled_at: i64,
    pub running: bool,
    pub preset: String,
    pub max_pps: u32,
    pub max_fetches: u32,
    pub packets_sent_total: u64,
    pub packets_per_sec: f64,
    pub bytes_out_per_sec: f64,
    pub bytes_in_per_sec: f64,
    pub conntrack_estimate_2m: usize,
    pub known_nodes: usize,
    pub fetch_queue_len: usize,
    pub active_fetches: usize,
    pub sampling_paused_backpressure: bool,
    pub hashes_sampled: u64,
    pub torrents_indexed: u64,
    pub torrents_blocked: u64,
    pub metadata_timeouts: u64,
}

/// One second of chart history from an emitted stats snapshot.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct DhtRateSample {
    pub sampled_at: i64,
    pub bytes_in_per_sec: f64,
    pub bytes_out_per_sec: f64,
    pub packets_per_sec: f64,
}

/// Real-time events broadcast to `/dht` SSE subscribers.
#[derive(Debug, Clone)]
pub enum DhtEvent {
    Stats(DhtStatsSnapshot),
    Discovered(TorrentRecord),
}

struct StatsInner {
    generation: u64,
    config: EffectiveDhtConfig,
    running: bool,
    packets_sent_total: u64,
    bytes_out_total: u64,
    bytes_in_total: u64,
    rate_samples: VecDeque<(Instant, u64, u64, u64)>,
    history: VecDeque<DhtRateSample>,
    recent_ips: HashMap<IpAddr, Instant>,
    known_nodes: usize,
    fetch_queue_len: usize,
    active_fetches: usize,
    sampling_paused_backpressure: bool,
    hashes_sampled: u64,
    torrents_indexed: u64,
    torrents_blocked: u64,
    metadata_timeouts: u64,
}

impl StatsInner {
    fn new() -> Self {
        let now = Instant::now();
        let mut rate_samples = VecDeque::new();
        rate_samples.push_back((now, 0, 0, 0));
        Self {
            generation: 0,
            config: EffectiveDhtConfig::default(),
            running: false,
            packets_sent_total: 0,
            bytes_out_total: 0,
            bytes_in_total: 0,
            rate_samples,
            history: VecDeque::new(),
            recent_ips: HashMap::new(),
            known_nodes: 0,
            fetch_queue_len: 0,
            active_fetches: 0,
            sampling_paused_backpressure: false,
            hashes_sampled: 0,
            torrents_indexed: 0,
            torrents_blocked: 0,
            metadata_timeouts: 0,
        }
    }

    fn prune(&mut self, now: Instant) {
        self.recent_ips
            .retain(|_, seen_at| now.saturating_duration_since(*seen_at) <= CONNTRACK_WINDOW);
        while self.rate_samples.len() > 2 {
            let Some(&(ts, _, _, _)) = self.rate_samples.front() else {
                break;
            };
            if now.saturating_duration_since(ts) > RATE_WINDOW {
                self.rate_samples.pop_front();
            } else {
                break;
            }
        }
    }

    fn snapshot_at(&mut self, now: Instant, sampled_at: i64) -> DhtStatsSnapshot {
        self.prune(now);
        self.rate_samples.push_back((
            now,
            self.packets_sent_total,
            self.bytes_out_total,
            self.bytes_in_total,
        ));
        let (pps, bytes_out_ps, bytes_in_ps) =
            match (self.rate_samples.front(), self.rate_samples.back()) {
                (Some(&(t0, p0, bo0, bi0)), Some(&(t1, p1, bo1, bi1))) => {
                    let dt = t1.saturating_duration_since(t0).as_secs_f64();
                    if dt >= 0.1 {
                        (
                            p1.saturating_sub(p0) as f64 / dt,
                            bo1.saturating_sub(bo0) as f64 / dt,
                            bi1.saturating_sub(bi0) as f64 / dt,
                        )
                    } else {
                        (0.0, 0.0, 0.0)
                    }
                }
                _ => (0.0, 0.0, 0.0),
            };

        DhtStatsSnapshot {
            sampled_at,
            running: self.running,
            preset: self.config.preset.clone(),
            max_pps: self.config.max_pps,
            max_fetches: self.config.max_fetches,
            packets_sent_total: self.packets_sent_total,
            packets_per_sec: pps,
            bytes_out_per_sec: bytes_out_ps,
            bytes_in_per_sec: bytes_in_ps,
            conntrack_estimate_2m: self.recent_ips.len(),
            known_nodes: self.known_nodes,
            fetch_queue_len: self.fetch_queue_len,
            active_fetches: self.active_fetches,
            sampling_paused_backpressure: self.sampling_paused_backpressure,
            hashes_sampled: self.hashes_sampled,
            torrents_indexed: self.torrents_indexed,
            torrents_blocked: self.torrents_blocked,
            metadata_timeouts: self.metadata_timeouts,
        }
    }

    fn prune_history(&mut self, now: i64) {
        let oldest = now.saturating_sub(HISTORY_WINDOW_SECS);
        while self.history.front().is_some_and(|s| s.sampled_at < oldest) {
            self.history.pop_front();
        }
        // A backwards wall-clock adjustment can leave samples in the future.
        while self.history.back().is_some_and(|s| s.sampled_at > now) {
            self.history.pop_back();
        }
    }

    fn record_history(&mut self, sample: DhtRateSample) {
        self.prune_history(sample.sampled_at);
        if let Some(last) = self.history.back_mut() {
            if last.sampled_at == sample.sampled_at {
                *last = sample;
                return;
            }
        }
        if self.history.len() == HISTORY_CAPACITY {
            self.history.pop_front();
        }
        self.history.push_back(sample);
    }
}

/// Shared metrics tracker and SSE broadcast hub for the DHT crawler.
pub struct DhtStats {
    inner: Mutex<StatsInner>,
    tx: broadcast::Sender<DhtEvent>,
}

impl Default for DhtStats {
    fn default() -> Self {
        Self::new()
    }
}

impl DhtStats {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            inner: Mutex::new(StatsInner::new()),
            tx,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DhtEvent> {
        self.tx.subscribe()
    }

    pub fn emit_discovered(&self, record: TorrentRecord) {
        let _ = self.tx.send(DhtEvent::Discovered(record));
    }

    pub fn emit_stats(&self) -> DhtStatsSnapshot {
        let snap = self.collect_snapshot(true);
        let _ = self.tx.send(DhtEvent::Stats(snap.clone()));
        snap
    }

    pub fn set_config(&self, running: bool, config: EffectiveDhtConfig) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.generation = guard.generation.wrapping_add(1);
            guard.running = running;
            guard.config = config;
            guard.active_fetches = 0;
            if !running {
                guard.fetch_queue_len = 0;
                guard.sampling_paused_backpressure = false;
            }
        }
    }

    pub fn current_generation(&self) -> u64 {
        self.inner.lock().map(|g| g.generation).unwrap_or(0)
    }

    pub fn inc_active_fetches_for_gen(&self, generation: u64) -> bool {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.generation == generation {
                guard.active_fetches = guard.active_fetches.saturating_add(1);
                return true;
            }
        }
        false
    }

    pub fn dec_active_fetches_for_gen(&self, generation: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.generation == generation {
                guard.active_fetches = guard.active_fetches.saturating_sub(1);
            }
        }
    }

    pub fn record_packet_out(&self, ip: IpAddr, bytes: usize) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.packets_sent_total = guard.packets_sent_total.saturating_add(1);
            guard.bytes_out_total = guard.bytes_out_total.saturating_add(bytes as u64);
            guard.recent_ips.insert(ip, Instant::now());
        }
    }

    pub fn record_packet_in(&self, bytes: usize) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.bytes_in_total = guard.bytes_in_total.saturating_add(bytes as u64);
        }
    }

    pub fn record_peer_contact(&self, ip: IpAddr) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.recent_ips.insert(ip, Instant::now());
        }
    }

    pub fn set_known_nodes(&self, n: usize) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.known_nodes = n;
        }
    }

    pub fn set_fetch_queue_len(&self, n: usize) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.fetch_queue_len = n;
        }
    }

    pub fn inc_active_fetches(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.active_fetches = guard.active_fetches.saturating_add(1);
        }
    }

    pub fn dec_active_fetches(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.active_fetches = guard.active_fetches.saturating_sub(1);
        }
    }

    pub fn set_sampling_paused(&self, paused: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.sampling_paused_backpressure = paused;
        }
    }

    pub fn add_hashes_sampled(&self, n: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.hashes_sampled = guard.hashes_sampled.saturating_add(n);
        }
    }

    pub fn add_torrents_indexed(&self, n: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.torrents_indexed = guard.torrents_indexed.saturating_add(n);
        }
    }

    pub fn add_torrents_blocked(&self, n: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.torrents_blocked = guard.torrents_blocked.saturating_add(n);
        }
    }

    pub fn inc_metadata_timeouts(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.metadata_timeouts = guard.metadata_timeouts.saturating_add(1);
        }
    }

    pub fn snapshot(&self) -> DhtStatsSnapshot {
        self.collect_snapshot(false)
    }

    pub fn history(&self) -> Vec<DhtRateSample> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        guard.prune_history(Utc::now().timestamp());
        guard.history.iter().copied().collect()
    }

    fn collect_snapshot(&self, record_history: bool) -> DhtStatsSnapshot {
        match self.inner.lock() {
            Ok(mut guard) => {
                let snap = guard.snapshot_at(Instant::now(), Utc::now().timestamp());
                if record_history {
                    guard.record_history(DhtRateSample {
                        sampled_at: snap.sampled_at,
                        bytes_in_per_sec: snap.bytes_in_per_sec,
                        bytes_out_per_sec: snap.bytes_out_per_sec,
                        packets_per_sec: snap.packets_per_sec,
                    });
                }
                snap
            }
            Err(_) => DhtStatsSnapshot {
                sampled_at: Utc::now().timestamp(),
                running: false,
                preset: "off".to_string(),
                max_pps: 0,
                max_fetches: 0,
                packets_sent_total: 0,
                packets_per_sec: 0.0,
                bytes_out_per_sec: 0.0,
                bytes_in_per_sec: 0.0,
                conntrack_estimate_2m: 0,
                known_nodes: 0,
                fetch_queue_len: 0,
                active_fetches: 0,
                sampling_paused_backpressure: false,
                hashes_sampled: 0,
                torrents_indexed: 0,
                torrents_blocked: 0,
                metadata_timeouts: 0,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn rolling_conntrack_tracks_unique_ips_and_prunes_expired() {
        let mut inner = StatsInner::new();
        let t0 = Instant::now();
        inner
            .recent_ips
            .insert(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), t0);
        inner
            .recent_ips
            .insert(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), t0);
        inner.recent_ips.insert(
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            t0 + Duration::from_secs(60),
        );

        assert_eq!(
            inner
                .snapshot_at(t0 + Duration::from_secs(90), 90)
                .conntrack_estimate_2m,
            2
        );
        assert_eq!(
            inner
                .snapshot_at(t0 + Duration::from_secs(121), 121)
                .conntrack_estimate_2m,
            1
        );
    }

    #[test]
    fn chart_history_keeps_latest_sample_per_second_and_expires_by_age() {
        let mut inner = StatsInner::new();
        let sample = |sampled_at, packets_per_sec| DhtRateSample {
            sampled_at,
            bytes_in_per_sec: 1.0,
            bytes_out_per_sec: 2.0,
            packets_per_sec,
        };

        for second in 1..=125 {
            inner.record_history(sample(second, 3.0));
        }
        inner.record_history(sample(125, 4.0));

        let seconds: Vec<_> = inner.history.iter().map(|s| s.sampled_at).collect();
        assert_eq!(seconds, (5..=125).collect::<Vec<_>>());
        assert_eq!(inner.history.back().unwrap().packets_per_sec, 4.0);

        inner.record_history(sample(245, 5.0));
        let seconds: Vec<_> = inner.history.iter().map(|s| s.sampled_at).collect();
        assert_eq!(seconds, vec![125, 245]);
        inner.prune_history(366);
        assert!(inner.history.is_empty());
    }
}
