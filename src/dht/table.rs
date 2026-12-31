use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

use crate::dht::krpc::{BEP51_MIN_INTERVAL_SECS, NODE_ID_LEN};
use crate::net_safety::is_globally_routable_ip;

/// Maximum number of candidate DHT nodes retained in memory.
pub const MAX_NODES: usize = 20_000;
/// Maximum number of unverified discovered nodes retained (50% of `MAX_NODES`).
pub const MAX_UNVERIFIED_NODES: usize = MAX_NODES / 2;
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
    pub verified: bool,
}

/// Bounded DHT node table enforcing BEP 51 per-node cooldowns (`>= 300s`).
#[derive(Debug, Default)]
pub struct NodeTable {
    nodes: HashMap<SocketAddr, NodeEntry>,
    unverified_count: usize,
}

impl NodeTable {
    pub fn new() -> Self {
        Self {
            nodes: HashMap::new(),
            unverified_count: 0,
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

        if self.nodes.len() >= MAX_NODES || self.unverified_count >= MAX_UNVERIFIED_NODES {
            // Never evict a verified node in favor of an unverified discovered node.
            if self.unverified_count == 0 || !self.evict_one_unverified() {
                return false;
            }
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
                verified: false,
            },
        );
        self.unverified_count += 1;
        true
    }

    /// Mark an existing node entry as verified after receiving a valid KRPC response.
    pub fn mark_verified(&mut self, addr: SocketAddr, now_secs: u64) {
        if let Some(entry) = self.nodes.get_mut(&addr) {
            if !entry.verified {
                entry.verified = true;
                self.unverified_count = self.unverified_count.saturating_sub(1);
            }
            entry.failures = 0;
            entry.last_seen = entry.last_seen.max(now_secs);
        }
    }

    /// Record a successful `sample_infohashes` roundtrip, honoring BEP 51 `interval` (`>= 300s`).
    pub fn mark_sampled(&mut self, addr: SocketAddr, interval_secs: Option<u64>, now_secs: u64) {
        let interval = interval_secs
            .unwrap_or(DEFAULT_SAMPLE_INTERVAL_SECS)
            .max(BEP51_MIN_INTERVAL_SECS);
        if let Some(entry) = self.nodes.get_mut(&addr) {
            if !entry.verified {
                entry.verified = true;
                self.unverified_count = self.unverified_count.saturating_sub(1);
            }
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
            if let Some(removed) = self.nodes.remove(&addr) {
                if !removed.verified {
                    self.unverified_count = self.unverified_count.saturating_sub(1);
                }
            }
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
        let ready = self.nodes.values().filter(|e| {
            e.next_sample_at <= now_secs
                && !active_nodes.contains(&e.addr)
                && !excluded_ips.contains(&e.addr.ip())
        });
        select_top_k(ready, limit, |a, b| {
            a.failures
                .cmp(&b.failures)
                .then_with(|| a.next_sample_at.cmp(&b.next_sample_at))
                .then_with(|| b.last_seen.cmp(&a.last_seen))
        })
        .into_iter()
        .map(|e| e.addr)
        .collect()
    }

    /// Return up to `limit` healthy nodes for `find_node`, skipping busy or cooled-down entries.
    pub fn pick_find_node_candidates(
        &self,
        limit: usize,
        now_secs: u64,
        active_nodes: &HashSet<SocketAddr>,
        cooldowns: &HashMap<SocketAddr, u64>,
    ) -> Vec<SocketAddr> {
        let items = self.nodes.values().filter_map(|e| {
            if active_nodes.contains(&e.addr) {
                return None;
            }
            let cd = cooldowns.get(&e.addr).copied().unwrap_or(0);
            if cd <= now_secs {
                Some((e, cd))
            } else {
                None
            }
        });
        select_top_k(items, limit, |a, b| {
            a.0.failures
                .cmp(&b.0.failures)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| b.0.last_seen.cmp(&a.0.last_seen))
        })
        .into_iter()
        .map(|(e, _)| e.addr)
        .collect()
    }

