//! Local HTTP JSON API (`sharepoint serve` / `bitefoundry-onedrive serve`, default port `8790`)
//! + OpenAPI 3.1 powered by `axum` and hardened via [`bitefoundry_serve`]:
//! - Refuses non-loopback bind without an explicit Bearer key (`--api-key`).
//! - Constant-time `Authorization: Bearer <token>` validation (`--allow-keyless` loopback-only).
//! - Refuses foreign `Host` (DNS rebinding), foreign `Origin`, and `Sec-Fetch-Site: cross-site` (`403`).
//! - Exact-origin opt-in CORS (`--cors-origin`, no wildcard) and graceful `Ctrl+C`/`SIGTERM` shutdown.
//! - `POST /mcp`: the MCP tools over stateless Streamable HTTP behind the same checks; read-only
//!   unless `--mcp-allow-write`, and never given server paths.

mod routes;
mod types;

#[cfg(test)]
mod tests;

use std::{net::SocketAddr, sync::Arc};

use anyhow::{Context, Result};
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use bitefoundry_mcp::DEFAULT_MAX_OUTPUT_CHARS;
use bitefoundry_serve::{
    harden_router, shutdown_signal, validate_bind_and_auth, AuthConfig, HardenedServeConfig,
    RequestGuardConfig, ServeOptions as BaseServeOptions, DEFAULT_BIND,
};
pub use bitefoundry_serve::{ApiError, ServeAuth};
use serde_json::{json, Value};
use tokio::net::TcpListener;

pub use self::types::{
    CreateFolderBody, DownloadBody, DrivesQuery, HealthResponse, ItemTargetQuery,
    LimitOfflineQuery, ListItemsQuery, PatchItemBody, SearchQuery, ShareItemBody, SitesQuery,
    UploadBody,
};
use crate::{
    auth::diagnose_access_token_scopes,
    cli,
    config::{self, AppConfig},
    graph::{drives::is_precondition_failed_error, GraphClient},
    storage::Storage,
};

#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub bind: String,
    pub port: u16,
    /// Bearer key required on `/v1`. When absent on a loopback bind, `run` generates a
    /// random per-process key unless `allow_keyless` is set.
    pub api_key: Option<String>,
    /// Explicit opt-out of the generated key: serve `/v1` without authentication
    /// (loopback binds only).
    pub allow_keyless: bool,
    /// Allow `local_path` uploads and `dir` downloads on a keyless server.
    pub allow_local_paths: bool,
    /// Extra `Host` header values accepted besides loopback names (`--allowed-host`).
    pub allowed_hosts: Vec<String>,
    /// Exact browser origins allowed by CORS (`--cors-origin`, no wildcard).
    pub cors_origins: Vec<String>,
    /// Expose write tools on `POST /mcp` (`--mcp-allow-write`).
    pub mcp_allow_write: bool,
    /// Character budget for `POST /mcp` tool responses (`--mcp-max-output-chars`).
    pub mcp_max_output_chars: usize,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND.to_string(),
            port: config::DEFAULT_SERVE_PORT,
            api_key: None,
            allow_keyless: false,
            allow_local_paths: false,
            allowed_hosts: Vec::new(),
            cors_origins: Vec::new(),
            mcp_allow_write: false,
            mcp_max_output_chars: DEFAULT_MAX_OUTPUT_CHARS,
        }
    }
}

impl ServeOptions {
    fn to_shared(&self) -> BaseServeOptions {
        BaseServeOptions {
            bind: self.bind.clone(),
            port: self.port,
            token: self.api_key.clone(),
            allow_keyless: self.allow_keyless,
            allowed_origins: self.cors_origins.clone(),
            accept_x_api_key: false,
            foreign_host_status: StatusCode::FORBIDDEN,
        }
    }
}

/// Access policy of one router, decided once at startup.
#[derive(Debug, Clone)]
pub struct RouterPolicy {
    /// Bearer key required on `/v1`; `None` (or blank) serves `/v1` without authentication.
    pub api_key: Option<String>,
    /// Whether requests may name server-side filesystem paths (`local_path` uploads,
    /// `dir` / `out_dir` downloads).
    pub allow_local_paths: bool,
    /// When `true`, non-loopback `Host` headers not in `allowed_hosts` are refused with `403`.
    pub loopback_bind: bool,
    /// Extra `Host` header values accepted besides `localhost`, `127.0.0.1`, and `[::1]`.
    pub allowed_hosts: Vec<String>,
    /// Exact browser origins (`scheme://host[:port]`) allowed by CORS and the origin guard.
    pub cors_origins: Vec<String>,
    /// Write tools are listed and callable on `POST /mcp`; otherwise hidden and refused.
    pub mcp_allow_write: bool,
    /// Character budget for `POST /mcp` tool responses.
    pub mcp_max_output_chars: usize,
}

