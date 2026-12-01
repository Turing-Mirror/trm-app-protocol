use super::{
    clock::{millis, Clock, SystemClock},
    digest,
    limit::{LimitConfig, RateLimiter},
    secret, ConfigError, ErrorCode, Fingerprint, LanError,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;

#[derive(Clone, Debug)]
pub struct InviteConfig {
    pub ttl: Duration,
    pub max_failures: u32,
    pub source_limit: LimitConfig,
}

impl Default for InviteConfig {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(120),
            max_failures: 5,
            source_limit: LimitConfig::default(),
        }
    }
}

/// Only the product assembles URLs and QR payloads from these fields.
#[derive(Debug, Serialize)]
pub struct Invite {
    pub ticket: String,
    pub code: String,
    pub expires_at: u64,
    pub instance: String,
    pub fingerprint: Option<Fingerprint>,
}

/// A single-use, instance-bound proof accepted by DeviceStore::pair.
/// It cannot be constructed, cloned or deserialized by a caller.
#[derive(Debug)]
pub struct RedeemedInvite {
    pub(crate) instance: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum InviteError {
    #[serde(rename = "invalid_invite")]
    Invalid,
    #[serde(rename = "rate_limited")]
    RateLimited,
}

impl InviteError {
    pub fn code(self) -> ErrorCode {
        match self {
            Self::Invalid => ErrorCode::InvalidInvite,
            Self::RateLimited => ErrorCode::RateLimited,
        }
    }
}

impl fmt::Display for InviteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.code().fmt(f)
    }
}

impl std::error::Error for InviteError {}

impl From<InviteError> for LanError {
    fn from(error: InviteError) -> Self {
        error.code().into()
    }
}

struct Pending {
    ticket_hash: [u8; 32],
    code_hash: [u8; 32],
    expires_at: u64,
    failures: u32,
}

pub struct InviteManager {
    instance: String,
    config: InviteConfig,
    pending: Mutex<Option<Pending>>,
    limiter: RateLimiter,
    clock: Arc<dyn Clock>,
}

impl InviteManager {
    pub fn new(instance: impl Into<String>) -> Self {
        Self::with_config(instance, InviteConfig::default()).expect("valid invitation defaults")
    }

    pub fn with_config(
        instance: impl Into<String>,
        config: InviteConfig,
    ) -> Result<Self, ConfigError> {
        Self::with_clock(instance, config, Arc::new(SystemClock::default()))
    }

    pub fn with_clock(
        instance: impl Into<String>,
        config: InviteConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ConfigError> {
        if millis(config.ttl) == 0 || config.max_failures == 0 {
            return Err(ConfigError(
                "Invitation lifetime and failure limit must be positive",
            ));
        }
        Ok(Self {
            instance: instance.into(),
            limiter: RateLimiter::with_clock(config.source_limit.clone(), clock.clone())?,
            config,
            pending: Mutex::new(None),
            clock,
        })
    }

    pub fn create(&self, fingerprint: Option<Fingerprint>) -> Result<Invite, LanError> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let ticket = loop {
            let ticket = secret()?;
            if pending
                .as_ref()
                .is_none_or(|old| !bool::from(old.ticket_hash.ct_eq(&digest(&ticket))))
            {
                break ticket;
            }
        };
        // Rejection sampling avoids modulo bias while preserving leading zeroes.
        const CODE_SPACE: u64 = 1_000_000;
        const ACCEPT_BELOW: u64 = (u32::MAX as u64 + 1) / CODE_SPACE * CODE_SPACE;
        let code = loop {
            let number = getrandom::u32().map_err(LanError::storage)? as u64;
            if number < ACCEPT_BELOW {
                let code = format!("{:06}", number % CODE_SPACE);
                if pending
                    .as_ref()
                    .is_none_or(|old| !bool::from(old.code_hash.ct_eq(&digest(&code))))
                {
                    break code;
                }
            }
        };
        let expires_at = self.clock.now_ms().saturating_add(millis(self.config.ttl));
        *pending = Some(Pending {
            ticket_hash: digest(&ticket),
            code_hash: digest(&code),
            expires_at,
            failures: 0,
        });
        Ok(Invite {
            ticket,
            code,
            expires_at,
            instance: self.instance.clone(),
            fingerprint,
        })
    }

    pub fn redeem_ticket(&self, ticket: &str, source: &str) -> Result<RedeemedInvite, InviteError> {
        self.redeem(ticket, source, false)
    }

    pub fn redeem_code(&self, code: &str, source: &str) -> Result<RedeemedInvite, InviteError> {
        self.redeem(code, source, true)
    }

