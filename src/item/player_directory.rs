//! Human-readable Player folders with stable UUID lookup and legacy backups.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
pub struct PlayerDirectories {
    root: PathBuf,
    cache: Mutex<BTreeMap<String, String>>,
}
impl PlayerDirectories {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            cache: Mutex::new(BTreeMap::new()),
        }
    }
    fn index(&self, key: &str) -> Result<PathBuf> {
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            bail!("invalid Player directory UUID");
        }
        Ok(self.root.join("index").join(format!("{key}.json")))
    }
    fn folder(&self, key: &str) -> Result<Option<String>> {
        let path = self.index(key)?;
        if let Some(folder) = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("Player path registry poisoned"))?
            .get(key)
        {
            return Ok(Some(folder.clone()));
        }
        let bytes = match fs::read(&path) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if bytes.len() > 1024 {
            bail!("oversized Player directory index");
        }
        let folder: String = serde_json::from_slice(&bytes)?;
        if !folder.ends_with(&format!("+{key}"))
            || !folder
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'_'))
        {
            bail!("invalid Player directory index");
        }
        self.cache
            .lock()
            .map_err(|_| anyhow::anyhow!("Player path registry poisoned"))?
            .insert(key.into(), folder.clone());
        Ok(Some(folder))
    }
    pub fn inventory_path(&self, key: &str) -> Result<PathBuf> {
        Ok(match self.folder(key)? {
            Some(folder) => self.root.join(folder).join("inventory.json"),
            None => self.root.join(format!("{key}.inventory.json")),
        })
    }
    pub fn bind(&self, key: &str, nickname: &str, legacy: Option<&Value>) -> Result<PathBuf> {
        let index = self.index(key)?;
        let existing = self.folder(key)?;
        let folder = existing
            .clone()
            .unwrap_or_else(|| format!("{}+{key}", safe_name(nickname)));
        let path = self.root.join(&folder);
        fs::create_dir_all(&path)?;
        let inventory = path.join("inventory.json");
        // Publish migrated data before its index. An interruption leaves the
        // untouched legacy file readable rather than pointing to missing data.
        if existing.is_none() && !inventory.exists() {
            if let Some(value) = legacy {
                atomic(&inventory, value)?;
            }
        }
        let identity = json!({"uuid":key,"nickname":nickname});
        let identity_path = path.join("player.json");
        let unchanged = fs::read(&identity_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .is_some_and(|v| v == identity);
        if !unchanged {
            atomic(&identity_path, &identity)?;
        }
        if existing.is_none() {
            atomic(&index, &folder)?;
        }
        self.cache
            .lock()
            .map_err(|_| anyhow::anyhow!("Player path registry poisoned"))?
            .insert(key.into(), folder);
        Ok(inventory)
    }
    pub fn unload(&self, key: &str) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(key);
        }
    }
}
fn atomic<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    crate::world::w2::repository::write_json_atomic(path, value, 16 * 1024 * 1024)
        .with_context(|| format!("persist Player directory {}", path.display()))
}
fn safe_name(name: &str) -> String {
    let value = name
        .chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let value = value.trim_matches('_');
    if value.is_empty() {
        "player".into()
    } else {
        value.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!(
            "flux-player-path-{}-{}",
            crate::runtime::process_id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }
    #[test]
    fn rename_reuses_uuid_directory_and_legacy_data_is_published_before_index() {
        let dir = temp();
        let folders = PlayerDirectories::new(dir.clone());
        let data = json!({"health":37,"inventory":["test"]});
        let path = folders
            .bind("00112233445566778899aabbccddeeff", "Alice", Some(&data))
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap(),
            data
        );
        drop(folders);
        let folders = PlayerDirectories::new(dir.clone());
        assert_eq!(
            folders
                .inventory_path("00112233445566778899aabbccddeeff")
                .unwrap(),
            path
        );
        assert_eq!(
            folders
                .bind(
                    "00112233445566778899aabbccddeeff",
                    "Bob",
                    Some(&json!({"wrong":true}))
                )
                .unwrap(),
            path
        );
        let identity: Value =
            serde_json::from_slice(&fs::read(path.parent().unwrap().join("player.json")).unwrap())
                .unwrap();
        assert_eq!(identity["nickname"], "Bob");
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
            data
        );
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn player_names_cannot_escape_storage_or_overwrite_other_uuids() {
        let dir = temp();
        let folders = PlayerDirectories::new(dir.clone());
        let a = folders
            .bind("00112233445566778899aabbccddeeff", "../../Alice", None)
            .unwrap();
        let b = folders
            .bind("10112233445566778899aabbccddeeff", "../../Alice", None)
            .unwrap();
        assert!(a.starts_with(&dir));
        assert_ne!(a, b);
        assert_eq!(a.parent().unwrap().parent().unwrap(), dir);
        assert!(folders.inventory_path("../escape").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
