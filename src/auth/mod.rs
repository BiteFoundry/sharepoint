//! OAuth 2.0 authentication (PKCE loopback, Device Code Flow, Client Secret / env token)
//! + OS keyring with file fallback (`credentials.json`) + automatic refresh
//! + optional shared Microsoft 365 (`teams-cli`) session bootstrap.
//!
//! Backed by `bitefoundry_auth` (`m365`).

mod external;
mod jwt;
mod oauth;
mod session;
mod shared_m365;
mod token_store;

#[cfg(test)]
mod tests;

#[cfg(test)]
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use bitefoundry_auth::{
    ExternalTokenBroker, ExternalTokenConfig, M365AppSpec, M365AuthManager, M365Tokens,
    MemoryTokenStore, TokenStore,
};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::{credential_fallback_path, AppConfig};

pub use external::read_external_token_file;
pub use jwt::{
    diagnose_access_token_scopes, explain_graph_permission_error, TokenScopeDiagnostics,
    INSUFFICIENT_PERMISSIONS_PREFIX,
};
pub use oauth::compute_pkce_s256;
pub use token_store::{delete_stored_tokens, load_stored_tokens, save_stored_tokens};
#[cfg(test)]
pub(crate) use token_store::{delete_tokens_at_path, load_tokens_from_path, save_tokens_to_path};

use external::env_access_token;

/// Default Microsoft Graph delegated OAuth scopes for `sharepoint-cli`.
pub const DEFAULT_SCOPES: &[&str] = &[
    "Files.Read",
    "Files.ReadWrite",
    "Files.Read.All",
    "Files.ReadWrite.All",
    "Sites.Read.All",
    "Sites.ReadWrite.All",
    "User.Read",
    "offline_access",
];

/// Builds the SharePoint [`M365AppSpec`] consumed by `bitefoundry_auth::M365AuthManager`.
pub fn sharepoint_app_spec(config: &AppConfig) -> M365AppSpec {
    let scopes = if !config.scopes.is_empty() {
        config.scopes.clone()
    } else {
        DEFAULT_SCOPES.iter().map(|s| (*s).to_string()).collect()
    };
    M365AppSpec {
        app_name: "Microsoft SharePoint / OneDrive CLI".to_string(),
        default_client_id: config.client_id.clone(),
        default_tenant_id: config.tenant_id.clone(),
        scopes,
        keyring_service: "sharepoint-cli".to_string(),
        fallback_path: credential_fallback_path(),
        extra_ca_env: "SHAREPOINT_EXTRA_CA_PEM".to_string(),
        external_env_prefix: "SHAREPOINT".to_string(),
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix epoch seconds when `access_token` expires.
    pub expires_at: i64,
    pub client_id: String,
    pub tenant_id: String,
    pub user_id: Option<String>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
    pub auth_mode: String,
}

impl std::fmt::Debug for StoredTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredTokens")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at", &self.expires_at)
            .field("client_id", &self.client_id)
            .field("tenant_id", &self.tenant_id)
            .field("user_id", &self.user_id)
            .field("user_display_name", &self.user_display_name)
            .field("user_email", &self.user_email)
            .field("auth_mode", &self.auth_mode)
            .finish()
    }
}

