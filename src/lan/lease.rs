use super::{
    clock::{millis, Clock, SystemClock},
    ConfigError, ErrorCode, LanError,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::broadcast;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Holder {
    pub device_id: String,
    pub session_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Lease {
    pub id: String,
    pub generation: u64,
    pub expires_at: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ActiveLease {
    pub holder: Holder,
    pub lease: Lease,
}

/// Local is a trusted in-process identity, never a value decoded from a request.
pub enum ControlCaller<'a> {
    Local,
    Remote {
        holder: &'a Holder,
        lease_id: &'a str,
        generation: u64,
    },
}

#[derive(Clone, Debug)]
pub struct LeaseConfig {
    pub ttl: Duration,
    pub renew_interval: Duration,
    pub event_capacity: usize,
}

impl Default for LeaseConfig {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(30),
            renew_interval: Duration::from_secs(10),
            event_capacity: 64,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LeaseError {
    Busy { holder: Holder },
    ControlRequired,
    ControlLost,
}

impl LeaseError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Busy { .. } => ErrorCode::ControlBusy,
            Self::ControlRequired => ErrorCode::ControlRequired,
            Self::ControlLost => ErrorCode::ControlLost,
        }
    }
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.code().fmt(f)
    }
}

impl std::error::Error for LeaseError {}

impl From<LeaseError> for LanError {
    fn from(error: LeaseError) -> Self {
        error.code().into()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LeaseEvent {
    Acquired {
        current: ActiveLease,
    },
    Released {
        previous: ActiveLease,
    },
    Expired {
        previous: ActiveLease,
    },
    TakenOver {
        previous: ActiveLease,
        current: ActiveLease,
    },
    RevokedByLocal {
        previous: ActiveLease,
    },
}

#[derive(Default)]
struct State {
    active: Option<ActiveLease>,
    generation: u64,
}

/// Every transition, expiration check and event send takes place under one mutex.
pub struct LeaseManager {
    state: Mutex<State>,
    config: LeaseConfig,
    clock: Arc<dyn Clock>,
    events: broadcast::Sender<LeaseEvent>,
}

impl Default for LeaseManager {
    fn default() -> Self {
        Self::new(LeaseConfig::default()).expect("valid lease defaults")
    }
}

impl LeaseManager {
    pub fn new(config: LeaseConfig) -> Result<Self, ConfigError> {
        Self::with_clock(config, Arc::new(SystemClock::default()))
    }

    pub fn with_clock(config: LeaseConfig, clock: Arc<dyn Clock>) -> Result<Self, ConfigError> {
        if millis(config.ttl) == 0
            || millis(config.renew_interval) == 0
            || config.renew_interval >= config.ttl
            || config.event_capacity == 0
        {
            return Err(ConfigError("Lease renewal must be positive and shorter than the lifetime; event capacity must be positive"));
        }
        let (events, _) = broadcast::channel(config.event_capacity);
        Ok(Self {
            state: Mutex::new(State::default()),
            config,
            clock,
            events,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LeaseEvent> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let receiver = self.events.subscribe();
        self.expire(&mut state, self.clock.now_ms());
        receiver
    }

    pub fn renew_interval(&self) -> Duration {
        self.config.renew_interval
    }

    /// Acquiring again from the same holder is idempotent and does not renew.
    pub fn acquire(&self, holder: Holder, takeover: bool) -> Result<Lease, LeaseError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.clock.now_ms();
        self.expire(&mut state, now);
        if let Some(active) = &state.active {
            if active.holder == holder {
                return Ok(active.lease.clone());
            }
            if !takeover {
                return Err(LeaseError::Busy {
                    holder: active.holder.clone(),
                });
            }
        }
        state.generation = state
            .generation
            .checked_add(1)
            .expect("lease generation exhausted");
        let lease = Lease {
            id: uuid::Uuid::new_v4().to_string(),
            generation: state.generation,
            expires_at: now.saturating_add(millis(self.config.ttl)),
        };
        let current = ActiveLease {
            holder,
            lease: lease.clone(),
        };
        let previous = state.active.replace(current.clone());
        let event = match previous {
            Some(previous) => LeaseEvent::TakenOver { previous, current },
            None => LeaseEvent::Acquired { current },
        };
        let _ = self.events.send(event);
        Ok(lease)
    }

    pub fn renew(&self, lease_id: &str) -> Result<Lease, LeaseError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.clock.now_ms();
        self.expire(&mut state, now);
        Self::validate(&state, lease_id, None, None)?;
        let active = state.active.as_mut().expect("validated active lease");
        active.lease.expires_at = now.saturating_add(millis(self.config.ttl));
        Ok(active.lease.clone())
    }

    pub fn release(&self, lease_id: &str) -> Result<(), LeaseError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.expire(&mut state, self.clock.now_ms());
        Self::validate(&state, lease_id, None, None)?;
        let previous = state.active.take().expect("validated active lease");
        let _ = self.events.send(LeaseEvent::Released { previous });
        Ok(())
    }

    pub fn check(&self, lease_id: &str, generation: u64) -> Result<(), LeaseError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.expire(&mut state, self.clock.now_ms());
        Self::validate(&state, lease_id, Some(generation), None)
    }

    /// Additionally bind a remote write to the authenticated device and control session.
    pub fn check_caller(&self, caller: ControlCaller<'_>) -> Result<(), LeaseError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.expire(&mut state, self.clock.now_ms());
        match caller {
            ControlCaller::Local => Ok(()),
            ControlCaller::Remote {
                holder,
                lease_id,
                generation,
            } => Self::validate(&state, lease_id, Some(generation), Some(holder)),
        }
    }