impl Default for RouterPolicy {
    fn default() -> Self {
        Self {
            api_key: None,
            allow_local_paths: false,
            loopback_bind: true,
            allowed_hosts: Vec::new(),
            cors_origins: Vec::new(),
            mcp_allow_write: false,
            mcp_max_output_chars: DEFAULT_MAX_OUTPUT_CHARS,
        }
    }
}

impl RouterPolicy {
    /// Policy used by `build_router`: a configured key enables local paths; only loopback
    /// host names are accepted and no cross-origin browser requests are allowed unless opted in.
    pub fn from_api_key(api_key: Option<String>) -> Self {
        let api_key = normalize_api_key(api_key);
        Self {
            allow_local_paths: api_key.is_some(),
            api_key,
            ..Self::default()
        }
    }
}

pub struct AppState {
    pub config: AppConfig,
    pub graph: GraphClient,
    pub storage: Storage,
    pub allow_local_paths: bool,
}

fn normalize_api_key(api_key: Option<String>) -> Option<String> {
    api_key
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
}

pub(super) fn anyhow_api_error(err: anyhow::Error) -> ApiError {
    if cli::is_forbidden_error(&err) {
        ApiError::forbidden(format!("{err:#}"))
    } else if is_precondition_failed_error(&err) {
        ApiError::new(
            StatusCode::PRECONDITION_FAILED,
            "precondition_failed",
            format!("{err:#}"),
        )
    } else {
        ApiError::internal(format!("{err:#}"))
    }
}

/// The routes of every server, before `harden_router`: `build_router_with` and `run` both use it.
fn build_inner_router(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    policy: &RouterPolicy,
) -> Router {
    let mcp = crate::mcp::http_router(
        config.clone(),
        graph.clone(),
        storage.clone(),
        policy.mcp_allow_write,
        policy.mcp_max_output_chars,
    );
    let state = Arc::new(AppState {
        config,
        graph,
        storage,
        allow_local_paths: policy.allow_local_paths,
    });

    let v1 = Router::new()
        .route("/whoami", get(handle_whoami))
        .route("/sites", get(routes::handle_sites))
        .route("/drives", get(routes::handle_drives))
        .route("/items", get(routes::handle_list_items))
        .route("/items/folder", post(routes::handle_create_folder))
        .route("/items/upload", post(routes::handle_upload))
        .route(
            "/items/{id}",
            get(routes::handle_get_item)
                .patch(routes::handle_patch_item)
                .delete(routes::handle_delete_item),
        )
        .route("/items/{id}/children", get(routes::handle_item_children))
        .route("/items/{id}/content", get(routes::handle_item_content))
        .route("/items/{id}/versions", get(routes::handle_item_versions))
        .route("/items/{id}/share", post(routes::handle_share_item))
        .route("/items/{id}/download", post(routes::handle_download_by_id))
        .route("/recent", get(routes::handle_recent))
        .route("/shared", get(routes::handle_shared))
        .route("/search", get(routes::handle_search))
        .route("/download", post(routes::handle_download));

    Router::new()
        .route("/health", get(handle_health))
        .route("/openapi.yaml", get(handle_openapi))
        .nest("/v1", v1)
        .with_state(state)
        .merge(mcp)
}

fn hardened_config_for(
    loopback_bind: bool,
    allowed_hosts: &[String],
    cors_origins: &[String],
    auth: ServeAuth,
) -> HardenedServeConfig {
    let guard = RequestGuardConfig::new(loopback_bind, cors_origins, StatusCode::FORBIDDEN)
        .with_allowed_hosts(allowed_hosts.iter().cloned());
    let auth_cfg = AuthConfig::new(auth).with_exempt_paths(["/health", "/openapi.yaml"]);
    HardenedServeConfig::new(guard, auth_cfg)
}

/// Router with the default policy for `api_key`: a configured key enables `local_path` /
/// `dir`; without one `/v1` is unauthenticated and those parameters are refused. Use
/// `build_router_with` to choose the policy explicitly.
pub fn build_router(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    api_key: Option<String>,
) -> Router {
    build_router_with(config, graph, storage, RouterPolicy::from_api_key(api_key))
}

