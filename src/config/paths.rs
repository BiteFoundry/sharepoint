use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use bitefoundry_runtime::write_atomic_config;

use super::{expand_tilde, first_non_empty_env, APP_DIR_NAME, LEGACY_TEAMS_APP_DIR_NAME};

pub fn config_dir() -> PathBuf {
    if let Some(override_dir) =
        first_non_empty_env(&["SHAREPOINT_CONFIG_DIR", "ONEDRIVE_CONFIG_DIR"])
    {
        return expand_tilde(&override_dir);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

pub fn data_dir() -> PathBuf {
    if let Some(override_dir) = first_non_empty_env(&["SHAREPOINT_DATA_DIR", "ONEDRIVE_DATA_DIR"]) {
        return expand_tilde(&override_dir);
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

/// Returns the legacy `teams-cli` config directory so `auth.rs` can inspect
/// `teams-cli/config.toml` and `teams-cli/credentials.json` read-only when `share_m365_auth` is enabled.
pub fn legacy_teams_config_dir() -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("TEAMS_CONFIG_DIR") {
        if !override_dir.trim().is_empty() {
            return Some(expand_tilde(override_dir.trim()));
        }
    }
    dirs::config_dir().map(|dir| dir.join(LEGACY_TEAMS_APP_DIR_NAME))
}

pub fn config_file_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Sets `updates` in the config file at `path` and leaves every other key as it is,
/// whether this version knows the key or not.
///
/// Nothing but the given keys is written, so a value that came from an environment
/// variable for this run never ends up in the file. A missing file is created with just
/// these keys. A file that exists but does not parse is left untouched and reported.
pub fn persist_keys(path: &Path, updates: &[(&str, toml::Value)]) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let mut table = match fs::read_to_string(path) {
        Ok(raw) => toml::from_str::<toml::Table>(&raw).with_context(|| {
            format!(
                "Config file {} does not parse; fix or remove it before settings can be saved",
                path.display()
            )
        })?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("Failed to read config file: {}", path.display()))
        }
    };
    for (key, value) in updates {
        table.insert((*key).to_string(), value.clone());
    }
    let raw = toml::to_string_pretty(&table).context("Failed to serialize config")?;
    write_atomic_config(path, raw.as_bytes())
        .with_context(|| format!("Failed to save config: {}", path.display()))
}

/// [`persist_keys`] on the user's config file.
pub fn persist_config_keys(updates: &[(&str, toml::Value)]) -> Result<()> {
    #[cfg(test)]
    if std::env::var_os("SHAREPOINT_CONFIG_DIR").is_none()
        && std::env::var_os("ONEDRIVE_CONFIG_DIR").is_none()
    {
        return Ok(());
    }
    persist_keys(&config_file_path(), updates)
}

pub fn credential_fallback_path() -> PathBuf {
    config_dir().join("credentials.json")
}

pub fn db_path(user_id: Option<&str>) -> PathBuf {
    let bucket = user_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or("default");
    let sanitized: String = bucket
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    data_dir().join(sanitized).join("cache.db")
}

pub fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("sharepoint")
}

pub fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory: {}", parent.display()))?;
    }
    Ok(())
}

/// Canonicalizes the deepest existing ancestor of `path` and re-appends any
/// non-existent tail components, falling back to `std::path::absolute`.
pub fn canonicalize_existing_ancestor(path: &Path) -> PathBuf {
    let base = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    let mut cur = base.as_path();
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    loop {
        if let Ok(canon) = fs::canonicalize(cur) {
            let mut out = canon;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = cur.file_name() else {
            break;
        };
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        tail.push(name);
        cur = parent;
    }
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}
