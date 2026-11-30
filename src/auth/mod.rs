//! OAuth 2.0 authentication (PKCE loopback, Device Code Flow, Client Secret / env token)
//! + OS keyring (`keyring`) with file fallback (`credentials.json`) + automatic refresh
//! + optional shared Microsoft 365 (`teams-cli`) session bootstrap.

mod external;
mod jwt;
mod oauth;
mod session;
mod shared_m365;
mod token_store;

#[cfg(test)]
mod tests;

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::AppConfig;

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

#[derive(Clone, Default)]
pub(super) struct ExternalTokenCache {
    pub(super) env_token: Option<(String, StoredTokens)>,
    pub(super) file_token: Option<(PathBuf, Option<std::time::SystemTime>, u64, StoredTokens)>,
    pub(super) shared_file_token:
        Option<(PathBuf, Option<std::time::SystemTime>, u64, StoredTokens)>,
}

#[derive(Clone)]
pub struct AuthManager {
    pub(super) config: AppConfig,
    pub(super) http: reqwest::Client,
    pub(super) tokens: Arc<RwLock<Option<StoredTokens>>>,
    pub(super) refresh_mutex: Arc<tokio::sync::Mutex<()>>,
    pub(super) external_cache: Arc<std::sync::Mutex<Option<ExternalTokenCache>>>,
    pub(super) refresh_cmd_cooldown_until: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    pub(super) ephemeral: bool,
    #[cfg(test)]
    pub(super) token_path_override: Option<PathBuf>,
    #[cfg(test)]
    pub(super) legacy_teams_dir_override: Option<PathBuf>,
}

impl AuthManager {
    pub fn new(config: AppConfig) -> Result<Self> {
        let loaded = if should_skip_keyring_on_init(&config) {
            None
        } else {
            load_stored_tokens()?
        };
        let http = build_auth_http_client()?;
        Ok(Self {
            config,
            http,
            tokens: Arc::new(RwLock::new(loaded)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            external_cache: Arc::new(std::sync::Mutex::new(None)),
            refresh_cmd_cooldown_until: Arc::new(std::sync::Mutex::new(None)),
            ephemeral: false,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        })
    }

    pub fn from_tokens(config: AppConfig, tokens: StoredTokens) -> Self {
        let http = build_auth_http_client_or_default();
        Self {
            config,
            http,
            tokens: Arc::new(RwLock::new(Some(tokens))),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            external_cache: Arc::new(std::sync::Mutex::new(None)),
            refresh_cmd_cooldown_until: Arc::new(std::sync::Mutex::new(None)),
            ephemeral: true,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test(config: AppConfig) -> Self {
        let http = build_auth_http_client_or_default();
        Self {
            config,
            http,
            tokens: Arc::new(RwLock::new(None)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            external_cache: Arc::new(std::sync::Mutex::new(None)),
            refresh_cmd_cooldown_until: Arc::new(std::sync::Mutex::new(None)),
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

    pub(super) fn effective_scopes_string(&self) -> String {
        if !self.config.scopes.is_empty() {
            self.config.scopes.join(" ")
        } else {
            DEFAULT_SCOPES.join(" ")
        }
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub(super) fn has_refresh_cmd(&self) -> bool {
        !self.config.token_refresh_cmd.trim().is_empty()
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

fn build_auth_http_client() -> Result<reqwest::Client> {
    crate::net::apply_tls_roots(reqwest::Client::builder())?
        .user_agent(concat!("sharepoint-cli/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .context("Failed to initialize HTTP client")
}

/// For constructors that cannot fail: a client is still returned, but the reason the
/// configured one could not be built (such as a bad SHAREPOINT_EXTRA_CA_PEM) is shown.
fn build_auth_http_client_or_default() -> reqwest::Client {
    build_auth_http_client().unwrap_or_else(|err| {
        eprintln!("warning: {err:#}");
        reqwest::Client::new()
    })
}

pub(super) fn is_truthy_env(val: Option<&str>) -> bool {
    val.map(|v| {
        let t = v.trim().to_ascii_lowercase();
        matches!(t.as_str(), "1" | "true" | "yes")
    })
    .unwrap_or(false)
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
