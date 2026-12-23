//! Persistence for Roon extension pairing credentials in dsdamp's config directory.
//!
//! Stores a mapping from Roon Core ID to pairing token as JSON with owner-only permissions
//! (`0o600` on Unix) written atomically via temp file + rename. Never logs token values.

use crate::error::{Error, Result};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Largest config file read from disk.
const MAX_STORE_BYTES: u64 = 64 * 1024;

/// Saved Roon Core pairing tokens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenStore {
    /// Most recently paired Core ID.
    pub paired_core_id: Option<String>,
    /// Tokens keyed by `core_id`.
    pub tokens: BTreeMap<String, String>,
}

/// Returns the default path for Roon pairing state in dsdamp's config directory.
pub fn default_config_path() -> Option<PathBuf> {
    dsdamp_engine::config::config_dir().map(|dir| dir.join("roon.json"))
}

impl TokenStore {
    /// Loads saved pairing credentials from `path`. Missing files yield an empty store.
    pub fn load(path: &Path) -> Result<TokenStore> {
        let file = match fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(TokenStore::default()),
            Err(e) => return Err(Error::Io(e)),
        };
        let mut buf = Vec::new();
        file.take(MAX_STORE_BYTES + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_STORE_BYTES {
            return Err(Error::Protocol("Roon pairing store exceeds size limit".to_owned()));
        }
        let val: serde_json::Value = serde_json::from_slice(&buf)
            .map_err(|e| Error::Protocol(format!("malformed Roon pairing store: {e}")))?;
        let paired_core_id = val.get("paired_core_id").and_then(serde_json::Value::as_str).map(str::to_owned);
        let mut tokens = BTreeMap::new();
        if let Some(map) = val.get("tokens").and_then(serde_json::Value::as_object) {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    tokens.insert(k.clone(), s.to_owned());
                }
            }
        }
        Ok(TokenStore { paired_core_id, tokens })
    }

    /// Saves pairing credentials atomically to `path` with mode `0o600` on Unix.
    pub fn save(&self, path: &Path) -> Result<()> {
        let payload = serde_json::json!({
            "paired_core_id": self.paired_core_id,
            "tokens": self.tokens,
        });
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| Error::Protocol(format!("JSON encode pairing store: {e}")))?;
        dsdamp_engine::config::write_private(path, &bytes)?;
        Ok(())
    }

    /// Looks up the saved token for `core_id`.
    pub fn token(&self, core_id: &str) -> Option<&str> {
        self.tokens.get(core_id).map(String::as_str)
    }

    /// Records `token` for `core_id` and marks it as the paired Core.
    pub fn set_token(&mut self, core_id: impl Into<String>, token: impl Into<String>) {
        let id = core_id.into();
        self.paired_core_id = Some(id.clone());
        self.tokens.insert(id, token.into());
    }

    /// Removes any saved token for `core_id`.
    pub fn remove_token(&mut self, core_id: &str) {
        self.tokens.remove(core_id);
        if self.paired_core_id.as_deref() == Some(core_id) {
            self.paired_core_id = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::random_u64;

    #[test]
    fn load_save_roundtrip_and_missing() {
        let dir = std::env::temp_dir().join(format!("dsdamp-roon-store-{}", random_u64()));
        let path = dir.join("roon.json");
        assert_eq!(TokenStore::load(&path).unwrap(), TokenStore::default());

        let mut store = TokenStore::default();
        store.set_token("core-a", "tok-1");
        store.save(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let loaded = TokenStore::load(&path).unwrap();
        assert_eq!(loaded, store);
        assert_eq!(loaded.token("core-a"), Some("tok-1"));
        store.remove_token("core-a");
        assert!(store.token("core-a").is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