    fn redeem(
        &self,
        value: &str,
        source: &str,
        is_code: bool,
    ) -> Result<RedeemedInvite, InviteError> {
        self.limiter
            .check(source)
            .map_err(|_| InviteError::RateLimited)?;
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(invite) = pending.as_mut() else {
            return Err(InviteError::Invalid);
        };
        if self.clock.now_ms() >= invite.expires_at {
            *pending = None;
            return Err(InviteError::Invalid);
        }
        let expected = if is_code {
            &invite.code_hash
        } else {
            &invite.ticket_hash
        };
        if bool::from(expected.ct_eq(&digest(value))) {
            *pending = None;
            return Ok(RedeemedInvite {
                instance: self.instance.clone(),
            });
        }
        invite.failures += 1;
        if invite.failures >= self.config.max_failures {
            *pending = None;
        }
        Err(InviteError::Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::testing::TestClock;

    #[test]
    fn either_channel_consumes_both_and_new_invitation_invalidates_old() {
        let manager = InviteManager::new("instance");
        let first = manager.create(None).unwrap();
        assert_eq!(first.ticket.len(), 64);
        assert_eq!(first.code.len(), 6);
        assert!(first.code.bytes().all(|c| c.is_ascii_digit()));
        manager.redeem_ticket(&first.ticket, "a").unwrap();
        assert_eq!(
            manager.redeem_code(&first.code, "b").unwrap_err(),
            InviteError::Invalid
        );
        let second = manager.create(None).unwrap();
        manager.redeem_code(&second.code, "a").unwrap();
        assert_eq!(
            manager.redeem_ticket(&second.ticket, "b").unwrap_err(),
            InviteError::Invalid
        );
        let old = manager.create(None).unwrap();
        let current = manager.create(None).unwrap();
        assert_eq!(
            manager.redeem_ticket(&old.ticket, "c").unwrap_err(),
            InviteError::Invalid
        );
        assert_eq!(
            manager.redeem_code(&old.code, "c").unwrap_err(),
            InviteError::Invalid
        );
        manager.redeem_code(&current.code, "c").unwrap();
    }

    #[test]
    fn expiry_and_shared_failure_budget() {
        let clock = Arc::new(TestClock::new(100));
        let manager =
            InviteManager::with_clock("i", InviteConfig::default(), clock.clone()).unwrap();
        let invite = manager.create(None).unwrap();
        assert_eq!(invite.expires_at, 120_100);
        clock.advance(120_000);
        assert_eq!(
            manager.redeem_code(&invite.code, "a").unwrap_err(),
            InviteError::Invalid
        );
        let invite = manager.create(None).unwrap();
        for index in 0..5 {
            let result = if index % 2 == 0 {
                manager.redeem_ticket("wrong", &format!("source-{index}"))
            } else {
                manager.redeem_code("wrong", &format!("source-{index}"))
            };
            assert_eq!(result.unwrap_err(), InviteError::Invalid);
        }
        assert_eq!(
            manager
                .redeem_ticket(&invite.ticket, "new-source")
                .unwrap_err(),
            InviteError::Invalid
        );
        assert_eq!(
            manager
                .redeem_code(&invite.code, "another-source")
                .unwrap_err(),
            InviteError::Invalid
        );
    }

    #[test]
    fn source_rate_limit_survives_invitation_refresh() {
        let clock = Arc::new(TestClock::new(0));
        let config = InviteConfig {
            ttl: Duration::from_secs(10),
            max_failures: 2,
            source_limit: LimitConfig {
                capacity: 1,
                refill_per_second: 1.0,
                ..LimitConfig::default()
            },
        };
        let manager = InviteManager::with_clock("i", config, clock.clone()).unwrap();
        manager.create(None).unwrap();
        assert_eq!(
            manager.redeem_code("wrong", "a").unwrap_err(),
            InviteError::Invalid
        );
        let invite = manager.create(None).unwrap();
        assert_eq!(
            manager.redeem_code(&invite.code, "a").unwrap_err(),
            InviteError::RateLimited
        );
        clock.advance(1000);
        manager.redeem_code(&invite.code, "a").unwrap();
        let invite = manager.create(None).unwrap();
        assert_eq!(
            manager.redeem_ticket("wrong", "b").unwrap_err(),
            InviteError::Invalid
        );
        assert_eq!(
            manager.redeem_code("wrong", "c").unwrap_err(),
            InviteError::Invalid
        );
        assert_eq!(
            manager.redeem_ticket(&invite.ticket, "d").unwrap_err(),
            InviteError::Invalid
        );
    }

    #[test]
    fn concurrent_redemptions_have_one_winner() {
        let manager = Arc::new(InviteManager::new("i"));
        let invite = manager.create(None).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = [invite.ticket, invite.code]
            .into_iter()
            .enumerate()
            .map(|(i, value)| {
                let manager = manager.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    if i == 0 {
                        manager.redeem_ticket(&value, "a")
                    } else {
                        manager.redeem_code(&value, "b")
                    }
                    .is_ok()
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