    pub fn revoke_remote(&self) -> Option<ActiveLease> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.expire(&mut state, self.clock.now_ms());
        let previous = state.active.take()?;
        let _ = self.events.send(LeaseEvent::RevokedByLocal {
            previous: previous.clone(),
        });
        Some(previous)
    }

    pub fn current(&self) -> Option<ActiveLease> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.expire(&mut state, self.clock.now_ms());
        state.active.clone()
    }

    /// Call again at this deadline to emit Expired even when no requests arrive.
    pub fn next_expiry(&self) -> Option<u64> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.expire(&mut state, self.clock.now_ms());
        state.active.as_ref().map(|active| active.lease.expires_at)
    }

    fn validate(
        state: &State,
        id: &str,
        generation: Option<u64>,
        holder: Option<&Holder>,
    ) -> Result<(), LeaseError> {
        if id.is_empty() {
            return Err(LeaseError::ControlRequired);
        }
        match &state.active {
            Some(active)
                if active.lease.id == id
                    && generation
                        .is_none_or(|generation| generation == active.lease.generation)
                    && holder.is_none_or(|holder| *holder == active.holder) =>
            {
                Ok(())
            }
            _ => Err(LeaseError::ControlLost),
        }
    }

    fn expire(&self, state: &mut State, now: u64) {
        if state
            .active
            .as_ref()
            .is_some_and(|active| now >= active.lease.expires_at)
        {
            let previous = state.active.take().expect("expired lease exists");
            let _ = self.events.send(LeaseEvent::Expired { previous });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::testing::TestClock;

    fn holder(session: &str) -> Holder {
        Holder {
            device_id: "device".into(),
            session_id: session.into(),
        }
    }

    #[test]
    fn acquire_busy_takeover_and_local_priority() {
        let manager = LeaseManager::default();
        let mut events = manager.subscribe();
        let first = manager.acquire(holder("one"), false).unwrap();
        assert_eq!(manager.acquire(holder("one"), false).unwrap(), first);
        assert_eq!(
            manager.acquire(holder("two"), false),
            Err(LeaseError::Busy {
                holder: holder("one")
            })
        );
        let second = manager.acquire(holder("two"), true).unwrap();
        assert_eq!(second.generation, first.generation + 1);
        assert_ne!(first.id, second.id);
        assert_eq!(
            manager.check(&first.id, first.generation),
            Err(LeaseError::ControlLost)
        );
        assert_eq!(
            manager.check(&second.id, first.generation),
            Err(LeaseError::ControlLost)
        );
        manager.check(&second.id, second.generation).unwrap();
        assert_eq!(
            manager.check_caller(ControlCaller::Remote {
                holder: &holder("one"),
                lease_id: &second.id,
                generation: second.generation,
            }),
            Err(LeaseError::ControlLost)
        );
        manager.check_caller(ControlCaller::Local).unwrap();
        assert_eq!(manager.current().unwrap().lease, second);
        manager.revoke_remote().unwrap();
        assert_eq!(
            manager.check(&second.id, second.generation),
            Err(LeaseError::ControlLost)
        );
        manager.check_caller(ControlCaller::Local).unwrap();
        let third = manager.acquire(holder("three"), false).unwrap();
        manager.release(&third.id).unwrap();
        assert_eq!(manager.check("", 0), Err(LeaseError::ControlRequired));
        assert!(matches!(
            events.try_recv().unwrap(),
            LeaseEvent::Acquired { .. }
        ));
        assert!(
            matches!(events.try_recv().unwrap(), LeaseEvent::TakenOver { previous, .. } if previous.lease == first)
        );
        assert!(matches!(
            events.try_recv().unwrap(),
            LeaseEvent::RevokedByLocal { .. }
        ));
        assert!(matches!(
            events.try_recv().unwrap(),
            LeaseEvent::Acquired { .. }
        ));
        assert!(matches!(
            events.try_recv().unwrap(),
            LeaseEvent::Released { .. }
        ));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn renewal_expiration_and_event_order_use_injected_time() {
        let clock = Arc::new(TestClock::new(1000));
        let manager = LeaseManager::with_clock(LeaseConfig::default(), clock.clone()).unwrap();
        let mut events = manager.subscribe();
        let first = manager.acquire(holder("one"), false).unwrap();
        assert_eq!(manager.next_expiry(), Some(31_000));
        assert_eq!(manager.renew_interval(), Duration::from_secs(10));
        clock.advance(10_000);
        let renewed = manager.renew(&first.id).unwrap();
        assert_eq!(renewed.expires_at, 41_000);
        assert_eq!(renewed.generation, first.generation);
        clock.advance(29_999);
        manager.check(&first.id, first.generation).unwrap();
        clock.advance(1);
        assert_eq!(manager.next_expiry(), None);
        assert_eq!(manager.renew(&first.id), Err(LeaseError::ControlLost));
        let next = manager.acquire(holder("two"), false).unwrap();
        assert_eq!(next.generation, first.generation + 1);
        assert!(matches!(
            events.try_recv().unwrap(),
            LeaseEvent::Acquired { .. }
        ));
        assert!(
            matches!(events.try_recv().unwrap(), LeaseEvent::Expired { previous } if previous.lease == renewed)
        );
        assert!(matches!(
            events.try_recv().unwrap(),
            LeaseEvent::Acquired { .. }
        ));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn concurrent_acquisition_has_one_writer() {
        let manager = Arc::new(LeaseManager::default());
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let manager = manager.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    manager.acquire(holder(&index.to_string()), false).is_ok()
                })
            })
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .filter_map(|h| h.join().unwrap().then_some(()))
                .count(),
            1
        );
    }
}
