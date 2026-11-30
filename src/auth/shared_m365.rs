//! Optional shared Microsoft 365 (`teams-cli`) session discovery and silent OAuth upgrade.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use serde::Deserialize;

use crate::config::{expand_tilde, legacy_teams_config_dir};

use super::{
    jwt::{parse_jwt_claims, token_has_sharepoint_scopes, token_is_sharepoint_eligible_or_opaque},
    token_store::{
        load_tokens_from_path, read_keyring_tokens, should_use_keyring,
        LEGACY_TEAMS_KEYRING_SERVICE,
    },
    AuthManager, StoredTokens,
};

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
        // With sharing switched off there is no shared file to find. Checked here, not at
        // the callers, so every path that asks for the file honours the setting.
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
        if let Ok(val) = std::env::var("TEAMS_TOKEN_FILE") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(expand_tilde(trimmed));
            }
        }
        let teams_dir = self.resolve_legacy_teams_config_dir()?;
        let cfg_path = teams_dir.join("config.toml");
        let raw = std::fs::read_to_string(&cfg_path).ok()?;
        #[derive(Deserialize)]
        struct LegacyTeamsCfg {
            #[serde(default)]
            token_file: String,
        }
        let parsed: LegacyTeamsCfg = toml::from_str(&raw).ok()?;
        let trimmed = parsed.token_file.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(expand_tilde(trimmed))
        }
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

        let keyring_tok = if !skip_real_keyring && should_use_keyring() {
            read_keyring_tokens(LEGACY_TEAMS_KEYRING_SERVICE)
        } else {
            None
        };

        let file_tok = self.resolve_legacy_teams_config_dir().and_then(|dir| {
            load_tokens_from_path(&dir.join("credentials.json"))
                .ok()
                .flatten()
        });

        match (keyring_tok, file_tok) {
            (Some(kr), Some(fl)) => {
                if fl.expires_at > kr.expires_at {
                    Some(fl)
                } else {
                    Some(kr)
                }
            }
            (Some(kr), None) => Some(kr),
            (None, Some(fl)) => Some(fl),
            (None, None) => None,
        }
    }

    pub(super) async fn upgrade_shared_teams_session(
        &self,
        teams_tok: &StoredTokens,
    ) -> Result<StoredTokens> {
        let _refresh_guard = self.refresh_mutex.lock().await;

        // Re-check in case another concurrent task already cached a SharePoint token.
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

        let rt = teams_tok
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "Shared Microsoft 365 session has no refresh token. Run 'sharepoint login'."
                )
            })?;

        let token_url = self.token_endpoint(&teams_tok.tenant_id);
        let scope = self.effective_scopes_string();
        let params = [
            ("client_id", teams_tok.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", rt),
            ("scope", scope.as_str()),
        ];

        let token_resp = self
            .post_token_form(&token_url, &params)
            .await
            .map_err(|err| {
                anyhow!(
                    "Shared Microsoft 365 session could not acquire SharePoint/OneDrive scopes ({err}). Run 'sharepoint login' to consent SharePoint/OneDrive permissions."
                )
            })?;

        let expires_in = token_resp.expires_in.unwrap_or(3600).max(60);
        let claims = parse_jwt_claims(&token_resp.access_token).unwrap_or_default();
        let updated = StoredTokens {
            access_token: token_resp.access_token,
            refresh_token: token_resp
                .refresh_token
                .or_else(|| teams_tok.refresh_token.clone()),
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            client_id: teams_tok.client_id.clone(),
            tenant_id: teams_tok.tenant_id.clone(),
            user_id: teams_tok.user_id.clone().or(claims.user_id),
            user_display_name: teams_tok
                .user_display_name
                .clone()
                .or(claims.user_display_name),
            user_email: teams_tok.user_email.clone().or(claims.user_email),
            auth_mode: "shared_teams_session".to_string(),
        };

        let mut guard = self.tokens.write().await;
        self.persist_tokens(&updated)?;
        *guard = Some(updated.clone());
        Ok(updated)
    }
}
