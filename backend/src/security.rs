use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_ATTEMPT_ENTRIES: usize = 16_384;
const MAX_RATE_ENTRIES: usize = 32_768;
const PRUNE_INTERVAL: Duration = Duration::from_secs(30);

/// Normalizes client IP addresses for rate limiting so IPv6 hosts in the same
/// `/64` allocation share a bucket and IPv4-mapped IPv6 addresses match IPv4.
pub fn rate_limit_ip_key(ip: &str) -> String {
    let Ok(address) = ip.trim().parse::<IpAddr>() else {
        return ip.trim().to_string();
    };
    match address.to_canonical() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let masked = Ipv6Addr::from(u128::from(v6) & (u128::MAX << 64));
            format!("{masked}/64")
        }
    }
}

#[derive(Clone, Copy)]
struct AttemptState {
    failures: u32,
    in_flight: u32,
    window_started: Instant,
    blocked_until: Option<Instant>,
    last_seen: Instant,
}

struct AttemptTable {
    entries: HashMap<String, AttemptState>,
    last_prune: Instant,
}

pub struct AttemptLimiter {
    table: Mutex<AttemptTable>,
    maximum_failures: u32,
    window: Duration,
    block_for: Duration,
    retention: Duration,
    max_entries: usize,
}

pub struct AttemptGuard<'a> {
    limiter: &'a AttemptLimiter,
    key: String,
    finished: bool,
}

impl AttemptGuard<'_> {
    pub fn record_failure(mut self) {
        self.finished = true;
        self.limiter.finish_attempt(&self.key, true, false);
    }

    pub fn clear(mut self) {
        self.finished = true;
        self.limiter.finish_attempt(&self.key, false, true);
    }
}

impl Drop for AttemptGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.limiter.finish_attempt(&self.key, false, false);
        }
    }
}

impl AttemptLimiter {
    pub fn new(maximum_failures: u32, window: Duration, block_for: Duration) -> Self {
        Self::with_max_entries(maximum_failures, window, block_for, MAX_ATTEMPT_ENTRIES)
    }

    fn with_max_entries(
        maximum_failures: u32,
        window: Duration,
        block_for: Duration,
        max_entries: usize,
    ) -> Self {
        Self {
            table: Mutex::new(AttemptTable {
                entries: HashMap::new(),
                last_prune: Instant::now(),
            }),
            maximum_failures: maximum_failures.max(1),
            window,
            block_for,
            retention: window.max(block_for).saturating_mul(4),
            max_entries: max_entries.max(1),
        }
    }

    fn prune_if_needed(&self, table: &mut AttemptTable, now: Instant, force: bool) {
        if force
            || table.entries.len() >= self.max_entries
            || now.duration_since(table.last_prune) >= PRUNE_INTERVAL
        {
            table.entries.retain(|_, state| {
                state.in_flight > 0 || now.duration_since(state.last_seen) <= self.retention
            });
            table.last_prune = now;
        }
        if table.entries.len() >= self.max_entries {
            // Prefer evicting idle unblocked entries so flooding new keys cannot
            // flush an attacker's active lockout.
            let candidate = table
                .entries
                .iter()
                .filter(|(_, state)| {
                    state.in_flight == 0 && state.blocked_until.is_none_or(|until| until <= now)
                })
                .min_by_key(|(_, state)| state.last_seen)
                .or_else(|| {
                    table
                        .entries
                        .iter()
                        .filter(|(_, state)| state.in_flight == 0)
                        .min_by_key(|(_, state)| state.last_seen)
                })
                .map(|(key, _)| key.clone());
            if let Some(key) = candidate {
                table.entries.remove(&key);
            }
        }
    }

