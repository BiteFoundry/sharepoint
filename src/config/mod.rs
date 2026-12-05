//! Application configuration and persona detection for `sharepoint` and `bitefoundry-onedrive`,
//! local paths, and settings (`config.toml`).
//!
//! Shared foundation module: treat public signatures here as stable across all modules.

mod paths;

#[cfg(test)]
mod tests;

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use bitefoundry_runtime::write_atomic_config;
use serde::{Deserialize, Serialize};

pub use paths::{
    canonicalize_existing_ancestor, config_dir, config_file_path, credential_fallback_path,
    data_dir, db_path, default_download_dir, ensure_parent, legacy_teams_config_dir,
    persist_config_keys, persist_keys,
};
#[cfg(test)]
pub(crate) use tests::{EnvVarGuard, TEST_ENV_LOCK};

pub const APP_DIR_NAME: &str = "sharepoint-cli";
pub const LEGACY_TEAMS_APP_DIR_NAME: &str = "teams-cli";
pub const DEFAULT_GRAPH_BASE_URL: &str = "https://graph.microsoft.com/v1.0";
pub const DEFAULT_AUTH_BASE_URL: &str = "https://login.microsoftonline.com";
/// Default Microsoft multi-tenant public client ID fallback when user does not supply a custom Azure App Client ID.
/// Users can always override via `--client-id`, `SHAREPOINT_CLIENT_ID`, `ONEDRIVE_CLIENT_ID`, `TEAMS_CLIENT_ID`, `AZURE_CLIENT_ID`, or `config.toml`.
pub const DEFAULT_PUBLIC_CLIENT_ID: &str = "14d82eec-204b-4c2f-b7e8-296a70dab67e";
pub const DEFAULT_TENANT_ID: &str = "common";
pub const DEFAULT_GITHUB_REPO: &str = "BiteFoundry/sharepoint";
pub const DEFAULT_SERVE_PORT: u16 = 8790;

/// List density mode in TUI (`Cozy` default vs `Compact`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DensityMode {
    #[default]
    Cozy,
    Compact,
}

impl DensityMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Cozy => Self::Compact,
            Self::Compact => Self::Cozy,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cozy => "Cozy",
            Self::Compact => "Compact",
        }
    }
}

/// Terminal color theme preset (`Auto` detects `NO_COLOR`, `COLORTERM`, and `TERM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreset {
    #[default]
    Auto,
    Dark,
    Light,
    Ansi256,
    Ansi16,
    NoColor,
}

impl ThemePreset {
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Dark,
            Self::Dark => Self::Light,
            Self::Light => Self::Ansi256,
            Self::Ansi256 => Self::Ansi16,
            Self::Ansi16 => Self::NoColor,
            Self::NoColor => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Dark => "Midnight Dark",
            Self::Light => "Daylight Light",
            Self::Ansi256 => "ANSI 256",
            Self::Ansi16 => "ANSI 16",
            Self::NoColor => "No Color",
        }
    }

    pub fn canonical_theme_id(self) -> &'static str {
        match self {
            Self::Auto | Self::Dark => "midnight-dark",
            Self::Light => "daylight-light",
            Self::Ansi256 => "ansi256",
            Self::Ansi16 => "ansi16",
            Self::NoColor => "no-color",
        }
    }
}

pub use bitefoundry_media::ImageProtocolPreference;

/// Entry identity for the SharePoint and OneDrive modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Persona {
    #[default]
    SharePoint,
    OneDrive,
}

impl Persona {
    /// The OneDrive launcher selects OneDrive. Other launchers accept a `SHAREPOINT_PERSONA` override.
    pub fn detect() -> Self {
        let env_val = std::env::var("SHAREPOINT_PERSONA").ok();
        let argv0 = std::env::args_os()
            .next()
            .map(|s| s.to_string_lossy().into_owned());
        Self::detect_from(env_val.as_deref(), argv0.as_deref())
    }