impl StoredTokens {
    pub fn is_expired_soon(&self, skew_secs: i64) -> bool {
        let now = chrono::Utc::now().timestamp();
        self.expires_at <= now + skew_secs
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoginOptions {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
    pub device_code: bool,
    pub client_secret: Option<String>,
    pub access_token: Option<String>,
    pub port: Option<u16>,
}

#[derive(Clone)]
pub struct AuthManager {
    pub(super) config: AppConfig,
    pub(super) m365: M365AuthManager,
    pub(super) external_broker: ExternalTokenBroker,
    pub(super) shared_teams_broker: ExternalTokenBroker,
    pub(super) tokens: Arc<RwLock<Option<StoredTokens>>>,
    pub(super) refresh_mutex: Arc<tokio::sync::Mutex<()>>,
    pub(super) ephemeral: bool,
    #[cfg(test)]
    pub(super) token_path_override: Option<PathBuf>,
    #[cfg(test)]
    pub(super) legacy_teams_dir_override: Option<PathBuf>,
}

fn build_external_broker(config: &AppConfig) -> ExternalTokenBroker {
    ExternalTokenBroker::new(ExternalTokenConfig::from_prefix("SHAREPOINT"))
        .with_token_file_override(config.resolved_token_file())
        .with_refresh_cmd_override(
            (!config.token_refresh_cmd.trim().is_empty()).then(|| config.token_refresh_cmd.clone()),
        )
}

fn build_m365_manager(
    config: &AppConfig,
    external_broker: ExternalTokenBroker,
) -> Result<M365AuthManager> {
    let spec = sharepoint_app_spec(config);
    let store: Arc<dyn TokenStore<M365Tokens>> = Arc::new(MemoryTokenStore::new());
    Ok(M365AuthManager::with_store(spec, store)?
        .with_auth_base_url(&config.auth_base_url)
        .with_external_broker(external_broker))
}

impl AuthManager {
    pub fn new(config: AppConfig) -> Result<Self> {
        let loaded = if should_skip_keyring_on_init(&config) {
            None
        } else {
            load_stored_tokens()?
        };
        let external_broker = build_external_broker(&config);
        let m365 = build_m365_manager(&config, external_broker.clone())?;
        Ok(Self {
            config,
            m365,
            external_broker,
            shared_teams_broker: ExternalTokenBroker::new(ExternalTokenConfig::from_prefix(
                "TEAMS",
            )),
            tokens: Arc::new(RwLock::new(loaded)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            ephemeral: false,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        })
    }

    pub fn from_tokens(config: AppConfig, tokens: StoredTokens) -> Self {
        let external_broker = build_external_broker(&config);
        let m365 = build_m365_manager(&config, external_broker.clone()).unwrap_or_else(|err| {
            eprintln!("warning: {err:#}");
            let fallback_cfg = AppConfig::default();
            let spec = sharepoint_app_spec(&fallback_cfg);
            let store: Arc<dyn TokenStore<M365Tokens>> = Arc::new(MemoryTokenStore::new());
            M365AuthManager::with_store(spec, store)
                .expect("default M365AuthManager initialization")
                .with_auth_base_url(&config.auth_base_url)
        });
        Self {
            config,
            m365,
            external_broker,
            shared_teams_broker: ExternalTokenBroker::new(ExternalTokenConfig::from_prefix(
                "TEAMS",
            )),
            tokens: Arc::new(RwLock::new(Some(tokens))),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            ephemeral: true,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test(config: AppConfig) -> Self {
        let external_broker = build_external_broker(&config);
        let m365 =
            build_m365_manager(&config, external_broker.clone()).expect("test M365AuthManager");
        Self {
            config,
            m365,
            external_broker,
            shared_teams_broker: ExternalTokenBroker::new(ExternalTokenConfig::from_prefix(
                "TEAMS",
            )),
            tokens: Arc::new(RwLock::new(None)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            ephemeral: true,
            token_path_override: None,
            legacy_teams_dir_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_token_path(mut self, path: PathBuf) -> Self {
        self.token_path_override = Some(path);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_legacy_teams_dir(mut self, dir: PathBuf) -> Self {
        self.legacy_teams_dir_override = Some(dir);
        self
    }

    pub(super) fn persist_tokens(&self, tokens: &StoredTokens) -> Result<()> {
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return save_tokens_to_path(tokens, path);
        }
        if self.ephemeral {
            return Ok(());
        }
        save_stored_tokens(tokens)
    }

    pub(super) fn load_from_configured_source(&self) -> Result<Option<StoredTokens>> {
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return load_tokens_from_path(path);
        }
        if self.ephemeral {
            return Ok(None);
        }
        load_stored_tokens()
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub(super) fn has_refresh_cmd(&self) -> bool {
        self.external_broker.has_refresh_cmd()
    }

    pub(super) fn external_refresh_skew_secs(&self) -> i64 {
        (self.config.token_refresh_mins.min(1440) * 60) as i64
    }

    pub(super) async fn try_hot_reload_from_disk(
        &self,
        current_access_token: &str,
        current_expires_at: i64,
    ) -> Option<StoredTokens> {
        let disk_tok = self.load_from_configured_source().ok().flatten()?;
        if disk_tok.access_token != current_access_token
            && disk_tok.expires_at >= current_expires_at
        {
            let mut guard = self.tokens.write().await;
            *guard = Some(disk_tok.clone());
            return Some(disk_tok);
        }
        None
    }

    /// Returns whether stored tokens can currently be refreshed (`token_refresh_cmd`, refresh token, or client secret).
    pub async fn is_refreshable(&self) -> bool {
        if self.has_refresh_cmd() {
            return true;
        }
        if self.cached_env_access_token().is_some() || self.config.resolved_token_file().is_some() {
            return false;
        }
        let guard = self.tokens.read().await;
        if let Some(tok) = guard.as_ref() {
            return self.can_refresh_token(tok);
        }
        drop(guard);
        if self.load_shared_teams_token_file_if_eligible().is_some() {
            return false;
        }
        if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
            return self.can_refresh_token(&teams_tok);
        }
        false
    }

    pub(super) fn can_refresh_token(&self, tok: &StoredTokens) -> bool {
        if tok
            .refresh_token
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            return true;
        }
        tok.auth_mode == "client_credentials" && env_client_secret().is_some()
    }

    pub(super) async fn store_tokens(&self, tokens: StoredTokens) -> Result<StoredTokens> {
        let mut guard = self.tokens.write().await;
        self.persist_tokens(&tokens)?;
        *guard = Some(tokens.clone());
        Ok(tokens)
    }

    pub async fn update_identity(
        &self,
        user_id: String,
        display_name: String,
        email: Option<String>,
    ) -> Result<()> {
        let mut guard = self.tokens.write().await;
        if let Some(ref mut tok) = *guard {
            tok.user_id = Some(user_id);
            tok.user_display_name = Some(display_name);
            tok.user_email = email;
            if !matches!(
                tok.auth_mode.as_str(),
                "env_token" | "token_file" | "refresh_cmd" | "shared_teams_token_file"
            ) {
                self.persist_tokens(tok)?;
            }
        }
        Ok(())
    }

    pub async fn logout(&self) -> Result<()> {
        let mut guard = self.tokens.write().await;
        *guard = None;
        let _ = self.m365.logout().await;
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return delete_tokens_at_path(path);
        }
        if self.ephemeral {
            return Ok(());
        }
        delete_stored_tokens()
    }
}

pub(super) fn env_client_secret() -> Option<String> {
    for key in ["SHAREPOINT_CLIENT_SECRET", "AZURE_CLIENT_SECRET"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub(super) fn should_skip_keyring_on_init(config: &AppConfig) -> bool {
    env_access_token(config).is_some()
        || config.resolved_token_file().is_some()
        || !config.token_refresh_cmd.trim().is_empty()
}

pub(super) fn format_local_exp(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => ts.to_string(),
    }
}