    /// Reserves an attempt slot before expensive async work (DB, Turnstile,
    /// Argon2) so concurrent bursts cannot bypass `maximum_failures`.
    pub fn begin(&self, key: &str) -> Result<AttemptGuard<'_>, u64> {
        let now = Instant::now();
        let Ok(mut table) = self.table.lock() else {
            return Err(1);
        };
        let force_prune =
            !table.entries.contains_key(key) && table.entries.len() >= self.max_entries;
        self.prune_if_needed(&mut table, now, force_prune);
        if let Some(state) = table.entries.get_mut(key) {
            if let Some(until) = state.blocked_until {
                if until > now {
                    state.last_seen = now;
                    return Err(until.duration_since(now).as_secs().max(1));
                }
                state.blocked_until = None;
                state.failures = 0;
                state.window_started = now;
            } else if now.duration_since(state.window_started) > self.window {
                state.failures = 0;
                state.window_started = now;
            }
            if state.failures.saturating_add(state.in_flight) >= self.maximum_failures {
                state.last_seen = now;
                return Err(1);
            }
            state.in_flight = state.in_flight.saturating_add(1);
            state.last_seen = now;
        } else {
            table.entries.insert(
                key.to_string(),
                AttemptState {
                    failures: 0,
                    in_flight: 1,
                    window_started: now,
                    blocked_until: None,
                    last_seen: now,
                },
            );
        }
        Ok(AttemptGuard {
            limiter: self,
            key: key.to_string(),
            finished: false,
        })
    }

    fn finish_attempt(&self, key: &str, failed: bool, clear: bool) {
        let now = Instant::now();
        let Ok(mut table) = self.table.lock() else {
            return;
        };
        let remove = if let Some(state) = table.entries.get_mut(key) {
            state.in_flight = state.in_flight.saturating_sub(1);
            state.last_seen = now;
            if clear {
                state.failures = 0;
                state.blocked_until = None;
                state.in_flight == 0
            } else if failed {
                if now.duration_since(state.window_started) > self.window {
                    state.failures = 0;
                    state.window_started = now;
                    state.blocked_until = None;
                }
                state.failures = state.failures.saturating_add(1);
                if state.failures >= self.maximum_failures {
                    state.blocked_until = Some(now + self.block_for);
                }
                false
            } else {
                state.in_flight == 0 && state.failures == 0 && state.blocked_until.is_none()
            }
        } else {
            false
        };
        if remove {
            table.entries.remove(key);
        }
    }

    #[cfg(test)]
    pub fn retry_after(&self, key: &str) -> Option<u64> {
        let now = Instant::now();
        let mut table = self.table.lock().ok()?;
        self.prune_if_needed(&mut table, now, false);
        let state = table.entries.get_mut(key)?;
        state.last_seen = now;
        match state.blocked_until {
            Some(until) if until > now => Some(until.duration_since(now).as_secs().max(1)),
            Some(_) => {
                if state.in_flight == 0 {
                    table.entries.remove(key);
                }
                None
            }
            None => None,
        }
    }

    #[cfg(test)]
    pub fn record_failure(&self, key: &str) {
        let now = Instant::now();
        let Ok(mut table) = self.table.lock() else {
            return;
        };
        let force_prune =
            !table.entries.contains_key(key) && table.entries.len() >= self.max_entries;
        self.prune_if_needed(&mut table, now, force_prune);
        let state = table
            .entries
            .entry(key.to_string())
            .or_insert(AttemptState {
                failures: 0,
                in_flight: 0,
                window_started: now,
                blocked_until: None,
                last_seen: now,
            });
        if now.duration_since(state.window_started) > self.window {
            state.failures = 0;
            state.window_started = now;
            state.blocked_until = None;
        }
        state.failures = state.failures.saturating_add(1);
        state.last_seen = now;
        if state.failures >= self.maximum_failures {
            state.blocked_until = Some(now + self.block_for);
        }
    }

    #[cfg(test)]
    pub fn clear(&self, key: &str) {
        if let Ok(mut table) = self.table.lock() {
            table.entries.remove(key);
        }
    }
}

#[derive(Clone, Copy)]
struct BucketState {
    tokens: f64,
    last_refill: Instant,
    last_seen: Instant,
}

struct RateTable {
    entries: HashMap<(String, String), BucketState>,
    last_prune: Instant,
}

