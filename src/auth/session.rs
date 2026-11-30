//! Active session resolution, automatic refresh orchestration, and 401 single-flight retry.

use std::sync::atomic::Ordering;

use anyhow::{anyhow, bail, Result};

use super::{
    env_client_secret,
    external::EXPIRY_SOON_WARNED,
    format_local_exp,
    jwt::{parse_jwt_claims, token_has_sharepoint_scopes, token_is_sharepoint_eligible_or_opaque},
    AuthManager, StoredTokens,
};

impl AuthManager {
    async fn resolve_current_tokens_raw(&self) -> Option<StoredTokens> {
        let mem_tok = self.tokens.read().await.clone();
        let env_tok = self.cached_env_access_token();
        let file_tok = self
            .config
            .resolved_token_file()
            .and_then(|path| self.cached_external_token_file(&path).ok());

        if let Some(ref mem) = mem_tok {
            if mem.auth_mode == "refresh_cmd" {
                let newer_than_env = match env_tok.as_ref() {
                    None => true,
                    Some(env) => {
                        mem.expires_at > env.expires_at
                            || (mem.expires_at == env.expires_at
                                && mem.access_token != env.access_token)
                    }
                };
                let newer_than_file = match file_tok.as_ref() {
                    None => true,
                    Some(file) => {
                        mem.expires_at > file.expires_at
                            || (mem.expires_at == file.expires_at
                                && mem.access_token != file.access_token)
                    }
                };
                if newer_than_env && newer_than_file {
                    return Some(mem.clone());
                }
            }
        }

        if let Some(env) = env_tok {
            return Some(env);
        }
        if let Some(file) = file_tok {
            return Some(file);
        }
        if mem_tok.is_some() {
            return mem_tok;
        }
        if let Ok(Some(disk)) = self.load_from_configured_source() {
            return Some(disk);
        }
        if let Some(shared_file) = self.load_shared_teams_token_file_if_eligible() {
            return Some(shared_file);
        }
        if let Some(mut teams_tok) = self.load_legacy_teams_stored_tokens() {
            if !teams_tok.is_expired_soon(0) && token_has_sharepoint_scopes(&teams_tok.access_token)
            {
                teams_tok.auth_mode = "shared_teams_session".to_string();
                return Some(teams_tok);
            }
        }
        None
    }

    pub async fn current_tokens(&self) -> Option<StoredTokens> {
        if let Some(tok) = self.resolve_current_tokens_raw().await {
            return Some(tok);
        }
        if self.has_refresh_cmd() {
            return self.run_external_refresh_cmd(None, true).await.ok();
        }
        None
    }

    /// Returns a valid Bearer access token, hot-reloading external `credentials.json` / `token_file` updates,
    /// running `SHAREPOINT_TOKEN_REFRESH_CMD`, refreshing via OAuth `refresh_token`, or bootstrapping from
    /// shared `teams-cli` M365 tokens when `config.share_m365_auth` is enabled.
    pub async fn valid_access_token(&self) -> Result<String> {
        let has_refresh_cmd = self.has_refresh_cmd();

        if let Some(tok) = self.resolve_current_tokens_raw().await {
            let is_external = matches!(
                tok.auth_mode.as_str(),
                "env_token" | "token_file" | "refresh_cmd" | "shared_teams_token_file"
            );
            if is_external {
                if has_refresh_cmd && tok.auth_mode != "shared_teams_token_file" {
                    let skew_secs = self.external_refresh_skew_secs();
                    if !tok.is_expired_soon(skew_secs) {
                        return Ok(tok.access_token);
                    }
                    let refreshed = self.run_external_refresh_cmd(Some(&tok), true).await?;
                    return Ok(refreshed.access_token);
                }

                if tok.is_expired_soon(0) {
                    if tok.auth_mode == "shared_teams_token_file" {
                        bail!(
                            "Shared Teams token expired (exp: {}, auth_mode={}) — refresh your Teams token or run 'sharepoint login'.",
                            format_local_exp(tok.expires_at),
                            tok.auth_mode
                        );
                    }
                    bail!(
                        "Token expired (exp: {}, auth_mode={}) — refresh your token and retry. (Auto-refresh supported via SHAREPOINT_TOKEN_FILE + SHAREPOINT_TOKEN_REFRESH_CMD)",
                        format_local_exp(tok.expires_at),
                        tok.auth_mode
                    );
                }
                if tok.is_expired_soon(300) && !EXPIRY_SOON_WARNED.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "Warning: token expiring soon (exp: {}) — refresh recommended.",
                        format_local_exp(tok.expires_at)
                    );
                }
                return Ok(tok.access_token);
            }

