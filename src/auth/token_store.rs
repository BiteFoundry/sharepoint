//! OS keyring persistence (`bitefoundry_auth::KeyringTokenStore`) with atomic `0600` file fallback.

use std::path::Path;

use anyhow::{Context, Result};
#[cfg(test)]
use bitefoundry_auth::store::write_atomic_0600;
use bitefoundry_auth::store::{KeyringStoreConfig, KeyringTokenStore, TokenStore};

use crate::config::credential_fallback_path;

use super::StoredTokens;

const KEYRING_SERVICE: &str = "sharepoint-cli";
const DISABLE_KEYRING_ENV: &str = "SHAREPOINT_DISABLE_KEYRING";

fn sharepoint_store() -> KeyringTokenStore<StoredTokens> {
    KeyringTokenStore::new(
        KeyringStoreConfig::new(KEYRING_SERVICE, credential_fallback_path())
            .with_disable_keyring_env(DISABLE_KEYRING_ENV),
    )
}

pub fn load_stored_tokens() -> Result<Option<StoredTokens>> {
    sharepoint_store().load_preferring(|kr, fl| fl.expires_at > kr.expires_at)
}

pub fn save_stored_tokens(tokens: &StoredTokens) -> Result<()> {
    let _ = sharepoint_store().save_mirrored(tokens)?;
    Ok(())
}

pub fn delete_stored_tokens() -> Result<()> {
    sharepoint_store().clear()
}

pub(crate) fn load_tokens_from_path(path: &Path) -> Result<Option<StoredTokens>> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read credential file: {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let parsed: StoredTokens = serde_json::from_str(&raw)
        .with_context(|| format!("Failed to parse credential file: {}", path.display()))?;
    Ok(Some(parsed))
}

#[cfg(test)]
pub(crate) fn save_tokens_to_path(tokens: &StoredTokens, path: &Path) -> Result<()> {
    let json = serde_json::to_vec_pretty(tokens)?;
    write_atomic_0600(path, &json)
}

#[cfg(test)]
pub(crate) fn delete_tokens_at_path(path: &Path) -> Result<()> {
    if path.exists() {
        std::fs::remove_file(path)
            .with_context(|| format!("Failed to delete credential file: {}", path.display()))?;
    }
    Ok(())
}
