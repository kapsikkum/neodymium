use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WINDOW_SECS: u64 = 15 * 60;
const MAX_ENTRIES: usize = 10_000;

#[derive(Debug, Clone)]
struct Entry {
    failures: u32,
    window_started: Instant,
    locked_until: Option<Instant>,
    last_seen: Instant,
}

/// Bounded in-memory per-IP login rate limiter with exponential lockout backoff.
#[derive(Debug, Clone, Default)]
pub struct LoginRateLimiter {
    inner: Arc<Mutex<HashMap<IpAddr, Entry>>>,
}

impl LoginRateLimiter {
    /// Construct an empty login rate limiter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Check whether `ip` is currently allowed to attempt login.
    ///
    /// Returns `Err(retry_after_secs)` while locked out.
    pub fn check(&self, ip: IpAddr) -> Result<(), u64> {
        self.check_at(ip, Instant::now())
    }

    /// Record a failed login attempt for `ip`, updating its lockout tier if thresholds are hit.
    pub fn record_failure(&self, ip: IpAddr) {
        self.record_failure_at(ip, Instant::now());
    }

    /// Clear failure history and lockout state for `ip` after a successful login.
    pub fn record_success(&self, ip: IpAddr) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&ip);
    }

    fn check_at(&self, ip: IpAddr, now: Instant) -> Result<(), u64> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get(&ip) else {
            return Ok(());
        };
        if let Some(until) = entry.locked_until {
            if until > now {
                let remaining = until.duration_since(now);
                let retry_after = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
                return Err(retry_after.max(1));
            }
        }
        Ok(())
    }

    fn record_failure_at(&self, ip: IpAddr, now: Instant) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(&ip) && map.len() >= MAX_ENTRIES {
            evict_entries(&mut map, now);
        }

        let entry = map.entry(ip).or_insert_with(|| Entry {
            failures: 0,
            window_started: now,
            locked_until: None,
            last_seen: now,
        });

        let window_expired =
            now.duration_since(entry.window_started) >= Duration::from_secs(WINDOW_SECS);
        let lock_expired = entry.locked_until.is_none_or(|until| until <= now);
        if window_expired && lock_expired {
            entry.failures = 0;
            entry.window_started = now;
            entry.locked_until = None;
        }

        entry.failures = entry.failures.saturating_add(1);
        entry.last_seen = now;
        if let Some(backoff_secs) = lockout_duration_secs(entry.failures) {
            entry.locked_until = Some(now + Duration::from_secs(backoff_secs));
        }
    }
}

fn lockout_duration_secs(failures: u32) -> Option<u64> {
    if failures >= 10 {
        Some(600)
    } else if failures >= 8 {
        Some(120)
    } else if failures >= 5 {
        Some(30)
    } else {
        None
    }
}

fn evict_entries(map: &mut HashMap<IpAddr, Entry>, now: Instant) {
    let window = Duration::from_secs(WINDOW_SECS);
    map.retain(|_, entry| {
        let lock_active = entry.locked_until.is_some_and(|until| until > now);
        let window_active = now.duration_since(entry.window_started) < window;
        lock_active || window_active
    });

    if map.len() >= MAX_ENTRIES {
        if let Some(oldest_ip) = map
            .iter()
            .min_by_key(|(_, entry)| entry.last_seen)
            .map(|(ip, _)| *ip)
        {
            map.remove(&oldest_ip);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn locks_out_with_exponential_backoff_and_resets_on_success() {
        let limiter = LoginRateLimiter::new();
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));
        let t0 = Instant::now();

        for _ in 0..4 {
            assert!(limiter.check_at(ip, t0).is_ok());
            limiter.record_failure_at(ip, t0);
        }
        assert!(limiter.check_at(ip, t0).is_ok());

        // 5th failure triggers 30s lockout.
        limiter.record_failure_at(ip, t0);
        assert_eq!(limiter.check_at(ip, t0), Err(30));
        assert_eq!(limiter.check_at(ip, t0 + Duration::from_secs(29)), Err(1));
        assert!(limiter.check_at(ip, t0 + Duration::from_secs(30)).is_ok());

        // Failures 6..=8 escalate to 120s.
        let t1 = t0 + Duration::from_secs(31);
        for _ in 0..3 {
            limiter.record_failure_at(ip, t1);
        }
        assert_eq!(limiter.check_at(ip, t1), Err(120));

        // Failures 9..=10 escalate to 600s.
        let t2 = t1 + Duration::from_secs(121);
        limiter.record_failure_at(ip, t2);
        limiter.record_failure_at(ip, t2);
        assert_eq!(limiter.check_at(ip, t2), Err(600));

        // Successful login clears state completely.
        limiter.record_success(ip);
        assert!(limiter.check_at(ip, t2).is_ok());
    }

    #[test]
    fn bounds_map_size_and_isolates_ips() {
        let limiter = LoginRateLimiter::new();
        let now = Instant::now();
        for i in 0..(MAX_ENTRIES + 25) {
            let b = ((i >> 16) & 0xff) as u8;
            let c = ((i >> 8) & 0xff) as u8;
            let d = (i & 0xff) as u8;
            let ip = IpAddr::V4(Ipv4Addr::new(10, b, c, d));
            limiter.record_failure_at(ip, now + Duration::from_millis(i as u64));
        }
        let len = limiter.inner.lock().unwrap().len();
        assert!(len <= MAX_ENTRIES, "map len {len} exceeded {MAX_ENTRIES}");

        let clean_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 99));
        assert!(limiter.check_at(clean_ip, now).is_ok());
    }
}