/// Token bucket per caller and resource for expensive public endpoints.
///
/// Unlike [`AttemptLimiter`], which only reacts to failures, this counts every
/// request, so it bounds how much work a single caller can demand. Tokens refill
/// continuously rather than resetting on a window boundary, so a burst that
/// exhausts the bucket recovers gradually instead of all at once.
pub struct RateLimiter {
    table: Mutex<RateTable>,
    capacity: f64,
    tokens_per_second: f64,
    retention: Duration,
    max_entries: usize,
}

impl RateLimiter {
    /// Allows `capacity` requests per `window`, refilling that quota evenly
    /// across the window.
    pub fn new(capacity: u32, window: Duration) -> Self {
        Self::with_max_entries(capacity, window, MAX_RATE_ENTRIES)
    }

    fn with_max_entries(capacity: u32, window: Duration, max_entries: usize) -> Self {
        let capacity = f64::from(capacity.max(1));
        let window_seconds = window.as_secs_f64();
        // A zero or degenerate window would divide by zero; falling back to
        // `capacity` per second keeps the limiter usable rather than unbounded.
        let tokens_per_second = if window_seconds.is_finite() && window_seconds > 0.0 {
            capacity / window_seconds
        } else {
            capacity
        };
        Self {
            table: Mutex::new(RateTable {
                entries: HashMap::new(),
                last_prune: Instant::now(),
            }),
            capacity,
            tokens_per_second,
            retention: window.saturating_mul(4),
            max_entries: max_entries.max(1),
        }
    }

    /// Consumes one token, returning how long to wait when none are left.
    ///
    /// A poisoned lock denies the request rather than allowing it: this guards
    /// public endpoints, so failing closed is the safer default.
    pub fn check(&self, caller: &str, resource: &str) -> Result<(), u64> {
        self.check_at(caller, resource, Instant::now())
    }

