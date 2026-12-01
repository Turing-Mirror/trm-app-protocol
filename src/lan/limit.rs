use super::{
    clock::{millis, Clock, SystemClock},
    ConfigError, ErrorCode,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct LimitConfig {
    pub capacity: u32,
    pub refill_per_second: f64,
    pub max_keys: usize,
    pub max_key_bytes: usize,
    pub idle_ttl: Duration,
    pub cleanup_interval: Duration,
}

impl Default for LimitConfig {
    fn default() -> Self {
        Self {
            capacity: 5,
            refill_per_second: 1.0 / 10.0,
            max_keys: 1024,
            max_key_bytes: 256,
            idle_ttl: Duration::from_secs(300),
            cleanup_interval: Duration::from_secs(30),
        }
    }
}

struct Bucket {
    tokens: f64,
    updated_at: u64,
    last_used: u64,
}

struct State {
    buckets: HashMap<String, Bucket>,
    last_cleanup: u64,
}

/// A bounded, per-key token bucket. New keys are rejected when the table is full.
pub struct RateLimiter {
    config: LimitConfig,
    state: Mutex<State>,
    clock: Arc<dyn Clock>,
}

impl RateLimiter {
    pub fn new(config: LimitConfig) -> Result<Self, ConfigError> {
        Self::with_clock(config, Arc::new(SystemClock::default()))
    }

    pub fn with_clock(config: LimitConfig, clock: Arc<dyn Clock>) -> Result<Self, ConfigError> {
        if config.capacity == 0
            || !config.refill_per_second.is_finite()
            || config.refill_per_second <= 0.0
            || config.max_keys == 0
            || config.max_key_bytes == 0
            || millis(config.idle_ttl) == 0
            || millis(config.cleanup_interval) == 0
        {
            return Err(ConfigError("Rate and bounds must be positive and finite"));
        }
        Ok(Self {
            state: Mutex::new(State {
                buckets: HashMap::new(),
                last_cleanup: clock.now_ms(),
            }),
            config,
            clock,
        })
    }

    pub fn check(&self, key: &str) -> Result<(), ErrorCode> {
        self.check_n(key, 1)
    }

    /// Charge a request or an upload chunk without partially consuming tokens.
    pub fn check_n(&self, key: &str, cost: u32) -> Result<(), ErrorCode> {
        if key.len() > self.config.max_key_bytes || cost == 0 || cost > self.config.capacity {
            return Err(ErrorCode::RateLimited);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.clock.now_ms();
        self.cleanup_locked(&mut state, now);
        if !state.buckets.contains_key(key) && state.buckets.len() >= self.config.max_keys {
            return Err(ErrorCode::RateLimited);
        }
        let bucket = state.buckets.entry(key.into()).or_insert(Bucket {
            tokens: self.config.capacity as f64,
            updated_at: now,
            last_used: now,
        });
        bucket.tokens = self.refilled(bucket, now);
        bucket.updated_at = now;
        bucket.last_used = now;
        if bucket.tokens < cost as f64 {
            return Err(ErrorCode::RateLimited);
        }
        bucket.tokens -= cost as f64;
        Ok(())
    }

    /// Explicit housekeeping is optional; requests also perform periodic cleanup.
    pub fn cleanup(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.retain_active(&mut state, self.clock.now_ms());
    }

    pub fn key_count(&self) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.cleanup_locked(&mut state, self.clock.now_ms());
        state.buckets.len()
    }

    fn refilled(&self, bucket: &Bucket, now: u64) -> f64 {
        (bucket.tokens
            + now.saturating_sub(bucket.updated_at) as f64 / 1000.0 * self.config.refill_per_second)
            .min(self.config.capacity as f64)
    }

    fn cleanup_locked(&self, state: &mut State, now: u64) {
        if now.saturating_sub(state.last_cleanup) >= millis(self.config.cleanup_interval) {
            self.retain_active(state, now);
        }
    }

    fn retain_active(&self, state: &mut State, now: u64) {
        state.buckets.retain(|_, bucket| {
            now.saturating_sub(bucket.last_used) < millis(self.config.idle_ttl)
                || self.refilled(bucket, now) < self.config.capacity as f64
        });
        state.last_cleanup = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::testing::TestClock;

    #[test]
    fn burst_refill_and_independent_sources() {
        let clock = Arc::new(TestClock::new(1000));
        let limiter = RateLimiter::with_clock(
            LimitConfig {
                capacity: 2,
                refill_per_second: 1.0,
                ..LimitConfig::default()
            },
            clock.clone(),
        )
        .unwrap();
        assert_eq!(limiter.check_n("a", 2), Ok(()));
        assert_eq!(limiter.check("a"), Err(ErrorCode::RateLimited));
        assert_eq!(limiter.check("b"), Ok(()));
        clock.advance(999);
        assert!(limiter.check("a").is_err());
        clock.advance(1);
        assert_eq!(limiter.check("a"), Ok(()));
        assert!(limiter.check("a").is_err());
    }

    #[test]
    fn bounded_keys_and_idle_cleanup_do_not_reset_depleted_buckets() {
        let clock = Arc::new(TestClock::new(0));
        let limiter = RateLimiter::with_clock(
            LimitConfig {
                capacity: 2,
                refill_per_second: 1.0,
                max_keys: 2,
                max_key_bytes: 8,
                idle_ttl: Duration::from_millis(500),
                cleanup_interval: Duration::from_millis(500),
            },
            clock.clone(),
        )
        .unwrap();
        limiter.check_n("a", 2).unwrap();
        limiter.check_n("b", 2).unwrap();
        assert!(limiter.check("c").is_err());
        assert!(limiter.check("oversized").is_err());
        clock.advance(500);
        assert!(limiter.check("c").is_err());
        assert_eq!(limiter.key_count(), 2);
        clock.advance(1500);
        limiter.check("c").unwrap();
        assert_eq!(limiter.key_count(), 1);
    }
}
