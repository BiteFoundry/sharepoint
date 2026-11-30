//! OS keyring persistence (`keyring`) with atomic `0600` file fallback (`credentials.json`).

use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(target_os = "linux")]
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config::{credential_fallback_path, write_atomic_0600};

use super::{is_truthy_env, StoredTokens};

const KEYRING_SERVICE: &str = "sharepoint-cli";
pub(super) const LEGACY_TEAMS_KEYRING_SERVICE: &str = "teams-cli";
const KEYRING_USER: &str = "default";
#[cfg(target_os = "linux")]
const LINUX_KEYRING_TIMEOUT: Duration = Duration::from_millis(800);

/// Set when D-Bus Secret Service / keyring fails or times out so subsequent
/// calls in the same process immediately fall back to `credentials.json`.
static KEYRING_RUNTIME_FAILED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
const WINDOWS_CRED_MAX_BYTES: usize = 2500;

pub(super) fn read_keyring_tokens(service: &str) -> Option<StoredTokens> {
    #[cfg(target_os = "linux")]
    {
        let service_owned = service.to_string();
        if let Some(Ok(secret_json)) = run_linux_keyring_op(move || {
            let entry = keyring::Entry::new(&service_owned, KEYRING_USER)?;
            entry.get_password()
        }) {
            if !secret_json.trim().is_empty() {
                if let Ok(parsed) = serde_json::from_str::<StoredTokens>(&secret_json) {
                    return Some(parsed);
                }
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(entry) = keyring::Entry::new(service, KEYRING_USER) {
            if let Ok(secret_json) = entry.get_password() {
                if !secret_json.trim().is_empty() {
                    if let Ok(parsed) = serde_json::from_str::<StoredTokens>(&secret_json) {
                        return Some(parsed);
                    }
                }
            }
        }
        None
    }
}

pub fn load_stored_tokens() -> Result<Option<StoredTokens>> {
    let keyring_tok = if should_use_keyring() {
        read_keyring_tokens(KEYRING_SERVICE)
    } else {
        None
    };
    let file_tok = load_tokens_from_path(&credential_fallback_path())?;
    match (keyring_tok, file_tok) {
        (Some(kr), Some(fl)) => {
            if fl.expires_at > kr.expires_at {
                Ok(Some(fl))
            } else {
                Ok(Some(kr))
            }
        }
        (Some(kr), None) => Ok(Some(kr)),
        (None, Some(fl)) => Ok(Some(fl)),
        (None, None) => Ok(None),
    }
}

pub fn save_stored_tokens(tokens: &StoredTokens) -> Result<()> {
    let fallback = credential_fallback_path();
    if !should_use_keyring() {
        return save_tokens_to_path(tokens, &fallback);
    }

    let json = serde_json::to_string_pretty(tokens)?;
    #[cfg(target_os = "linux")]
    {
        let json_for_keyring = json;
        if let Some(Ok(())) = run_linux_keyring_op(move || {
            let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?;
            entry.set_password(&json_for_keyring)
        }) {
            let _ = save_tokens_to_path(tokens, &fallback);
            return Ok(());
        }
        save_tokens_to_path(tokens, &fallback)
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "windows")]
        if json.len() > WINDOWS_CRED_MAX_BYTES {
            return save_tokens_to_path(tokens, &fallback);
        }
        match keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            Ok(entry) => {
                if entry.set_password(&json).is_ok() {
                    let _ = save_tokens_to_path(tokens, &fallback);
                    return Ok(());
                }
                let _ = entry.delete_credential();
                save_tokens_to_path(tokens, &fallback)
            }
            Err(_) => save_tokens_to_path(tokens, &fallback),
        }
    }
}

pub fn delete_stored_tokens() -> Result<()> {
    if should_use_keyring() {
        #[cfg(target_os = "linux")]
        {
            let _ = run_linux_keyring_op(|| {
                let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?;
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(e) => Err(e),
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
                let _ = entry.delete_credential();
            }
        }
    }
    delete_tokens_at_path(&credential_fallback_path())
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

pub(crate) fn save_tokens_to_path(tokens: &StoredTokens, path: &Path) -> Result<()> {
    let json = serde_json::to_vec_pretty(tokens)?;
    write_atomic_0600(path, &json)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub(crate) fn delete_tokens_at_path(path: &Path) -> Result<()> {
    if path.exists() {
        std::fs::remove_file(path)
            .with_context(|| format!("Failed to delete credential file: {}", path.display()))?;
    }
    Ok(())
}

fn keyring_disabled() -> bool {
    is_truthy_env(std::env::var("SHAREPOINT_DISABLE_KEYRING").ok().as_deref())
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn linux_secret_service_likely_available_with<F>(
    dbus_addr: Option<&str>,
    runtime_failed: bool,
    path_exists: F,
) -> bool
where
    F: Fn(&Path) -> bool,
{
    if runtime_failed {
        return false;
    }
    let Some(raw) = dbus_addr.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };

    for segment in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(params) = segment.strip_prefix("unix:") {
            let mut socket_path: Option<&str> = None;
            for kv in params.split(',') {
                if let Some(p) = kv.trim().strip_prefix("path=") {
                    socket_path = Some(p.trim());
                    break;
                }
            }
            match socket_path {
                Some(p) if !p.is_empty() && path_exists(Path::new(p)) => return true,
                Some(_) => continue,
                None => return true,
            }
        } else {
            return true;
        }
    }

    false
}

#[cfg(target_os = "linux")]
fn linux_secret_service_likely_available() -> bool {
    let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    linux_secret_service_likely_available_with(
        addr.as_deref(),
        KEYRING_RUNTIME_FAILED.load(Ordering::Relaxed),
        |p| p.exists(),
    )
}

pub(super) fn should_use_keyring() -> bool {
    if keyring_disabled() || KEYRING_RUNTIME_FAILED.load(Ordering::Relaxed) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if !linux_secret_service_likely_available() {
            return false;
        }
    }
    true
}

#[cfg(target_os = "linux")]
fn run_linux_keyring_op<T, F>(op: F) -> Option<std::result::Result<T, keyring::Error>>
where
    T: Send + 'static,
    F: FnOnce() -> std::result::Result<T, keyring::Error> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("sharepoint-keyring".to_string())
        .spawn(move || {
            let _ = tx.send(op());
        })
        .is_err()
    {
        KEYRING_RUNTIME_FAILED.store(true, Ordering::Relaxed);
        return None;
    }

    match rx.recv_timeout(LINUX_KEYRING_TIMEOUT) {
        Ok(Ok(val)) => Some(Ok(val)),
        Ok(Err(err)) => {
            if !matches!(err, keyring::Error::NoEntry) {
                KEYRING_RUNTIME_FAILED.store(true, Ordering::Relaxed);
            }
            Some(Err(err))
        }
        Err(_) => {
            KEYRING_RUNTIME_FAILED.store(true, Ordering::Relaxed);
            None
        }
    }
}
