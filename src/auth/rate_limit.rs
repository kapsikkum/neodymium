use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WINDOW_SECS: u64 = 15 * 60;
const MAX_ENTRIES: usize = 10_000;

#[derive(Debug, Clone)]
struct Entry {
    failures: u32,
    in_flight: u32,
    window_started: Instant,
    locked_until: Option<Instant>,
    last_seen: Instant,
}

/// RAII guard tracking an in-flight login attempt for an IP address.
///
/// Decrements `in_flight` on drop if neither [`Self::record_failure`] nor
/// [`Self::record_success`] was called.
#[derive(Debug)]
pub struct LoginAttemptGuard {
    limiter: LoginRateLimiter,
    ip: IpAddr,
    finished: bool,
}

impl LoginAttemptGuard {
    /// Complete this attempt as a failure and apply lockout backoff if a threshold is hit.
    pub fn record_failure(mut self) {
        self.finished = true;
        self.limiter
            .finish_failure_at(self.ip, Instant::now(), true);
    }

    /// Complete this attempt as a success, clearing failure history and lockout state.
    pub fn record_success(mut self) {
        self.finished = true;
        self.limiter.finish_success(self.ip, true);
    }
}

impl Drop for LoginAttemptGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.limiter.release_in_flight(self.ip);
        }
    }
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

    /// Atomically reserve an in-flight login slot for `ip`.
    ///
    /// Prevents concurrent password verification bursts from bypassing lockout thresholds.
    /// Returns `Err(retry_after_secs)` while locked out or when pending attempts reach the
    /// next lockout threshold.
    pub fn try_begin(&self, ip: IpAddr) -> Result<LoginAttemptGuard, u64> {
        self.try_begin_at(ip, Instant::now())
    }

    /// Record a failed login attempt for `ip`, updating its lockout tier if thresholds are hit.
    pub fn record_failure(&self, ip: IpAddr) {
        self.finish_failure_at(ip, Instant::now(), false);
    }

    /// Clear failure history and lockout state for `ip` after a successful login.
    pub fn record_success(&self, ip: IpAddr) {
        self.finish_success(ip, false);
    }

    fn check_at(&self, ip: IpAddr, now: Instant) -> Result<(), u64> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get(&ip) else {
            return Ok(());
        };
        if let Some(secs) = active_lockout_secs(entry, now) {
            return Err(secs);
        }
        Ok(())
    }

    fn try_begin_at(&self, ip: IpAddr, now: Instant) -> Result<LoginAttemptGuard, u64> {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(&ip) && map.len() >= MAX_ENTRIES {
            evict_entries(&mut map, now);
        }

        let entry = map.entry(ip).or_insert_with(|| Entry {
            failures: 0,
            in_flight: 0,
            window_started: now,
            locked_until: None,
            last_seen: now,
        });

        if let Some(secs) = active_lockout_secs(entry, now) {
            return Err(secs);
        }

        if now.duration_since(entry.window_started) >= Duration::from_secs(WINDOW_SECS) {
            entry.failures = 0;
            entry.window_started = now;
            entry.locked_until = None;
        }

        let next_threshold = next_lockout_threshold(entry.failures);
        if entry.failures.saturating_add(entry.in_flight) >= next_threshold {
            return Err(1);
        }

        entry.in_flight = entry.in_flight.saturating_add(1);
        entry.last_seen = now;
        Ok(LoginAttemptGuard {
            limiter: self.clone(),
            ip,
            finished: false,
        })
    }

    #[cfg(test)]
    fn record_failure_at(&self, ip: IpAddr, now: Instant) {
        self.finish_failure_at(ip, now, false);
    }

    fn finish_failure_at(&self, ip: IpAddr, now: Instant, decrement_in_flight: bool) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(&ip) && map.len() >= MAX_ENTRIES {
            evict_entries(&mut map, now);
        }

        let entry = map.entry(ip).or_insert_with(|| Entry {
            failures: 0,
            in_flight: 0,
            window_started: now,
            locked_until: None,
            last_seen: now,
        });

        if decrement_in_flight {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }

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

    fn finish_success(&self, ip: IpAddr, decrement_in_flight: bool) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(&ip) else {
            return;
        };
        if decrement_in_flight {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }
        if entry.in_flight == 0 {
            map.remove(&ip);
        } else {
            entry.failures = 0;
            entry.locked_until = None;
            entry.window_started = Instant::now();
        }
    }

    fn release_in_flight(&self, ip: IpAddr) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(&ip) else {
            return;
        };
        entry.in_flight = entry.in_flight.saturating_sub(1);
        if entry.in_flight == 0 && entry.failures == 0 && entry.locked_until.is_none() {
            map.remove(&ip);
        }
    }
}

