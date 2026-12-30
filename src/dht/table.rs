use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

use crate::dht::krpc::{BEP51_MIN_INTERVAL_SECS, NODE_ID_LEN};
use crate::net_safety::is_globally_routable_ip;

/// Maximum number of candidate DHT nodes retained in memory.
pub const MAX_NODES: usize = 20_000;
/// Default BEP 51 sampling interval when a node omits `interval`.
pub const DEFAULT_SAMPLE_INTERVAL_SECS: u64 = 600;
const MAX_FAILURES_BEFORE_EVICT: u32 = 5;
const MAX_BACKOFF_SECS: u64 = 3600;

/// Metadata tracked for a single candidate Mainline DHT node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeEntry {
    pub addr: SocketAddr,
    pub id: Option<[u8; NODE_ID_LEN]>,
    pub last_seen: u64,
    pub next_sample_at: u64,
    pub failures: u32,
    pub sample_interval_secs: u64,
}

/// Bounded DHT node table enforcing BEP 51 per-node cooldowns (`>= 300s`).
#[derive(Debug, Default)]
pub struct NodeTable {
    nodes: HashMap<SocketAddr, NodeEntry>,
}

impl NodeTable {
    pub fn new() -> Self {
        Self {
            nodes: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Insert or refresh a globally routable node candidate.
    pub fn insert_discovered(
        &mut self,
        addr: SocketAddr,
        id: Option<[u8; NODE_ID_LEN]>,
        now_secs: u64,
    ) -> bool {
        if addr.port() == 0 || !is_globally_routable_ip(addr.ip()) {
            return false;
        }
        if let Some(existing) = self.nodes.get_mut(&addr) {
            existing.last_seen = existing.last_seen.max(now_secs);
            if id.is_some() {
                existing.id = id;
            }
            return false;
        }

        if self.nodes.len() >= MAX_NODES {
            self.evict_one();
        }
        self.nodes.insert(
            addr,
            NodeEntry {
                addr,
                id,
                last_seen: now_secs,
                next_sample_at: now_secs,
                failures: 0,
                sample_interval_secs: DEFAULT_SAMPLE_INTERVAL_SECS,
            },
        );
        true
    }

    /// Record a successful `sample_infohashes` roundtrip, honoring BEP 51 `interval` (`>= 300s`).
    pub fn mark_sampled(&mut self, addr: SocketAddr, interval_secs: Option<u64>, now_secs: u64) {
        let interval = interval_secs
            .unwrap_or(DEFAULT_SAMPLE_INTERVAL_SECS)
            .max(BEP51_MIN_INTERVAL_SECS);
        if let Some(entry) = self.nodes.get_mut(&addr) {
            entry.failures = 0;
            entry.last_seen = now_secs;
            entry.sample_interval_secs = interval;
            entry.next_sample_at = now_secs.saturating_add(interval);
        }
    }

    /// Record a failed query against `addr`, applying exponential backoff and eventual eviction.
    pub fn mark_failed(&mut self, addr: SocketAddr, now_secs: u64) {
        let mut should_remove = false;
        if let Some(entry) = self.nodes.get_mut(&addr) {
            entry.failures = entry.failures.saturating_add(1);
            if entry.failures >= MAX_FAILURES_BEFORE_EVICT {
                should_remove = true;
            } else {
                let shift = entry.failures.min(6);
                let backoff = BEP51_MIN_INTERVAL_SECS
                    .saturating_mul(1u64 << shift)
                    .min(MAX_BACKOFF_SECS);
                entry.next_sample_at = now_secs.saturating_add(backoff);
            }
        }
        if should_remove {
            self.nodes.remove(&addr);
        }
    }

    /// Return up to `limit` nodes whose cooldown elapsed and are not currently busy.
    pub fn pick_sample_candidates(
        &self,
        limit: usize,
        now_secs: u64,
        active_nodes: &HashSet<SocketAddr>,
    ) -> Vec<SocketAddr> {
        let empty = HashSet::new();
        self.pick_sample_candidates_excluding(limit, now_secs, active_nodes, &empty)
    }

    /// Return up to `limit` ready nodes, excluding busy nodes and bootstrap-only router IPs.
    pub fn pick_sample_candidates_excluding(
        &self,
        limit: usize,
        now_secs: u64,
        active_nodes: &HashSet<SocketAddr>,
        excluded_ips: &HashSet<std::net::IpAddr>,
    ) -> Vec<SocketAddr> {
        let mut ready: Vec<&NodeEntry> = self
            .nodes
            .values()
            .filter(|e| {
                e.next_sample_at <= now_secs
                    && !active_nodes.contains(&e.addr)
                    && !excluded_ips.contains(&e.addr.ip())
            })
            .collect();
        ready.sort_by(|a, b| {
            a.failures
                .cmp(&b.failures)
                .then_with(|| a.next_sample_at.cmp(&b.next_sample_at))
                .then_with(|| b.last_seen.cmp(&a.last_seen))
        });
        ready.into_iter().take(limit).map(|e| e.addr).collect()
    }

    /// Return up to `limit` healthy nodes for `find_node`, skipping busy or cooled-down entries.
    pub fn pick_find_node_candidates(
        &self,
        limit: usize,
        now_secs: u64,
        active_nodes: &HashSet<SocketAddr>,
        cooldowns: &HashMap<SocketAddr, u64>,
    ) -> Vec<SocketAddr> {
        let mut list: Vec<&NodeEntry> = self
            .nodes
            .values()
            .filter(|e| {
                !active_nodes.contains(&e.addr)
                    && cooldowns.get(&e.addr).copied().unwrap_or(0) <= now_secs
            })
            .collect();
        list.sort_by(|a, b| {
            a.failures
                .cmp(&b.failures)
                .then_with(|| {
                    cooldowns
                        .get(&a.addr)
                        .copied()
                        .unwrap_or(0)
                        .cmp(&cooldowns.get(&b.addr).copied().unwrap_or(0))
                })
                .then_with(|| b.last_seen.cmp(&a.last_seen))
        });
        list.into_iter().take(limit).map(|e| e.addr).collect()
    }

    /// Return up to `limit` healthy nodes for `find_node` bootstrapping or `get_peers` scraping.
    pub fn pick_bootstrap_candidates(&self, limit: usize) -> Vec<SocketAddr> {
        let mut list: Vec<&NodeEntry> = self.nodes.values().collect();
        list.sort_by(|a, b| {
            a.failures
                .cmp(&b.failures)
                .then_with(|| b.last_seen.cmp(&a.last_seen))
        });
        list.into_iter().take(limit).map(|e| e.addr).collect()
    }

    /// Export up to `limit` best nodes as `(addr, last_seen)` pairs for `dht_nodes`.
    pub fn snapshot_for_db(&self, limit: usize) -> Vec<(String, u64)> {
        let mut list: Vec<&NodeEntry> = self.nodes.values().collect();
        list.sort_by(|a, b| {
            a.failures
                .cmp(&b.failures)
                .then_with(|| b.last_seen.cmp(&a.last_seen))
        });
        list.into_iter()
            .take(limit)
            .map(|e| (e.addr.to_string(), e.last_seen))
            .collect()
    }

    /// Populate table from persisted `dht_nodes` address strings.
    pub fn load_from_db(&mut self, addrs: &[String], now_secs: u64) {
        for raw in addrs {
            if let Ok(addr) = raw.parse::<SocketAddr>() {
                self.insert_discovered(addr, None, now_secs);
            }
        }
    }

    fn evict_one(&mut self) {
        let victim = self
            .nodes
            .values()
            .max_by(|a, b| {
                a.failures
                    .cmp(&b.failures)
                    .then_with(|| b.last_seen.cmp(&a.last_seen))
            })
            .map(|e| e.addr);
        if let Some(addr) = victim {
            self.nodes.remove(&addr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_bep51_min_cooldown_and_bogon_filtering() {
        let mut table = NodeTable::new();
        let bogon: SocketAddr = "192.168.1.5:6881".parse().unwrap();
        let pub_addr: SocketAddr = "1.1.1.1:6881".parse().unwrap();
        assert!(!table.insert_discovered(bogon, None, 100));
        assert!(table.insert_discovered(pub_addr, Some([7u8; 20]), 100));

        let active = HashSet::new();
        assert_eq!(
            table.pick_sample_candidates(4, 100, &active),
            vec![pub_addr]
        );

        // Server asks for 10s interval -> clamped to >= 300s!
        table.mark_sampled(pub_addr, Some(10), 100);
        assert!(table.pick_sample_candidates(4, 399, &active).is_empty());
        assert_eq!(
            table.pick_sample_candidates(4, 400, &active),
            vec![pub_addr]
        );

        let snap = table.snapshot_for_db(10);
        assert_eq!(snap, vec![("1.1.1.1:6881".to_string(), 100)]);
    }

    #[test]
    fn evicts_after_repeated_failures() {
        let mut table = NodeTable::new();
        let addr: SocketAddr = "8.8.8.8:6881".parse().unwrap();
        table.insert_discovered(addr, None, 10);
        for _ in 0..MAX_FAILURES_BEFORE_EVICT {
            table.mark_failed(addr, 10);
        }
        assert!(table.is_empty());
    }
}
