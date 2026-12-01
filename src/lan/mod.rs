//! Framework-independent LAN pairing, credentials and control.
//! All public timestamps are Unix milliseconds.
pub mod clock;
pub mod devices;
pub mod invite;
pub mod lease;
pub mod limit;
#[cfg(feature = "lan-tls")]
pub mod tls;
pub mod web;

mod storage;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use subtle::ConstantTimeEq;

/// Stable wire error codes shared by products.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidInvite,
    RateLimited,
    Unauthorized,
    ControlRequired,
    ControlBusy,
    ControlLost,
    OriginRejected,
    CsrfRejected,
    InvalidDevice,
    StorageFailed,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInvite => "invalid_invite",
            Self::RateLimited => "rate_limited",
            Self::Unauthorized => "unauthorized",
            Self::ControlRequired => "control_required",
            Self::ControlBusy => "control_busy",
            Self::ControlLost => "control_lost",
            Self::OriginRejected => "origin_rejected",
            Self::CsrfRejected => "csrf_rejected",
            Self::InvalidDevice => "invalid_device",
            Self::StorageFailed => "storage_failed",
        })
    }
}

impl std::error::Error for ErrorCode {}

/// Local diagnostics. Return the code to peers; retain storage details locally.
#[derive(Debug)]
pub struct LanError {
    pub code: ErrorCode,
    pub message: String,
}

impl LanError {
    pub(crate) fn storage(error: impl fmt::Display) -> Self {
        Self {
            code: ErrorCode::StorageFailed,
            message: error.to_string(),
        }
    }
}

impl From<ErrorCode> for LanError {
    fn from(code: ErrorCode) -> Self {
        Self {
            code,
            message: code.to_string(),
        }
    }
}

impl fmt::Display for LanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for LanError {}

/// Invalid local configuration, separate from request error codes.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ConfigError(pub &'static str);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub hex: String,
    pub base64: String,
}

pub(crate) fn secret() -> Result<String, LanError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(LanError::storage)?;
    Ok(hex::encode(bytes))
}

pub(crate) fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

pub(crate) fn secret_eq(left: &str, right: &str) -> bool {
    bool::from(digest(left).ct_eq(&digest(right)))
}

#[cfg(test)]
pub(crate) mod testing {
    use super::clock::Clock;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    pub struct TestClock(pub AtomicU64);

    impl TestClock {
        pub fn new(now: u64) -> Self {
            Self(AtomicU64::new(now))
        }

        pub fn advance(&self, millis: u64) {
            self.0.fetch_add(millis, Ordering::SeqCst);
        }
    }

    impl Clock for TestClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    pub struct TestDir(pub PathBuf);

    impl TestDir {
        pub fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("trm-lan-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_codes_are_stable_strings() {
        for code in [
            ErrorCode::InvalidInvite,
            ErrorCode::RateLimited,
            ErrorCode::Unauthorized,
            ErrorCode::ControlRequired,
            ErrorCode::ControlBusy,
            ErrorCode::ControlLost,
            ErrorCode::OriginRejected,
            ErrorCode::CsrfRejected,
            ErrorCode::InvalidDevice,
            ErrorCode::StorageFailed,
        ] {
            let value = serde_json::to_value(code).unwrap();
            assert_eq!(value.as_str().unwrap(), code.to_string());
            assert_eq!(serde_json::from_value::<ErrorCode>(value).unwrap(), code);
        }
    }
}