    pub fn detect_from(env_persona: Option<&str>, argv0: Option<&str>) -> Self {
        let file_name = argv0.map(|raw_bin| {
            raw_bin
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(raw_bin)
                .to_ascii_lowercase()
        });
        let file_name = file_name.as_deref().unwrap_or_default();
        let stem = file_name
            .strip_suffix(".exe")
            .or_else(|| file_name.strip_suffix(".js"))
            .or_else(|| file_name.strip_suffix(".cmd"))
            .or_else(|| file_name.strip_suffix(".ps1"))
            .unwrap_or(file_name);

        if stem == Self::OneDrive.bin_name() {
            return Self::OneDrive;
        }
        if let Some(persona) = env_persona.and_then(Self::parse_str) {
            return persona;
        }
        // Existing standalone launchers keep working when updated in place.
        if stem == "od" || stem == "onedrive" || stem.starts_with("onedrive-") {
            return Self::OneDrive;
        }
        Self::SharePoint
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "onedrive" | "od" | "personal" => Some(Self::OneDrive),
            "sharepoint" | "sp" | "sites" => Some(Self::SharePoint),
            _ => None,
        }
    }

    pub fn bin_name(self) -> &'static str {
        match self {
            Self::SharePoint => "sharepoint",
            Self::OneDrive => "bitefoundry-onedrive",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::SharePoint => "SharePoint",
            Self::OneDrive => "OneDrive",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SharePoint => "sharepoint",
            Self::OneDrive => "onedrive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Entra ID Application (client) ID.
    pub client_id: String,
    /// Entra ID Tenant ID (`common`, `organizations`, domain, or tenant GUID).
    pub tenant_id: String,
    /// Optional OAuth scopes override. Empty uses the standard OneDrive + SharePoint delegated scope set.
    pub scopes: Vec<String>,
    /// Base URL for Microsoft Graph v1.0 (overridable for sovereign clouds or mock testing).
    pub graph_base_url: String,
    /// Base URL for Entra OAuth2 endpoints (overridable for sovereign clouds or mock testing).
    pub auth_base_url: String,
    /// GitHub `owner/repo` used by `sharepoint update`.
    pub github_repo: String,
    /// Enable desktop toast/bell notifications in TUI.
    pub notify: bool,
    /// Show left navigation sidebar in wide/medium layout.
    pub show_nav_rail: bool,
    /// Render inline image previews directly inside the right inspector pane.
    pub inline_images: bool,
    /// Render Markdown (.md) and HTML (.html/.htm/.xhtml) files with rich terminal formatting in TUI inspector (toggle with m).
    pub render_markup: bool,
    /// Preferred terminal image rendering protocol (`auto`, `kitty`, `iterm2`, `sixel`, `halfblock`).
    pub image_protocol: ImageProtocolPreference,
    /// Custom download directory. Empty defaults to `Downloads/sharepoint`.
    pub download_dir: String,
    /// Active folder refresh poll interval (ms) in TUI.
    pub active_poll_ms: u64,
    /// Background sites/drives poll interval (ms).
    pub background_poll_ms: u64,
    /// Optional external token file path (`SHAREPOINT_TOKEN_FILE` or `config.toml`), read live on demand.
    pub token_file: String,
    /// Refresh command string (`SHAREPOINT_TOKEN_REFRESH_CMD` or `config.toml`), executed when token is missing or within `token_refresh_mins` of expiry.
    pub token_refresh_cmd: String,
    /// Refresh threshold in minutes before token expiry (`SHAREPOINT_TOKEN_REFRESH_MINS`, default `5`).
    pub token_refresh_mins: u64,
    /// Allow falling back to `TEAMS_TOKEN_FILE` or `teams-cli` stored M365 tokens when no `sharepoint-cli` token is configured (`SHAREPOINT_SHARE_M365_AUTH`, default `true`).
    pub share_m365_auth: bool,
    /// CLI local cache TTL in seconds (`SHAREPOINT_CLI_CACHE_SECS`, default `0`).
    pub cli_cache_ttl_secs: u64,
    /// Automatically start and attach to the lightweight background sync daemon (`SHAREPOINT_AUTO_DAEMON=1|true`, default `false`).
    pub auto_daemon: bool,
    /// TUI list density (`cozy` or `compact`).
    pub density: DensityMode,
    /// TUI color theme preset (`auto`, `dark`, `light`, `ansi256`, `ansi16`, `nocolor`).
    pub theme: ThemePreset,
    /// Optional named theme override (`default`, `midnight-dark`, `catppuccin-mocha`,
    /// `tokyo-night`, `nord`, `dracula`, `gruvbox-dark`, `rose-pine`, or custom `.toml` stem).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_name: Option<String>,
    /// User-pinned site IDs shown in the sidebar.
    pub pinned_sites: Vec<String>,
    /// User-pinned folder keys (`drive_id:item_id`) shown in the sidebar.
    pub pinned_folders: Vec<String>,
    /// Why `config.toml` was ignored on load: it exists but cannot be read or parsed.
    #[serde(skip)]
    pub load_warning: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            client_id: first_non_empty_env(&[
                "SHAREPOINT_CLIENT_ID",
                "ONEDRIVE_CLIENT_ID",
                "TEAMS_CLIENT_ID",
                "AZURE_CLIENT_ID",
            ])
            .unwrap_or_else(|| DEFAULT_PUBLIC_CLIENT_ID.to_string()),
            tenant_id: first_non_empty_env(&[
                "SHAREPOINT_TENANT_ID",
                "ONEDRIVE_TENANT_ID",
                "TEAMS_TENANT_ID",
                "AZURE_TENANT_ID",
            ])
            .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string()),
            scopes: Vec::new(),
            graph_base_url: first_non_empty_env(&[
                "SHAREPOINT_GRAPH_BASE_URL",
                "ONEDRIVE_GRAPH_BASE_URL",
            ])
            .unwrap_or_else(|| DEFAULT_GRAPH_BASE_URL.to_string()),
            auth_base_url: first_non_empty_env(&[
                "SHAREPOINT_AUTH_BASE_URL",
                "ONEDRIVE_AUTH_BASE_URL",
            ])
            .unwrap_or_else(|| DEFAULT_AUTH_BASE_URL.to_string()),
            github_repo: first_non_empty_env(&["SHAREPOINT_GITHUB_REPO"])
                .unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_string()),
            notify: true,
            show_nav_rail: true,
            inline_images: true,
            render_markup: first_non_empty_env(&[
                "SHAREPOINT_RENDER_MARKUP",
                "ONEDRIVE_RENDER_MARKUP",
            ])
            .and_then(|s| parse_env_bool(&s))
            .unwrap_or(true),
            image_protocol: first_non_empty_env(&[
                "SHAREPOINT_IMAGE_PROTOCOL",
                "ONEDRIVE_IMAGE_PROTOCOL",
                "TEAMS_IMAGE_PROTOCOL",
            ])
            .and_then(|s| ImageProtocolPreference::parse_str(&s))
            .unwrap_or_default(),
            download_dir: String::new(),
            active_poll_ms: 10_000,
            background_poll_ms: 300_000,
            token_file: first_non_empty_env(&["SHAREPOINT_TOKEN_FILE", "ONEDRIVE_TOKEN_FILE"])
                .unwrap_or_default(),
            token_refresh_cmd: first_non_empty_env(&[
                "SHAREPOINT_TOKEN_REFRESH_CMD",
                "ONEDRIVE_TOKEN_REFRESH_CMD",
            ])
            .unwrap_or_default(),
            token_refresh_mins: first_non_empty_env(&[
                "SHAREPOINT_TOKEN_REFRESH_MINS",
                "ONEDRIVE_TOKEN_REFRESH_MINS",
            ])
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(5),
            share_m365_auth: first_non_empty_env(&[
                "SHAREPOINT_SHARE_M365_AUTH",
                "ONEDRIVE_SHARE_M365_AUTH",
            ])
            .and_then(|s| parse_env_bool(&s))
            .unwrap_or(true),
            cli_cache_ttl_secs: first_non_empty_env(&[
                "SHAREPOINT_CLI_CACHE_SECS",
                "ONEDRIVE_CLI_CACHE_SECS",
            ])
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0),
            auto_daemon: first_non_empty_env(&["SHAREPOINT_AUTO_DAEMON", "ONEDRIVE_AUTO_DAEMON"])
                .and_then(|s| parse_env_bool(&s))
                .unwrap_or(false),
            density: DensityMode::default(),
            theme: ThemePreset::default(),
            theme_name: None,
            pinned_sites: Vec::new(),
            pinned_folders: Vec::new(),
            load_warning: None,
        }
    }
}

