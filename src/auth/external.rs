//! External token brokers: `SHAREPOINT_ACCESS_TOKEN`, `SHAREPOINT_TOKEN_FILE`,
//! and `SHAREPOINT_TOKEN_REFRESH_CMD`, backed by `bitefoundry_auth::ExternalTokenBroker`.

use std::{path::Path, sync::atomic::AtomicBool};

use anyhow::{bail, Context, Result};
use bitefoundry_auth::{
    parse_external_token_payload, strip_bearer_prefix, ExternalTokenSource, ResolvedExternalToken,
};

use crate::config::AppConfig;

use super::{
    format_local_exp,
    jwt::{claims_user_email, claims_user_id, parse_jwt_claims, stored_tokens_from_jwt},
    AuthManager, StoredTokens,
};

/// Emits the approaching-expiry warning for static external tokens at most once per process.
pub(super) static EXPIRY_SOON_WARNED: AtomicBool = AtomicBool::new(false);

impl AuthManager {
    pub(super) fn cached_env_access_token(&self) -> Option<StoredTokens> {
        self.external_broker
            .load_env_token()
            .map(|resolved| resolved_to_stored_tokens(resolved, &self.config, "env_token"))
    }

    pub(super) fn cached_external_token_file(&self, path: &Path) -> Result<StoredTokens> {
        let resolved = self.external_broker.load_token_file(path)?;
        Ok(resolved_to_stored_tokens(
            resolved,
            &self.config,
            "token_file",
        ))
    }

    pub(super) fn cached_shared_teams_token_file(&self, path: &Path) -> Result<StoredTokens> {
        let resolved = self.shared_teams_broker.load_token_file(path)?;
        Ok(resolved_to_stored_tokens(
            resolved,
            &self.config,
            "shared_teams_token_file",
        ))
    }

    pub(super) async fn run_external_refresh_cmd(
        &self,
        current: Option<&StoredTokens>,
        allow_cooldown: bool,
    ) -> Result<StoredTokens> {
        let current_ext = current.map(|cur| ResolvedExternalToken {
            access_token: cur.access_token.clone(),
            refresh_token: cur.refresh_token.clone(),
            expires_at_unix: Some(cur.expires_at),
            client_id: Some(cur.client_id.clone()),
            tenant_id: Some(cur.tenant_id.clone()),
            source: match cur.auth_mode.as_str() {
                "env_token" => ExternalTokenSource::Env,
                "token_file" => self
                    .config
                    .resolved_token_file()
                    .map(ExternalTokenSource::TokenFile)
                    .unwrap_or(ExternalTokenSource::RefreshCmd),
                _ => ExternalTokenSource::RefreshCmd,
            },
        });

        let refreshed = self
            .external_broker
            .refresh_via_command(current_ext.as_ref(), allow_cooldown)
            .await?;
        let auth_mode = match refreshed.source {
            ExternalTokenSource::TokenFile(_) => "token_file",
            ExternalTokenSource::Env => "env_token",
            ExternalTokenSource::RefreshCmd => "refresh_cmd",
        };
        let stored = resolved_to_stored_tokens(refreshed, &self.config, auth_mode);
        if stored.is_expired_soon(0) {
            bail!(
                "External token refresh failed (exp: {}): token is still expired after refresh.",
                format_local_exp(stored.expires_at)
            );
        }
        if auth_mode == "refresh_cmd" {
            *self.tokens.write().await = Some(stored.clone());
        }
        Ok(stored)
    }
}

pub(super) fn env_access_token(config: &AppConfig) -> Option<StoredTokens> {
    let raw = std::env::var("SHAREPOINT_ACCESS_TOKEN").ok()?;
    env_access_token_from_str(&raw, config)
}

pub(super) fn env_access_token_from_str(raw: &str, config: &AppConfig) -> Option<StoredTokens> {
    let trimmed = strip_bearer_prefix(raw);
    if trimmed.is_empty() {
        return None;
    }
    Some(stored_tokens_from_jwt(
        trimmed,
        None,
        None,
        &config.client_id,
        &config.tenant_id,
        "env_token",
    ))
}

/// Reads an external access token (raw JWT or JSON from Azure CLI / `StoredTokens`)
/// from `path`, normalizing BOM, optional `Bearer ` prefix, and JWT claims.
pub fn read_external_token_file(path: &Path, config: &AppConfig) -> Result<StoredTokens> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read external token file: {}", path.display()))?;
    if raw.trim_start_matches('\u{feff}').trim().is_empty() {
        bail!("Token file is empty: {}", path.display());
    }
    let resolved =
        parse_external_token_payload(&raw, ExternalTokenSource::TokenFile(path.to_path_buf()))?;
    Ok(resolved_to_stored_tokens(resolved, config, "token_file"))
}

pub(super) fn resolved_to_stored_tokens(
    resolved: ResolvedExternalToken,
    config: &AppConfig,
    auth_mode: &str,
) -> StoredTokens {
    let claims = parse_jwt_claims(&resolved.access_token).unwrap_or_default();
    let expires_at = resolved
        .expires_at_unix
        .or(claims.exp)
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
    StoredTokens {
        access_token: resolved.access_token,
        refresh_token: resolved.refresh_token,
        expires_at,
        client_id: resolved
            .client_id
            .or_else(|| claims.appid.clone())
            .unwrap_or_else(|| config.client_id.clone()),
        tenant_id: resolved
            .tenant_id
            .or_else(|| claims.tid.clone())
            .unwrap_or_else(|| config.tenant_id.clone()),
        user_id: claims_user_id(&claims),
        user_display_name: claims.name.clone(),
        user_email: claims_user_email(&claims),
        auth_mode: auth_mode.to_string(),
    }
}
