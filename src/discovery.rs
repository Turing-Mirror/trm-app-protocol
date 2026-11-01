use crate::{ApiError, ApiResult, Manifest, PROTOCOL};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installation {
    pub install_id: String,
    pub product_id: String,
    pub channel: String,
    pub executable: PathBuf,
    pub root: PathBuf,
    pub frontend: Option<PathBuf>,
    pub manifest: Manifest,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Running {
    pub install_id: String,
    pub protocol: u32,
    pub pid: u32,
    pub started_at: u128,
    pub endpoint: String,
    pub token: String,
}
pub fn registry_dir() -> PathBuf {
    if let Some(value) = std::env::var_os("TRM_REGISTRY_DIR") {
        return value.into();
    }
    #[cfg(windows)]
    {
        return PathBuf::from(std::env::var_os("APPDATA").expect("APPDATA is required"))
            .join("TuringMirror");
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/share")
                .into()
        }))
        .join("TuringMirror")
    }
}
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> ApiResult<()> {
    std::fs::create_dir_all(
        path.parent()
            .ok_or_else(|| ApiError::invalid("Missing parent directory"))?,
    )?;
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| ApiError::new("serialization", e))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    use std::io::Write;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)?;
    Ok(())
}
impl Installation {
    pub fn new(
        manifest: Manifest,
        executable: PathBuf,
        root: PathBuf,
        frontend: Option<PathBuf>,
    ) -> Self {
        let path = executable.to_string_lossy().to_string();
        let normalized = if cfg!(windows) {
            path.to_lowercase()
        } else {
            path
        };
        let identity = format!(
            "{}:{}:{}",
            manifest.product_id, manifest.channel, normalized
        );
        let install_id = hex::encode(Sha256::digest(identity.as_bytes()))[..24].to_owned();
        Self {
            install_id,
            product_id: manifest.product_id.clone(),
            channel: manifest.channel.clone(),
            executable,
            root,
            frontend,
            manifest,
        }
    }
    pub fn register(&self) -> ApiResult<()> {
        write_json(
            &registry_dir()
                .join("installed")
                .join(format!("{}.json", self.install_id)),
            self,
        )
    }
    pub fn running(&self) -> Option<Running> {
        let raw = std::fs::read(
            registry_dir()
                .join("apps")
                .join(format!("{}.json", self.install_id)),
        )
        .ok()?;
        let record: Running = serde_json::from_slice(&raw).ok()?;
        (record.install_id == self.install_id && record.protocol == PROTOCOL).then_some(record)
    }
}
pub fn installations() -> Vec<Installation> {
    let Ok(entries) = std::fs::read_dir(registry_dir().join("installed")) else {
        return Vec::new();
    };
    let mut values = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|v| v == "json"))
        .filter_map(|e| serde_json::from_slice::<Installation>(&std::fs::read(e.path()).ok()?).ok())
        .collect::<Vec<_>>();
    values.sort_by(|a, b| a.install_id.cmp(&b.install_id));
    values
}