impl AppConfig {
    pub fn load() -> Self {
        let path = config_file_path();
        let mut cfg = match Self::load_from(&path) {
            Ok(cfg) => cfg,
            // No file is a first run; a broken one is reported and left as it is. MCP and HTTP
            // clients see the warning too, so it names neither the path nor the file's text.
            Err(err) => {
                let cause = err.root_cause().to_string();
                let cause = cause.lines().next().unwrap_or_default();
                return Self {
                    load_warning: path.exists().then(|| {
                        format!("config.toml was not loaded ({cause}); using default settings")
                    }),
                    ..Self::default()
                };
            }
        };
        if let Some(cid) = first_non_empty_env(&[
            "SHAREPOINT_CLIENT_ID",
            "ONEDRIVE_CLIENT_ID",
            "TEAMS_CLIENT_ID",
            "AZURE_CLIENT_ID",
        ]) {
            cfg.client_id = cid;
        }
        if let Some(tid) = first_non_empty_env(&[
            "SHAREPOINT_TENANT_ID",
            "ONEDRIVE_TENANT_ID",
            "TEAMS_TENANT_ID",
            "AZURE_TENANT_ID",
        ]) {
            cfg.tenant_id = tid;
        }
        if let Some(gurl) =
            first_non_empty_env(&["SHAREPOINT_GRAPH_BASE_URL", "ONEDRIVE_GRAPH_BASE_URL"])
        {
            cfg.graph_base_url = gurl;
        }
        if let Some(aurl) =
            first_non_empty_env(&["SHAREPOINT_AUTH_BASE_URL", "ONEDRIVE_AUTH_BASE_URL"])
        {
            cfg.auth_base_url = aurl;
        }
        if let Some(repo) = first_non_empty_env(&["SHAREPOINT_GITHUB_REPO"]) {
            cfg.github_repo = repo;
        }
        if let Some(tf) = first_non_empty_env(&["SHAREPOINT_TOKEN_FILE", "ONEDRIVE_TOKEN_FILE"]) {
            cfg.token_file = tf;
        }
        if let Some(rcmd) =
            first_non_empty_env(&["SHAREPOINT_TOKEN_REFRESH_CMD", "ONEDRIVE_TOKEN_REFRESH_CMD"])
        {
            cfg.token_refresh_cmd = rcmd;
        }
        if let Some(rmins) = first_non_empty_env(&[
            "SHAREPOINT_TOKEN_REFRESH_MINS",
            "ONEDRIVE_TOKEN_REFRESH_MINS",
        ]) {
            if let Ok(parsed) = rmins.parse::<u64>() {
                cfg.token_refresh_mins = parsed;
            }
        }
        if let Some(share) =
            first_non_empty_env(&["SHAREPOINT_SHARE_M365_AUTH", "ONEDRIVE_SHARE_M365_AUTH"])
        {
            if let Some(parsed) = parse_env_bool(&share) {
                cfg.share_m365_auth = parsed;
            }
        }
        if let Some(ttl) =
            first_non_empty_env(&["SHAREPOINT_CLI_CACHE_SECS", "ONEDRIVE_CLI_CACHE_SECS"])
        {
            if let Ok(parsed) = ttl.parse::<u64>() {
                cfg.cli_cache_ttl_secs = parsed;
            }
        }
        if let Some(ad) = first_non_empty_env(&["SHAREPOINT_AUTO_DAEMON", "ONEDRIVE_AUTO_DAEMON"]) {
            if let Some(parsed) = parse_env_bool(&ad) {
                cfg.auto_daemon = parsed;
            }
        }
        if let Some(proto) = first_non_empty_env(&[
            "SHAREPOINT_IMAGE_PROTOCOL",
            "ONEDRIVE_IMAGE_PROTOCOL",
            "TEAMS_IMAGE_PROTOCOL",
        ]) {
            if let Some(parsed) = ImageProtocolPreference::parse_str(&proto) {
                cfg.image_protocol = parsed;
            }
        }
        if let Some(rm) =
            first_non_empty_env(&["SHAREPOINT_RENDER_MARKUP", "ONEDRIVE_RENDER_MARKUP"])
        {
            if let Some(parsed) = parse_env_bool(&rm) {
                cfg.render_markup = parsed;
            }
        }
        cfg
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file: {}", path.display()))?;
        toml::from_str(&raw)
            .with_context(|| format!("Failed to parse config file: {}", path.display()))
    }