fn active_lockout_secs(entry: &Entry, now: Instant) -> Option<u64> {
    let until = entry.locked_until?;
    if until > now {
        let remaining = until.duration_since(now);
        let retry_after = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
        Some(retry_after.max(1))
    } else {
        None
    }
}

fn next_lockout_threshold(failures: u32) -> u32 {
    if failures < 5 {
        5
    } else if failures < 8 {
        8
    } else if failures < 10 {
        10
    } else {
        failures.saturating_add(1)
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
        lock_active || window_active || entry.in_flight > 0
    });

    if map.len() >= MAX_ENTRIES {
        let candidate = map
            .iter()
            .filter(|(_, entry)| {
                entry.locked_until.is_none_or(|until| until <= now) && entry.in_flight == 0
            })
            .min_by_key(|(_, entry)| entry.last_seen)
            .or_else(|| {
                map.iter()
                    .filter(|(_, entry)| entry.locked_until.is_none_or(|until| until <= now))
                    .min_by_key(|(_, entry)| entry.last_seen)
            })
            .or_else(|| map.iter().min_by_key(|(_, entry)| entry.locked_until))
            .map(|(ip, _)| *ip);
        if let Some(ip) = candidate {
            map.remove(&ip);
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

    #[test]
    fn blocks_concurrent_burst_and_releases_on_drop_and_success() {
        let limiter = LoginRateLimiter::new();
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42));
        let t0 = Instant::now();

        let mut guards: Vec<LoginAttemptGuard> = (0..5)
            .map(|_| limiter.try_begin_at(ip, t0).expect("within burst budget"))
            .collect();
        assert_eq!(limiter.try_begin_at(ip, t0).unwrap_err(), 1);

        // Dropping an unfinished guard frees its slot.
        drop(guards.pop());
        let extra = limiter.try_begin_at(ip, t0).expect("slot freed on drop");
        guards.push(extra);
        assert!(limiter.try_begin_at(ip, t0).is_err());

        // Completing one as success while others remain keeps in_flight accurate.
        guards.pop().unwrap().record_success();
        let map_after_success = limiter.inner.lock().unwrap();
        let entry = map_after_success.get(&ip).expect("still tracked");
        assert_eq!(entry.failures, 0);
        assert_eq!(entry.in_flight, 4);
        drop(map_after_success);

        // Trigger 5 failures -> 30s lockout, then verify next tier allows 3 concurrent attempts.
        for mut g in guards {
            g.finished = true;
            drop(g);
            limiter.finish_failure_at(ip, t0, true);
        }
        limiter.record_failure_at(ip, t0);
        assert_eq!(limiter.try_begin_at(ip, t0).unwrap_err(), 30);

        let t1 = t0 + Duration::from_secs(30);
        let tier2: Vec<LoginAttemptGuard> = (0..3)
            .map(|_| limiter.try_begin_at(ip, t1).expect("tier2 slot"))
            .collect();
        assert!(limiter.try_begin_at(ip, t1).is_err());
        for mut g in tier2 {
            g.finished = true;
            drop(g);
            limiter.finish_failure_at(ip, t1, true);
        }
        assert_eq!(limiter.try_begin_at(ip, t1).unwrap_err(), 120);

        // After 10 failures and lockout expiry, only 1 concurrent attempt is permitted.
        let t2 = t1 + Duration::from_secs(120);
        limiter.record_failure_at(ip, t2);
        limiter.record_failure_at(ip, t2);
        let t3 = t2 + Duration::from_secs(600);
        let single = limiter.try_begin_at(ip, t3).expect("single slot");
        assert!(limiter.try_begin_at(ip, t3).is_err());
        single.record_success();
        assert!(limiter.inner.lock().unwrap().get(&ip).is_none());
    }

    #[test]
    fn eviction_prefers_unlocked_entries_over_active_lockouts() {
        let limiter = LoginRateLimiter::new();
        let now = Instant::now();
        let locked_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1));
        for _ in 0..5 {
            limiter.record_failure_at(locked_ip, now);
        }
        assert!(limiter.check_at(locked_ip, now).is_err());

        for i in 0..(MAX_ENTRIES + 50) {
            let b = ((i >> 16) & 0xff) as u8;
            let c = ((i >> 8) & 0xff) as u8;
            let d = (i & 0xff) as u8;
            let ip = IpAddr::V4(Ipv4Addr::new(10, b, c, d));
            limiter.record_failure_at(ip, now + Duration::from_millis((i + 1) as u64));
        }

        let len = limiter.inner.lock().unwrap().len();
        assert!(len <= MAX_ENTRIES, "map len {len} exceeded {MAX_ENTRIES}");
        assert!(
            limiter
                .check_at(locked_ip, now + Duration::from_secs(1))
                .is_err(),
            "active lockout must not be evicted by unlocked flood"
        );
    }
}
