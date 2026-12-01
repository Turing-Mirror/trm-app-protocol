use super::LanError;
use serde::Serialize;
use std::{fs::OpenOptions, io::Write, path::Path};

/// Write beside the destination and rename only after all bytes are durable.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), LanError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(LanError::storage)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(LanError::storage)?;
    let temp = parent.join(format!(".trm-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).map_err(LanError::storage)?;
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(LanError::storage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::testing::TestDir;

    #[test]
    fn replacement_is_complete_and_failed_rename_removes_temp() {
        let dir = TestDir::new();
        let file = dir.0.join("store.json");
        write_json(&file, &vec![1, 2]).unwrap();
        write_json(&file, &vec![3]).unwrap();
        assert_eq!(
            serde_json::from_slice::<Vec<u8>>(&std::fs::read(&file).unwrap()).unwrap(),
            vec![3]
        );
        assert!(write_json(&dir.0, &vec![4]).is_err());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }
}