            if tok.auth_mode == "shared_teams_session" {
                if !tok.is_expired_soon(90) && token_has_sharepoint_scopes(&tok.access_token) {
                    return Ok(tok.access_token);
                }
                if self.can_refresh_token(&tok) {
                    let upgraded = self.upgrade_shared_teams_session(&tok).await?;
                    return Ok(upgraded.access_token);
                }
                if !tok.is_expired_soon(0) && token_has_sharepoint_scopes(&tok.access_token) {
                    return Ok(tok.access_token);
                }
                bail!("Shared Microsoft 365 session expired. Run 'sharepoint login' first.");
            }

            if !tok.is_expired_soon(90) {
                return Ok(tok.access_token);
            }
            if has_refresh_cmd {
                let refreshed = self.run_external_refresh_cmd(Some(&tok), true).await?;
                return Ok(refreshed.access_token);
            }
            if let Some(reloaded) = self
                .try_hot_reload_from_disk(&tok.access_token, tok.expires_at)
                .await
            {
                if !reloaded.is_expired_soon(30) {
                    return Ok(reloaded.access_token);
                }
            }
            if self.can_refresh_token(&tok) {
                // Ensure `self.tokens` holds `tok` before refreshing (e.g. if loaded from disk).
                {
                    let mut guard = self.tokens.write().await;
                    if guard.is_none() {
                        *guard = Some(tok.clone());
                    }
                }
                let refreshed = self.refresh_oauth_serialized(None, Some(90)).await?;
                return Ok(refreshed.access_token);
            }
            return Ok(tok.access_token);
        }

        if has_refresh_cmd {
            let refreshed = self.run_external_refresh_cmd(None, true).await?;
            return Ok(refreshed.access_token);
        }

        if let Some(token_path) = self.config.resolved_token_file() {
            let tok = self.cached_external_token_file(&token_path)?;
            if tok.is_expired_soon(0) {
                bail!(
                    "Token expired (exp: {}, auth_mode={}) — refresh your token and retry. (Auto-refresh supported via SHAREPOINT_TOKEN_FILE + SHAREPOINT_TOKEN_REFRESH_CMD)",
                    format_local_exp(tok.expires_at),
                    tok.auth_mode
                );
            }
            return Ok(tok.access_token);
        }

        if let Ok(Some(reloaded)) = self.load_from_configured_source() {
            let mut guard = self.tokens.write().await;
            *guard = Some(reloaded.clone());
            return Ok(reloaded.access_token);
        }

        // Shared M365 fallback: check teams-cli StoredTokens even if its access token is expired
        // or lacks SharePoint/OneDrive scopes, as long as it has a refresh_token we can silently exchange.
        if self.config.share_m365_auth {
            if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
                if !teams_tok.is_expired_soon(90)
                    && token_has_sharepoint_scopes(&teams_tok.access_token)
                {
                    return Ok(teams_tok.access_token);
                }
                if teams_tok
                    .refresh_token
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
                {
                    let upgraded = self.upgrade_shared_teams_session(&teams_tok).await?;
                    return Ok(upgraded.access_token);
                }
            }
        }

        bail!("Not logged in. Run 'sharepoint login' first.")
    }

    pub async fn refresh_now(&self) -> Result<StoredTokens> {
        if self.has_refresh_cmd() {
            let current = self.resolve_current_tokens_raw().await;
            return self.run_external_refresh_cmd(current.as_ref(), true).await;
        }
        if self.cached_env_access_token().is_some() {
            bail!("SHAREPOINT_ACCESS_TOKEN environment variable token cannot be auto-refreshed (SHAREPOINT_TOKEN_REFRESH_CMD is not set).");
        }
        if let Some(path) = self.config.resolved_token_file() {
            return self.cached_external_token_file(&path);
        }
        if let Some(shared_path) = self.resolve_shared_teams_token_file_path() {
            if shared_path.exists() && self.tokens.read().await.is_none() {
                return self.cached_shared_teams_token_file(&shared_path);
            }
        }
        if self.tokens.read().await.is_none() && self.config.share_m365_auth {
            if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
                if self.can_refresh_token(&teams_tok) {
                    return self.upgrade_shared_teams_session(&teams_tok).await;
                }
            }
        }
        self.refresh_oauth_serialized(None, None).await
    }

    /// Refreshes or hot-reloads the token only if it still matches `failed_access_token` (prevents thundering herd on 401).
    pub(crate) async fn refresh_for_failed_token(
        &self,
        failed_access_token: &str,
    ) -> Result<StoredTokens> {
        if self.has_refresh_cmd() {
            let current = self.resolve_current_tokens_raw().await;
            if let Some(ref cur) = current {
                if cur.access_token != failed_access_token && !cur.is_expired_soon(30) {
                    return Ok(cur.clone());
                }
            }
            let refreshed = self
                .run_external_refresh_cmd(current.as_ref(), false)
                .await?;
            if refreshed.access_token == failed_access_token {
                bail!("External token refresh returned the same rejected token.");
            }
            return Ok(refreshed);
        }
        if self.cached_env_access_token().is_some() {
            bail!("SHAREPOINT_ACCESS_TOKEN environment variable token cannot be auto-refreshed.");
        }
        if let Some(path) = self.config.resolved_token_file() {
            if let Ok(disk_tok) = self.cached_external_token_file(&path) {
                if disk_tok.access_token != failed_access_token && !disk_tok.is_expired_soon(0) {
                    return Ok(disk_tok);
                }
            }
            bail!("External token file is expired or was rejected. Refresh your token or set SHAREPOINT_TOKEN_REFRESH_CMD.");
        }
        if self.tokens.read().await.is_none() {
            if let Some(shared_path) = self.resolve_shared_teams_token_file_path() {
                if shared_path.exists() {
                    if let Ok(disk_tok) = self.cached_shared_teams_token_file(&shared_path) {
                        if disk_tok.access_token != failed_access_token
                            && !disk_tok.is_expired_soon(0)
                            && token_is_sharepoint_eligible_or_opaque(&disk_tok.access_token)
                        {
                            return Ok(disk_tok);
                        }
                    }
                    bail!("Shared Teams token file was rejected or expired. Refresh your Teams token or run 'sharepoint login'.");
                }
            }
            if self.config.share_m365_auth {
                if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
                    if self.can_refresh_token(&teams_tok) {
                        return self.upgrade_shared_teams_session(&teams_tok).await;
                    }
                }
            }
        }
        self.refresh_oauth_serialized(Some(failed_access_token), None)
            .await
    }

    /// Serializes OAuth refreshes via `refresh_mutex` and releases `self.tokens` across the network call.
    async fn refresh_oauth_serialized(
        &self,
        expected_failed_token: Option<&str>,
        min_valid_skew_secs: Option<i64>,
    ) -> Result<StoredTokens> {
        let _refresh_guard = self.refresh_mutex.lock().await;

        let current_opt = { self.tokens.read().await.clone() };
        if let Some(failed_tok) = expected_failed_token {
            if let Some(ref cur) = current_opt {
                if cur.access_token != failed_tok && !cur.is_expired_soon(30) {
                    return Ok(cur.clone());
                }
            }
            if let Ok(Some(disk_tok)) = self.load_from_configured_source() {
                if disk_tok.access_token != failed_tok && !disk_tok.is_expired_soon(10) {
                    let mut guard = self.tokens.write().await;
                    *guard = Some(disk_tok.clone());
                    return Ok(disk_tok);
                }
            }
        } else if let Some(skew_secs) = min_valid_skew_secs {
            if let Some(ref cur) = current_opt {
                if !cur.is_expired_soon(skew_secs) {
                    return Ok(cur.clone());
                }
            }
        }

        let current = current_opt
            .ok_or_else(|| anyhow!("No stored token found. Run 'sharepoint login' first."))?;

        let token_url = self.token_endpoint(&current.tenant_id);
        let scope = self.effective_scopes_string();

        let token_resp = if let Some(rt) = current
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let params = [
                ("client_id", current.client_id.as_str()),
                ("grant_type", "refresh_token"),
                ("refresh_token", rt),
                ("scope", scope.as_str()),
            ];
            self.post_token_form(&token_url, &params).await?
        } else if current.auth_mode == "client_credentials" {
            let secret = env_client_secret().ok_or_else(|| {
                anyhow!("SHAREPOINT_CLIENT_SECRET environment variable is required to refresh client_credentials token.")
            })?;
            let params = [
                ("client_id", current.client_id.as_str()),
                ("client_secret", secret.as_str()),
                ("grant_type", "client_credentials"),
                ("scope", "https://graph.microsoft.com/.default"),
            ];
            self.post_token_form(&token_url, &params).await?
        } else {
            bail!("Cannot refresh token (no refresh_token). Run 'sharepoint login' again.");
        };

        let expires_in = token_resp.expires_in.unwrap_or(3600).max(60);
        let claims = parse_jwt_claims(&token_resp.access_token).unwrap_or_default();
        let updated = StoredTokens {
            access_token: token_resp.access_token,
            refresh_token: token_resp.refresh_token.or(current.refresh_token),
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            client_id: current.client_id,
            tenant_id: current.tenant_id,
            user_id: current.user_id.or(claims.user_id),
            user_display_name: current.user_display_name.or(claims.user_display_name),
            user_email: current.user_email.or(claims.user_email),
            auth_mode: current.auth_mode,
        };

        let mut guard = self.tokens.write().await;
        self.persist_tokens(&updated)?;
        *guard = Some(updated.clone());
        Ok(updated)
    }
}