    /// Return up to `limit` healthy nodes for `find_node` bootstrapping or `get_peers` scraping.
    pub fn pick_bootstrap_candidates(&self, limit: usize) -> Vec<SocketAddr> {
        select_top_k(self.nodes.values(), limit, |a, b| {
            a.failures
                .cmp(&b.failures)
                .then_with(|| b.last_seen.cmp(&a.last_seen))
        })
        .into_iter()
        .map(|e| e.addr)
        .collect()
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

    fn evict_one_unverified(&mut self) -> bool {
        let victim = self
            .nodes
            .values()
            .filter(|e| !e.verified)
            .max_by(|a, b| {
                a.failures
                    .cmp(&b.failures)
                    .then_with(|| b.last_seen.cmp(&a.last_seen))
            })
            .map(|e| e.addr);
        if let Some(addr) = victim {
            self.nodes.remove(&addr);
            self.unverified_count = self.unverified_count.saturating_sub(1);
            true
        } else {
            false
        }
    }
}

fn select_top_k<T, F>(items: impl Iterator<Item = T>, limit: usize, mut cmp: F) -> Vec<T>
where
    F: FnMut(&T, &T) -> Ordering,
{
    if limit == 0 {
        return Vec::new();
    }
    let mut top: Vec<T> = Vec::with_capacity(limit.saturating_add(1));
    for item in items {
        if top.len() == limit && cmp(&item, &top[limit - 1]) != Ordering::Less {
            continue;
        }
        let pos = top.partition_point(|existing| cmp(existing, &item) != Ordering::Greater);
        top.insert(pos, item);
        if top.len() > limit {
            top.pop();
        }
    }
    top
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

    #[test]
    fn protects_verified_nodes_and_caps_unverified_entries() {
        let mut table = NodeTable::new();
        for i in 0..MAX_NODES {
            let b1 = 1u8 + ((i / 65_025) as u8);
            let b2 = ((i / 255) % 255) as u8;
            let b3 = (i % 255) as u8;
            // Use 1.x.x.x (skipping reserved ranges)
            let addr = SocketAddr::new(
                std::net::IpAddr::V4(std::net::Ipv4Addr::new(b1, b2, b3, 1)),
                6881,
            );
            table.nodes.insert(
                addr,
                NodeEntry {
                    addr,
                    id: None,
                    last_seen: 100,
                    next_sample_at: 100,
                    failures: 0,
                    sample_interval_secs: DEFAULT_SAMPLE_INTERVAL_SECS,
                    verified: true,
                },
            );
        }
        table.unverified_count = 0;

        let newcomer: SocketAddr = "8.8.8.8:6881".parse().unwrap();
        assert!(!table.insert_discovered(newcomer, None, 200));
        assert_eq!(table.len(), MAX_NODES);
        assert!(!table.nodes.contains_key(&newcomer));

        // Verify unverified cap evicts worst unverified entry instead of growing past cap.
        let mut unv = NodeTable::new();
        for i in 0..(MAX_UNVERIFIED_NODES + 5) {
            let b1 = 11u8 + ((i / 65_025) as u8);
            let b2 = ((i / 255) % 255) as u8;
            let b3 = (i % 255) as u8;
            let addr = SocketAddr::new(
                std::net::IpAddr::V4(std::net::Ipv4Addr::new(b1, b2, b3, 1)),
                6881,
            );
            assert!(unv.insert_discovered(addr, None, 100 + i as u64));
        }
        assert_eq!(unv.len(), MAX_UNVERIFIED_NODES);
        assert_eq!(unv.unverified_count, MAX_UNVERIFIED_NODES);
        let first_addr: SocketAddr = "11.0.0.1:6881".parse().unwrap();
        assert!(!unv.nodes.contains_key(&first_addr));

        // mark_verified decrements unverified_count cleanly.
        let sample_addr: SocketAddr = "11.0.10.1:6881".parse().unwrap();
        unv.mark_verified(sample_addr, 999);
        assert!(unv.nodes.get(&sample_addr).unwrap().verified);
        assert_eq!(unv.unverified_count, MAX_UNVERIFIED_NODES - 1);
    }
}