    fn check_at(&self, caller: &str, resource: &str, now: Instant) -> Result<(), u64> {
        let Ok(mut table) = self.table.lock() else {
            return Err(1);
        };
        let key = (caller.to_string(), resource.to_string());
        let need_evict =
            !table.entries.contains_key(&key) && table.entries.len() >= self.max_entries;
        if need_evict || now.duration_since(table.last_prune) >= PRUNE_INTERVAL {
            table
                .entries
                .retain(|_, state| now.duration_since(state.last_seen) <= self.retention);
            table.last_prune = now;
        }
        if !table.entries.contains_key(&key)
            && table.entries.len() >= self.max_entries
            && let Some(oldest) = table
                .entries
                .iter()
                .min_by_key(|(_, state)| state.last_seen)
                .map(|(entry_key, _)| entry_key.clone())
        {
            table.entries.remove(&oldest);
        }
        let state = table.entries.entry(key).or_insert(BucketState {
            tokens: self.capacity,
            last_refill: now,
            last_seen: now,
        });
        let elapsed = now.duration_since(state.last_refill).as_secs_f64();
        state.tokens = (state.tokens + elapsed * self.tokens_per_second).min(self.capacity);
        state.last_refill = now;
        state.last_seen = now;
        if state.tokens < 1.0 {
            let missing = 1.0 - state.tokens;
            return Err((missing / self.tokens_per_second).ceil().max(1.0) as u64);
        }
        state.tokens -= 1.0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_the_configured_number_of_failures() {
        let limiter = AttemptLimiter::new(3, Duration::from_secs(60), Duration::from_secs(60));
        assert_eq!(limiter.retry_after("client"), None);
        limiter.record_failure("client");
        limiter.record_failure("client");
        assert_eq!(limiter.retry_after("client"), None);
        limiter.record_failure("client");
        assert!(limiter.retry_after("client").is_some());
        limiter.clear("client");
        assert_eq!(limiter.retry_after("client"), None);
    }

    #[test]
    fn concurrent_attempts_cannot_exceed_maximum_failures() {
        let limiter = AttemptLimiter::new(2, Duration::from_secs(60), Duration::from_secs(60));
        let first = limiter.begin("client").unwrap();
        let second = limiter.begin("client").unwrap();
        assert_eq!(limiter.begin("client").err(), Some(1));
        drop(first);
        // Dropping without recording failure releases the in-flight slot.
        let replacement = limiter.begin("client").unwrap();
        second.record_failure();
        replacement.record_failure();
        assert!(limiter.begin("client").is_err());
    }

    #[test]
    fn attempt_limiter_bounds_memory_without_evicting_active_blocks() {
        let limiter = AttemptLimiter::with_max_entries(
            1,
            Duration::from_secs(60),
            Duration::from_secs(60),
            2,
        );
        limiter.record_failure("blocked");
        assert!(limiter.retry_after("blocked").is_some());
        for index in 0..10 {
            let guard = limiter.begin(&format!("client-{index}")).unwrap();
            drop(guard);
        }
        assert!(limiter.retry_after("blocked").is_some());
        assert!(limiter.table.lock().unwrap().entries.len() <= 2);
    }

    #[test]
    fn normalizes_ipv6_addresses_to_64_prefix_and_canonicalizes_mapped_ipv4() {
        assert_eq!(rate_limit_ip_key("203.0.113.7"), "203.0.113.7");
        assert_eq!(rate_limit_ip_key("::ffff:203.0.113.7"), "203.0.113.7");
        assert_eq!(
            rate_limit_ip_key("2001:db8:1:2::1"),
            rate_limit_ip_key("2001:db8:1:2:ffff:ffff:ffff:ffff")
        );
        assert_eq!(rate_limit_ip_key("2001:db8:1:2::1"), "2001:db8:1:2::/64");
    }

    #[test]
    fn rate_limiter_allows_a_burst_then_throttles_per_key() {
        let limiter = RateLimiter::new(3, Duration::from_secs(60));
        let now = Instant::now();
        for _ in 0..3 {
            assert!(limiter.check_at("client", "node", now).is_ok());
        }
        assert_eq!(limiter.check_at("client", "node", now), Err(20));

        // Other callers have their own bucket.
        assert!(limiter.check_at("other", "node", now).is_ok());
    }

    #[test]
    fn rate_limiter_bounds_table_size() {
        let limiter = RateLimiter::with_max_entries(2, Duration::from_secs(60), 3);
        let now = Instant::now();
        for index in 0..10 {
            assert!(
                limiter
                    .check_at(
                        &format!("client-{index}"),
                        "node",
                        now + Duration::from_millis(index)
                    )
                    .is_ok()
            );
        }
        assert!(limiter.table.lock().unwrap().entries.len() <= 3);
    }

    #[test]
    fn loading_many_nodes_does_not_exhaust_one_nodes_history_budget() {
        let limiter = RateLimiter::new(120, Duration::from_secs(60));
        let now = Instant::now();
        for node in 0..150 {
            assert!(
                limiter
                    .check_at("client", &format!("node-{node}"), now)
                    .is_ok()
            );
        }
        // A detail request for an already loaded card remains available.
        assert!(limiter.check_at("client", "node-0", now).is_ok());
        for _ in 0..118 {
            assert!(limiter.check_at("client", "node-0", now).is_ok());
        }
        assert_eq!(limiter.check_at("client", "node-0", now), Err(1));
        assert!(limiter.check_at("client", "node-1", now).is_ok());
    }

    #[test]
    fn rate_limiter_refills_over_time() {
        let limiter = RateLimiter::new(2, Duration::from_secs(2));
        let now = Instant::now();
        assert!(limiter.check_at("client", "node", now).is_ok());
        assert!(limiter.check_at("client", "node", now).is_ok());
        assert_eq!(limiter.check_at("client", "node", now), Err(1));
        let later = now + Duration::from_secs(1);
        assert!(limiter.check_at("client", "node", later).is_ok());
        assert_eq!(limiter.check_at("client", "node", later), Err(1));
    }

    #[test]
    fn rate_limiter_never_accumulates_beyond_capacity() {
        let limiter = RateLimiter::new(2, Duration::from_secs(1));
        let now = Instant::now();
        assert!(limiter.check_at("client", "node", now).is_ok());
        // Let the existing bucket refill without expiring it.
        let later = now + Duration::from_secs(3);
        assert!(limiter.check_at("client", "node", later).is_ok());
        assert!(limiter.check_at("client", "node", later).is_ok());
        assert_eq!(limiter.check_at("client", "node", later), Err(1));
    }
}
