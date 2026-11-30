//! Optional shared Microsoft 365 (`teams-cli`) session discovery and silent OAuth upgrade,
//! backed by `bitefoundry_auth::m365::{discover_shared_m365_token_file, discover_shared_m365_tokens}`.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use bitefoundry_auth::{
    discover_shared_m365_token_file, discover_shared_m365_tokens, M365AuthManager, MemoryTokenStore,
};

use crate::config::legacy_teams_config_dir;

use super::{
    jwt::{token_has_sharepoint_scopes, token_is_sharepoint_eligible_or_opaque},
    oauth::{m365_to_stored_tokens, stored_to_m365_tokens},
    sharepoint_app_spec,
    token_store::load_tokens_from_path,
    AuthManager, StoredTokens,
};

const LEGACY_TEAMS_KEYRING_SERVICE: &str = "teams-cli";

impl AuthManager {
    fn resolve_legacy_teams_config_dir(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(ref dir) = self.legacy_teams_dir_override {
            return Some(dir.clone());
        }
        #[cfg(test)]
        if self.token_path_override.is_some() && std::env::var_os("TEAMS_CONFIG_DIR").is_none() {
            // Keep isolated token-path tests from accidentally reading the user's real teams-cli dir.
            return None;
        }
        if self.ephemeral {
            return None;
        }
        legacy_teams_config_dir()
    }

    pub(super) fn resolve_shared_teams_token_file_path(&self) -> Option<PathBuf> {
        if !self.config.share_m365_auth {
            return None;
        }
        #[cfg(test)]
        if self.token_path_override.is_some()
            && self.legacy_teams_dir_override.is_none()
            && std::env::var_os("TEAMS_TOKEN_FILE").is_none()
            && std::env::var_os("TEAMS_CONFIG_DIR").is_none()
        {
            return None;
        }
        if self.ephemeral {
            #[cfg(test)]
            let allow_override = self.legacy_teams_dir_override.is_some();
            #[cfg(not(test))]
            let allow_override = false;
            if !allow_override {
                return None;
            }
        }
        let teams_dir = self.resolve_legacy_teams_config_dir().unwrap_or_default();
        discover_shared_m365_token_file(&teams_dir, Some("TEAMS_TOKEN_FILE"))
    }

    pub(super) fn load_shared_teams_token_file_if_eligible(&self) -> Option<StoredTokens> {
        if !self.config.share_m365_auth {
            return None;
        }
        let path = self.resolve_shared_teams_token_file_path()?;
        if !path.exists() {
            return None;
        }
        let tok = self.cached_shared_teams_token_file(&path).ok()?;
        if token_is_sharepoint_eligible_or_opaque(&tok.access_token) {
            Some(tok)
        } else {
            None
        }
    }

    pub(super) fn load_legacy_teams_stored_tokens(&self) -> Option<StoredTokens> {
        if !self.config.share_m365_auth {
            return None;
        }
        if self.ephemeral {
            #[cfg(test)]
            let allow_override = self.legacy_teams_dir_override.is_some();
            #[cfg(not(test))]
            let allow_override = false;
            if !allow_override {
                return None;
            }
        }
        #[cfg(test)]
        let skip_real_keyring = self.ephemeral
            || self.token_path_override.is_some()
            || self.legacy_teams_dir_override.is_some();
        #[cfg(not(test))]
        let skip_real_keyring = self.ephemeral;

        let teams_dir = self.resolve_legacy_teams_config_dir();
        let fallback_path = teams_dir
            .as_ref()
            .map(|d| d.join("credentials.json"))
            .unwrap_or_default();

        if skip_real_keyring {
            return teams_dir.and_then(|dir| {
                load_tokens_from_path(&dir.join("credentials.json"))
                    .ok()
                    .flatten()
            });
        }

        let discovered = discover_shared_m365_tokens(LEGACY_TEAMS_KEYRING_SERVICE, &fallback_path)
            .ok()
            .flatten()?;
        Some(m365_to_stored_tokens(
            discovered,
            "shared_teams_session",
            None,
        ))
    }

    pub(super) async fn upgrade_shared_teams_session(
        &self,
        teams_tok: &StoredTokens,
    ) -> Result<StoredTokens> {
        let _refresh_guard = self.refresh_mutex.lock().await;

        if let Some(ref mem) = *self.tokens.read().await {
            if !mem.is_expired_soon(30) && token_has_sharepoint_scopes(&mem.access_token) {
                return Ok(mem.clone());
            }
        }
        if let Ok(Some(disk)) = self.load_from_configured_source() {
            if !disk.is_expired_soon(10) {
                let mut guard = self.tokens.write().await;
                *guard = Some(disk.clone());
                return Ok(disk);
            }
        }

        let has_rt = teams_tok
            .refresh_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !has_rt {
            return Err(anyhow!(
                "Shared Microsoft 365 session has no refresh token. Run 'sharepoint login'."
            ));
        }

        let spec = sharepoint_app_spec(&self.config);
        let mem_store = Arc::new(MemoryTokenStore::with_value(stored_to_m365_tokens(
            teams_tok,
        )));
        let upgrader = M365AuthManager::with_store(spec, mem_store)?
            .with_auth_base_url(&self.config.auth_base_url);
        let refreshed = upgrader.refresh_tokens(None).await.map_err(|err| {
            anyhow!(
                "Shared Microsoft 365 session could not acquire SharePoint/OneDrive scopes ({err}). Run 'sharepoint login' to consent SharePoint/OneDrive permissions."
            )
        })?;

        let updated = m365_to_stored_tokens(refreshed, "shared_teams_session", Some(teams_tok));
        let mut guard = self.tokens.write().await;
        self.persist_tokens(&updated)?;
        *guard = Some(updated.clone());
        Ok(updated)
    }
}
