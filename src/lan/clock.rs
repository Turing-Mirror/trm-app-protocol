use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Time source returning Unix milliseconds. Implementations must not go backwards.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

impl<F: Fn() -> u64 + Send + Sync> Clock for F {
    fn now_ms(&self) -> u64 {
        self()
    }
}

/// Wall-clock epoch anchored to a monotonic clock for this process.
pub struct SystemClock {
    epoch: u64,
    started: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            epoch: millis(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default(),
            ),
            started: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        self.epoch.saturating_add(millis(self.started.elapsed()))
    }
}

pub(crate) fn millis(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_accepts_an_injected_source() {
        let clock: &dyn Clock = &|| 1234;
        assert_eq!(clock.now_ms(), 1234);
        let clock = SystemClock::default();
        assert!(clock.now_ms() >= clock.epoch);
    }
}
