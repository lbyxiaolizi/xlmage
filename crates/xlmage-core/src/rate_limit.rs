//! Bounded-memory in-process sliding-window rate limiter (minute / hour / day windows).
//!
//! Uses a two-slot weighted sliding-window counter per `(key, window)` so memory per key is O(1)
//! regardless of quota magnitude, and caps tracked keys with idle-entry eviction to prevent
//! unbounded growth under high-cardinality abuse.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use xlmage_shared::RoleGroupConfig;

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3_600);
const DAY: Duration = Duration::from_secs(86_400);

/// Default maximum number of distinct rate-limit keys kept in memory simultaneously.
pub const DEFAULT_RATE_LIMIT_MAX_KEYS: usize = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitWindow {
    Minute,
    Hour,
    Day,
}

/// Request quota across minute, hour, and day sliding windows (`0` or negative disables a window).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitQuota {
    pub per_minute: u32,
    pub per_hour: u32,
    pub per_day: u32,
}

impl RateLimitQuota {
    pub fn from_role_group(group: &RoleGroupConfig) -> Self {
        Self {
            per_minute: group.rate_per_minute.max(0) as u32,
            per_hour: group.rate_per_hour.max(0) as u32,
            per_day: group.rate_per_day.max(0) as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitDecision {
    Allowed,
    Limited {
        window: RateLimitWindow,
        retry_after_secs: u64,
    },
}

#[derive(Debug, Clone, Copy)]
struct SlidingCounter {
    window_start: Instant,
    prev_count: u32,
    curr_count: u32,
}

impl SlidingCounter {
    fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            prev_count: 0,
            curr_count: 0,
        }
    }

    fn advance(&mut self, now: Instant, duration: Duration) {
        let elapsed = now.saturating_duration_since(self.window_start);
        let dur_nanos = duration.as_nanos();
        if elapsed >= duration {
            let periods = elapsed.as_nanos() / dur_nanos;
            if periods == 1 {
                self.prev_count = self.curr_count;
            } else {
                self.prev_count = 0;
            }
            self.curr_count = 0;
            let shift_secs = (periods as u64).saturating_mul(duration.as_secs());
            self.window_start += Duration::from_secs(shift_secs);
        }
    }

    fn estimated_count(&self, now: Instant, duration: Duration) -> f64 {
        let elapsed = now.saturating_duration_since(self.window_start).as_secs_f64();
        let dur = duration.as_secs_f64();
        let weight = ((dur - elapsed) / dur).clamp(0.0, 1.0);
        f64::from(self.prev_count) * weight + f64::from(self.curr_count)
    }

    fn retry_after_secs(&self, now: Instant, duration: Duration) -> u64 {
        let elapsed = now.saturating_duration_since(self.window_start);
        let remaining = duration.saturating_sub(elapsed);
        remaining.as_secs().max(1)
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    minute: SlidingCounter,
    hour: SlidingCounter,
    day: SlidingCounter,
    last_seen: Instant,
}

impl Entry {
    fn new(now: Instant) -> Self {
        Self {
            minute: SlidingCounter::new(now),
            hour: SlidingCounter::new(now),
            day: SlidingCounter::new(now),
            last_seen: now,
        }
    }

    fn advance_all(&mut self, now: Instant) {
        self.minute.advance(now, MINUTE);
        self.hour.advance(now, HOUR);
        self.day.advance(now, DAY);
    }

    fn is_idle(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_seen) >= DAY
    }
}

struct Inner {
    entries: HashMap<String, Entry>,
    ops_since_sweep: usize,
}

/// Thread-safe sliding-window rate limiter with bounded memory.
pub struct RateLimiter {
    max_keys: usize,
    sweep_interval: usize,
    inner: Mutex<Inner>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(DEFAULT_RATE_LIMIT_MAX_KEYS)
    }
}

impl RateLimiter {
    pub fn new(max_keys: usize) -> Self {
        let max_keys = max_keys.max(1);
        Self {
            max_keys,
            sweep_interval: (max_keys / 8).clamp(64, 4_096),
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                ops_since_sweep: 0,
            }),
        }
    }

    /// Checks and consumes 1 token for `key` against `quota` using `Instant::now()`.
    pub fn check(&self, key: &str, quota: RateLimitQuota) -> RateLimitDecision {
        self.check_at(key, quota, Instant::now())
    }

    /// Deterministic variant accepting an explicit monotonic `Instant` (used in tests).
    pub fn check_at(&self, key: &str, quota: RateLimitQuota, now: Instant) -> RateLimitDecision {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        inner.ops_since_sweep += 1;
        if inner.ops_since_sweep >= self.sweep_interval {
            inner.entries.retain(|_, entry| !entry.is_idle(now));
            inner.ops_since_sweep = 0;
        }

        if !inner.entries.contains_key(key) && inner.entries.len() >= self.max_keys {
            inner.entries.retain(|_, entry| !entry.is_idle(now));
            if inner.entries.len() >= self.max_keys {
                // Evict the oldest tracked key so memory stays strictly bounded.
                if let Some(oldest_key) = inner
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_seen)
                    .map(|(k, _)| k.clone())
                {
                    inner.entries.remove(&oldest_key);
                }
            }
        }

        let entry = inner
            .entries
            .entry(key.to_string())
            .or_insert_with(|| Entry::new(now));
        entry.advance_all(now);
        entry.last_seen = now;

        for (window, limit, duration, counter) in [
            (RateLimitWindow::Minute, quota.per_minute, MINUTE, &entry.minute),
            (RateLimitWindow::Hour, quota.per_hour, HOUR, &entry.hour),
            (RateLimitWindow::Day, quota.per_day, DAY, &entry.day),
        ] {
            if limit > 0 && counter.estimated_count(now, duration) + 1.0 > f64::from(limit) {
                return RateLimitDecision::Limited {
                    window,
                    retry_after_secs: counter.retry_after_secs(now, duration),
                };
            }
        }

        if quota.per_minute > 0 {
            entry.minute.curr_count = entry.minute.curr_count.saturating_add(1);
        }
        if quota.per_hour > 0 {
            entry.hour.curr_count = entry.hour.curr_count.saturating_add(1);
        }
        if quota.per_day > 0 {
            entry.day.curr_count = entry.day.curr_count.saturating_add(1);
        }

        RateLimitDecision::Allowed
    }

    pub fn tracked_keys(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .len()
    }
}