    /// Writes this whole struct to the config file.
    ///
    /// A loaded config carries values taken from the environment, so this writes those into
    /// the file as well. To change single settings use [`persist_config_keys`].
    pub fn save(&self) -> Result<()> {
        #[cfg(test)]
        if std::env::var_os("SHAREPOINT_CONFIG_DIR").is_none()
            && std::env::var_os("ONEDRIVE_CONFIG_DIR").is_none()
        {
            return Ok(());
        }
        self.save_to(&config_file_path())
    }

    /// Writes this whole struct to `path`. See [`AppConfig::save`] for when not to use it.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let raw = toml::to_string_pretty(self).context("Failed to serialize config")?;
        write_atomic_config(path, raw.as_bytes())
            .with_context(|| format!("Failed to save config: {}", path.display()))
    }

    pub fn effective_scopes(&self) -> Vec<String> {
        if !self.scopes.is_empty() {
            return self.scopes.clone();
        }
        vec![
            "Files.Read".to_string(),
            "Files.ReadWrite".to_string(),
            "Files.Read.All".to_string(),
            "Files.ReadWrite.All".to_string(),
            "Sites.Read.All".to_string(),
            "Sites.ReadWrite.All".to_string(),
            "User.Read".to_string(),
            "offline_access".to_string(),
        ]
    }

    pub fn resolved_download_dir(&self) -> PathBuf {
        if self.download_dir.trim().is_empty() {
            default_download_dir()
        } else {
            expand_tilde(self.download_dir.trim())
        }
    }

    pub fn resolved_token_file(&self) -> Option<PathBuf> {
        let trimmed = self.token_file.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(expand_tilde(trimmed))
        }
    }
}

fn first_non_empty_env(keys: &[&str]) -> Option<String> {
    for &key in keys {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn parse_env_bool(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub(crate) fn expand_tilde(input: &str) -> PathBuf {
    if input == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = input
        .strip_prefix("~/")
        .or_else(|| input.strip_prefix("~\\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(input)
}