pub fn build_router_with(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    policy: RouterPolicy,
) -> Router {
    let auth = match normalize_api_key(policy.api_key.clone()) {
        Some(secret) => ServeAuth::Token(secret),
        None => ServeAuth::Keyless,
    };
    let hardened_cfg = hardened_config_for(
        policy.loopback_bind,
        &policy.allowed_hosts,
        &policy.cors_origins,
        auth,
    );
    let inner = build_inner_router(config, graph, storage, &policy);
    harden_router(inner, &hardened_cfg)
}

/// What `run` will serve, derived from the command-line options before any socket opens.
#[derive(Debug, Clone)]
pub(crate) struct ServePlan {
    pub bind_addr: SocketAddr,
    pub auth: ServeAuth,
    pub policy: RouterPolicy,
}

pub(crate) fn plan_serve(opts: &ServeOptions) -> Result<ServePlan> {
    let shared = opts.to_shared();
    let (bind_addr, auth) = validate_bind_and_auth(&shared)
        .map_err(|err| anyhow::anyhow!("{err} (pass --api-key <secret> or bind to 127.0.0.1)"))?;
    let has_key = auth.token().is_some();
    Ok(ServePlan {
        bind_addr,
        policy: RouterPolicy {
            api_key: auth.token().map(str::to_string),
            allow_local_paths: has_key || opts.allow_local_paths,
            loopback_bind: bind_addr.ip().is_loopback(),
            allowed_hosts: opts.allowed_hosts.clone(),
            cors_origins: opts.cors_origins.clone(),
            mcp_allow_write: opts.mcp_allow_write,
            mcp_max_output_chars: opts.mcp_max_output_chars,
        },
        auth,
    })
}

pub async fn run(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    opts: ServeOptions,
) -> Result<()> {
    let plan = plan_serve(&opts)?;
    let allow_local_paths = plan.policy.allow_local_paths;
    let hardened_cfg = hardened_config_for(
        plan.policy.loopback_bind,
        &plan.policy.allowed_hosts,
        &plan.policy.cors_origins,
        plan.auth.clone(),
    );
    let inner = build_inner_router(config, graph, storage, &plan.policy);
    let router = harden_router(inner, &hardened_cfg);

    let listener = TcpListener::bind(plan.bind_addr)
        .await
        .with_context(|| format!("Failed to bind HTTP server on {}", plan.bind_addr))?;
    let local_addr = listener.local_addr().unwrap_or(plan.bind_addr);

    // Everything below goes to stderr; stdout stays free for callers that capture it.
    eprintln!(
        "sharepoint HTTP API listening on http://{local_addr} (GET /health, GET /openapi.yaml, POST /mcp)"
    );
    let auth_line = match &plan.auth {
        ServeAuth::GeneratedToken(_) => "Bearer key required on /v1 (generated for this run)",
        ServeAuth::Token(_) => "Bearer key required on /v1 (--api-key)",
        ServeAuth::Keyless => "DISABLED (--allow-keyless): any local process can call /v1",
    };
    eprintln!(
        "  auth: {auth_line}; local paths (local_path / dir): {}",
        if allow_local_paths {
            "enabled"
        } else {
            "disabled"
        }
    );
    eprintln!(
        "  MCP (POST /mcp, same key): {}",
        if plan.policy.mcp_allow_write {
            "write tools enabled (--mcp-allow-write); server paths refused"
        } else {
            "read-only (--mcp-allow-write enables write tools)"
        }
    );
    if let ServeAuth::GeneratedToken(key) = &plan.auth {
        eprintln!("  No --api-key given: generated a random key for this run (shown once).");
        eprintln!("  Authorization: Bearer {key}");
        eprintln!(
            "  Pass --api-key <secret> for a stable key, or --allow-keyless to serve without one."
        );
    }

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server error")?;
    Ok(())
}

async fn handle_health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        service: "sharepoint".to_string(),
        user_id: state.graph.my_user_id().map(str::to_string),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

async fn handle_openapi() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
        include_str!("../../docs/openapi.yaml"),
    )
}

async fn handle_whoami(State(state): State<Arc<AppState>>) -> Json<Value> {
    let tokens = state.graph.auth().current_tokens().await;
    let source = cli::auth_source_label(tokens.as_ref(), &state.config);
    match tokens {
        Some(tok) => {
            let diag = diagnose_access_token_scopes(&tok.access_token);
            Json(json!({
                "authenticated": true,
                "user_id": tok.user_id,
                "display_name": tok.user_display_name,
                "email": tok.user_email,
                "auth_mode": tok.auth_mode,
                "auth_source": source,
                "scope_diagnostics": diag,
            }))
        }
        None => Json(json!({
            "authenticated": false,
            "auth_source": source,
        })),
    }
}
