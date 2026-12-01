use super::{
    clock::{Clock, SystemClock},
    digest,
    invite::RedeemedInvite,
    secret, storage, ErrorCode, LanError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;

const TOUCH_INTERVAL_MS: u64 = 60_000;
const EVENT_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    App,
    Browser,
    Tool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub paired_at: u64,
    pub last_seen: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Caller {
    pub device_id: String,
    pub name: String,
    pub kind: DeviceKind,
}

/// The token is returned once and is never retained by the store.
#[derive(Serialize)]
pub struct Credential {
    pub token: String,
    pub instance: String,
    pub device: Device,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DeviceEvent {
    Paired { device: Device },
    Revoked { device_id: String },
    Renamed { device: Device },
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredDevice {
    #[serde(flatten)]
    device: Device,
    token_hash: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Stored {
    instance: String,
    devices: Vec<StoredDevice>,
}

struct State {
    stored: Stored,
    last_write: u64,
}

/// Open once per file, then share the store through Arc inside the product.
pub struct DeviceStore {
    path: PathBuf,
    state: Mutex<State>,
    events: broadcast::Sender<DeviceEvent>,
    clock: Arc<dyn Clock>,
}

impl DeviceStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LanError> {
        Self::with_clock(path, Arc::new(SystemClock::default()))
    }

    pub fn with_clock(path: impl AsRef<Path>, clock: Arc<dyn Clock>) -> Result<Self, LanError> {
        let path = path.as_ref().to_path_buf();
        let stored: Stored = match std::fs::read(&path) {
            Ok(bytes) => {
                let stored: Stored = serde_json::from_slice(&bytes).map_err(LanError::storage)?;
                validate_store(&stored)?;
                stored
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let stored = Stored {
                    instance: secret()?,
                    devices: Vec::new(),
                };
                storage::write_json(&path, &stored)?;
                stored
            }
            Err(e) => return Err(LanError::storage(e)),
        };
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Ok(Self {
            path,
            state: Mutex::new(State {
                stored,
                last_write: clock.now_ms(),
            }),
            events,
            clock,
        })
    }

    pub fn instance(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stored
            .instance
            .clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DeviceEvent> {
        self.events.subscribe()
    }

    pub fn pair(
        &self,
        invite: RedeemedInvite,
        id: &str,
        name: &str,
        kind: DeviceKind,
    ) -> Result<Credential, LanError> {
        let name = validate_device(id, name)?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if invite.instance != state.stored.instance {
            return Err(ErrorCode::InvalidInvite.into());
        }
        let token = secret()?;
        let now = self.clock.now_ms();
        let device = Device {
            id: id.into(),
            name,
            kind,
            paired_at: now,
            last_seen: now,
        };
        let mut next = state.stored.clone();
        next.devices.retain(|d| d.device.id != id);
        next.devices.push(StoredDevice {
            device: device.clone(),
            token_hash: hex::encode(digest(&token)),
        });
        self.commit(&mut state, next)?;
        let _ = self.events.send(DeviceEvent::Paired {
            device: device.clone(),
        });
        Ok(Credential {
            token,
            instance: state.stored.instance.clone(),
            device,
        })
    }

    pub fn authorize(&self, token: &str) -> Option<Caller> {
        if token.len() != 64 {
            return None;
        }
        let hash = hex::encode(digest(token));
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut caller = None;
        for stored in &state.stored.devices {
            if bool::from(stored.token_hash.as_bytes().ct_eq(hash.as_bytes())) {
                caller = Some(Caller {
                    device_id: stored.device.id.clone(),
                    name: stored.device.name.clone(),
                    kind: stored.device.kind,
                });
            }
        }
        caller
    }

    pub fn list(&self) -> Vec<Device> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stored
            .devices
            .iter()
            .map(|d| d.device.clone())
            .collect()
    }

    /// Revoking an already absent device succeeds without emitting another event.
    pub fn revoke(&self, id: &str) -> Result<(), LanError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.stored.devices.iter().any(|d| d.device.id == id) {
            return Ok(());
        }
        let mut next = state.stored.clone();
        next.devices.retain(|d| d.device.id != id);
        self.commit(&mut state, next)?;
        let _ = self.events.send(DeviceEvent::Revoked {
            device_id: id.into(),
        });
        Ok(())
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<(), LanError> {
        let name = validate_device(id, name)?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = state.stored.clone();
        let stored = next
            .devices
            .iter_mut()
            .find(|d| d.device.id == id)
            .ok_or(ErrorCode::InvalidDevice)?;
        stored.device.name = name;
        let device = stored.device.clone();
        self.commit(&mut state, next)?;
        let _ = self.events.send(DeviceEvent::Renamed { device });
        Ok(())
    }

    /// Update in-memory presence on every call; presence-only writes are at least 60 s apart.
    pub fn touch(&self, id: &str) -> Result<(), LanError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.clock.now_ms();
        let mut next = state.stored.clone();
        let device = next
            .devices
            .iter_mut()
            .find(|d| d.device.id == id)
            .ok_or(ErrorCode::InvalidDevice)?;
        device.device.last_seen = now.max(device.device.last_seen);
        if now.saturating_sub(state.last_write) >= TOUCH_INTERVAL_MS {
            self.commit(&mut state, next)?;
        } else {
            state.stored = next;
        }
        Ok(())
    }

    fn commit(&self, state: &mut State, next: Stored) -> Result<(), LanError> {
        storage::write_json(&self.path, &next)?;
        state.stored = next;
        state.last_write = self.clock.now_ms();
        Ok(())
    }
}

/// Validate the ID and return the sanitized name, matching RVC pairing.rs.
pub fn validate_device(id: &str, name: &str) -> Result<String, ErrorCode> {
    if id.is_empty() || id.len() > 80 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(ErrorCode::InvalidDevice);
    }
    let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    if name.trim().is_empty() {
        return Err(ErrorCode::InvalidDevice);
    }
    Ok(name)
}

fn validate_store(stored: &Stored) -> Result<(), LanError> {
    let is_hash = |value: &str| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit());
    let mut ids = HashSet::new();
    if !is_hash(&stored.instance)
        || stored.devices.iter().any(|d| {
            !is_hash(&d.token_hash)
                || validate_device(&d.device.id, &d.device.name).as_ref() != Ok(&d.device.name)
                || !ids.insert(&d.device.id)
        })
    {
        return Err(LanError::storage("Invalid device store contents"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::{
        invite::InviteManager,
        testing::{TestClock, TestDir},
    };

    fn pair(store: &DeviceStore, id: &str) -> Credential {
        let manager = InviteManager::new(store.instance());
        let invite = manager.create(None).unwrap();
        store
            .pair(
                manager.redeem_code(&invite.code, "source").unwrap(),
                id,
                "Phone\n",
                DeviceKind::Browser,
            )
            .unwrap()
    }

    #[test]
    fn tokens_are_not_persisted_and_revocation_survives_reopen() {
        let dir = TestDir::new();
        let path = dir.0.join("devices.json");
        let store = DeviceStore::open(&path).unwrap();
        let mut events = store.subscribe();
        let credential = pair(&store, "device-1");
        assert_eq!(credential.token.len(), 64);
        assert_eq!(store.authorize(&credential.token).unwrap().name, "Phone");
        assert!(matches!(
            events.try_recv().unwrap(),
            DeviceEvent::Paired { .. }
        ));
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains(&credential.token));
        assert!(!serde_json::to_string(&store.list())
            .unwrap()
            .contains("token_hash"));
        store.rename("device-1", "Tablet").unwrap();
        assert_eq!(store.authorize(&credential.token).unwrap().name, "Tablet");
        assert!(matches!(
            events.try_recv().unwrap(),
            DeviceEvent::Renamed { .. }
        ));
        let instance = store.instance();
        store.revoke("device-1").unwrap();
        assert!(store.authorize(&credential.token).is_none());
        assert_eq!(
            events.try_recv().unwrap(),
            DeviceEvent::Revoked {
                device_id: "device-1".into()
            }
        );
        drop(store);
        let reopened = DeviceStore::open(&path).unwrap();
        assert_eq!(reopened.instance(), instance);
        assert!(reopened.authorize(&credential.token).is_none());
    }

    #[test]
    fn corrupted_files_are_reported_without_overwriting() {
        let dir = TestDir::new();
        let path = dir.0.join("devices.json");
        let bytes = b"{broken";
        std::fs::write(&path, bytes).unwrap();
        assert!(matches!(
            DeviceStore::open(&path),
            Err(LanError {
                code: ErrorCode::StorageFailed,
                ..
            })
        ));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn presence_is_throttled_globally_and_ids_follow_rvc_rules() {
        let dir = TestDir::new();
        let path = dir.0.join("devices.json");
        let clock = Arc::new(TestClock::new(1000));
        let store = DeviceStore::with_clock(&path, clock.clone()).unwrap();
        pair(&store, "a");
        pair(&store, "b");
        let initial = std::fs::read(&path).unwrap();
        clock.advance(59_999);
        store.touch("a").unwrap();
        assert_eq!(store.list()[0].last_seen, 60_999);
        assert_eq!(std::fs::read(&path).unwrap(), initial);
        clock.advance(1);
        store.touch("b").unwrap();
        let stored: Stored = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored.devices[0].device.last_seen, 60_999);
        assert_eq!(stored.devices[1].device.last_seen, 61_000);
        assert!(validate_device("bad_id", "Name").is_err());
        assert!(validate_device("", "Name").is_err());
        assert!(validate_device(&"a".repeat(81), "Name").is_err());
        assert!(validate_device("a", "\n \t").is_err());
        assert_eq!(
            validate_device("A-1", &"中".repeat(90))
                .unwrap()
                .chars()
                .count(),
            80
        );
    }

    #[test]
    fn pairing_again_rotates_credentials_and_proofs_are_instance_bound() {
        let dir = TestDir::new();
        let store = DeviceStore::open(dir.0.join("one.json")).unwrap();
        let first = pair(&store, "a");
        let second = pair(&store, "a");
        assert!(store.authorize(&first.token).is_none());
        assert!(store.authorize(&second.token).is_some());
        let other = DeviceStore::open(dir.0.join("two.json")).unwrap();
        let manager = InviteManager::new(store.instance());
        let invite = manager.create(None).unwrap();
        let result = other.pair(
            manager.redeem_ticket(&invite.ticket, "a").unwrap(),
            "a",
            "Phone",
            DeviceKind::App,
        );
        assert!(matches!(
            result,
            Err(LanError {
                code: ErrorCode::InvalidInvite,
                ..
            })
        ));
    }

    #[test]
    fn failed_storage_does_not_change_authorization_or_emit_events() {
        let dir = TestDir::new();
        let path = dir.0.join("devices.json");
        let store = DeviceStore::open(&path).unwrap();
        let credential = pair(&store, "a");
        let mut events = store.subscribe();
        std::fs::rename(&path, dir.0.join("saved.json")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store.revoke("a").is_err());
        assert!(store.rename("a", "Changed").is_err());
        assert_eq!(store.authorize(&credential.token).unwrap().name, "Phone");
        assert!(events.try_recv().is_err());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }
}
