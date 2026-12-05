//! Domain `/v1/*` route handlers for the local SharePoint HTTP JSON API.

use std::{path::PathBuf, sync::Arc};

use axum::{
    extract::{Path, Query, State},
    Json,
};
use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine as _};
use bitefoundry_serve::ApiError;
use serde_json::{json, Value};

use crate::{
    cli,
    config::Persona,
    graph::{
        drives::{explicit_if_match, ConflictBehavior, UploadOptions},
        media::decode_text_file,
    },
    resolver,
};

use super::{
    anyhow_api_error,
    types::{
        CreateFolderBody, DownloadBody, DrivesQuery, ItemTargetQuery, LimitOfflineQuery,
        ListItemsQuery, PatchItemBody, SearchQuery, ShareItemBody, SitesQuery, UploadBody,
    },
    AppState,
};

const LOCAL_PATH_UPLOAD_DISABLED: &str = "local_path uploads are disabled on a server started without an API key. Send content_base64 or content_text, or restart with --api-key or --allow-local-paths.";
const DOWNLOAD_DIR_DISABLED: &str = "dir / out_dir is disabled on a server started without an API key. Omit it to use the configured download directory, or restart with --api-key or --allow-local-paths.";

pub(super) async fn handle_sites(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SitesQuery>,
) -> Result<Json<Value>, ApiError> {
    let found = cli::discover_sites(
        &state.graph,
        &state.storage,
        q.search.as_deref(),
        q.limit.unwrap_or(50),
        q.refresh,
        q.offline,
        !q.refresh,
    )
    .await
    .map_err(anyhow_api_error)?;
    Ok(Json(json!(found)))
}

pub(super) async fn handle_drives(
    State(state): State<Arc<AppState>>,
    Query(q): Query<DrivesQuery>,
) -> Result<Json<Value>, ApiError> {
    let found = cli::discover_drives(
        &state.graph,
        &state.storage,
        q.site.as_deref(),
        q.refresh,
        q.offline,
        !q.refresh,
    )
    .await
    .map_err(anyhow_api_error)?;
    Ok(Json(json!({
        "drives": found.drives,
        "sites_scanned": found.sites_scanned,
        "sites_failed": found.sites_failed,
        "has_more": found.has_more,
    })))
}

pub(super) async fn handle_list_items(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ListItemsQuery>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        q.drive.as_deref(),
        q.site.as_deref(),
        Persona::detect(),
        q.offline,
    )
    .await
    .map_err(anyhow_api_error)?;
    let target = q.parent_id.as_deref().or(q.path.as_deref());
    let items = cli::fetch_folder_items(
        &state.graph,
        &state.storage,
        &drive.id,
        target,
        q.limit.unwrap_or(100),
        q.refresh,
        q.offline,
        !q.refresh,
    )
    .await
    .map_err(anyhow_api_error)?;
    Ok(Json(json!({ "drive": drive, "items": items })))
}

pub(super) async fn handle_get_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ItemTargetQuery>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        q.drive.as_deref(),
        q.site.as_deref(),
        Persona::detect(),
        q.offline,
    )
    .await
    .map_err(anyhow_api_error)?;
    let item = resolver::resolve_item(&state.graph, &state.storage, &drive.id, &id, q.offline)
        .await
        .map_err(anyhow_api_error)?;
    Ok(Json(json!({ "item": item })))
}

pub(super) async fn handle_item_children(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ListItemsQuery>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        q.drive.as_deref(),
        q.site.as_deref(),
        Persona::detect(),
        q.offline,
    )
    .await
    .map_err(anyhow_api_error)?;
    let items = cli::fetch_folder_items(
        &state.graph,
        &state.storage,
        &drive.id,
        Some(&id),
        q.limit.unwrap_or(100),
        q.refresh,
        q.offline,
        !q.refresh,
    )
    .await
    .map_err(anyhow_api_error)?;
    Ok(Json(
        json!({ "drive_id": drive.id, "parent_id": id, "items": items }),
    ))
}

pub(super) async fn handle_item_content(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ItemTargetQuery>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        q.drive.as_deref(),
        q.site.as_deref(),
        Persona::detect(),
        false,
    )
    .await
    .map_err(anyhow_api_error)?;
    let item = resolver::resolve_item(&state.graph, &state.storage, &drive.id, &id, false)
        .await
        .map_err(anyhow_api_error)?;
    let bytes = state
        .graph
        .download_item_bytes(
            item.effective_drive_id(),
            item.effective_item_id(),
            item.download_url.as_deref(),
            q.max_bytes.unwrap_or(cli::DEFAULT_TEXT_PREVIEW_MAX_BYTES),
        )
        .await
        .map_err(anyhow_api_error)?;
    let content = decode_text_file(&bytes)
        .map_err(|err| ApiError::unsupported_media_type(format!("{err:#}")))?;
    Ok(Json(json!({
        "ok": true,
        "id": item.id,
        "drive_id": item.drive_id,
        "name": item.name,
        "mime_type": item.mime_type,
        "e_tag": item.e_tag,
        "c_tag": item.c_tag,
        "size_bytes": bytes.len(),
        "content": content,
    })))
}

pub(super) async fn handle_item_versions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ItemTargetQuery>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        q.drive.as_deref(),
        q.site.as_deref(),
        Persona::detect(),
        false,
    )
    .await
    .map_err(anyhow_api_error)?;
    let versions = state
        .graph
        .list_item_versions(&drive.id, &id)
        .await
        .map_err(anyhow_api_error)?;
    Ok(Json(
        json!({ "drive_id": drive.id, "item_id": id, "versions": versions }),
    ))
}

pub(super) async fn handle_create_folder(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateFolderBody>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        body.drive.as_deref(),
        body.site.as_deref(),
        Persona::detect(),
        false,
    )
    .await
    .map_err(anyhow_api_error)?;
    let created = state
        .graph
        .create_folder(&drive.id, body.parent_id.as_deref(), &body.name)
        .await
        .map_err(anyhow_api_error)?;
    let storage = state.storage.clone();
    let created_for_db = created.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = storage.upsert_drive_items(std::slice::from_ref(&created_for_db));
    })
    .await;
    Ok(Json(json!({ "item": created })))
}

pub(super) async fn handle_upload(
    State(state): State<Arc<AppState>>,
    Json(body): Json<UploadBody>,
) -> Result<Json<Value>, ApiError> {
    // Checked before anything is resolved: a refused request makes no Graph call.
    if !state.allow_local_paths
        && body
            .local_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
    {
        return Err(ApiError::forbidden(LOCAL_PATH_UPLOAD_DISABLED));
    }
    let if_match = explicit_if_match(body.if_match.as_deref())
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        body.drive.as_deref(),
        body.site.as_deref(),
        Persona::detect(),
        false,
    )
    .await
    .map_err(anyhow_api_error)?;
    let explicit_conflict = match body.conflict_behavior.as_deref() {
        Some(raw) => Some(
            ConflictBehavior::parse_str(raw).map_err(|e| ApiError::bad_request(e.to_string()))?,
        ),
        None => None,
    };

    let uploaded = if let Some(lp) = body
        .local_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let path = PathBuf::from(lp);
        let storage_for_opts = state.storage.clone();
        let drive_id_for_opts = drive.id.clone();
        let parent_id_for_opts = body.parent_id.clone();
        let file_name_for_opts = body.file_name.clone();
        let path_for_opts = path.clone();
        let if_match_for_opts = if_match.clone();
        let mut opts = tokio::task::spawn_blocking(move || {
            cli::resolve_upload_options_for_local_file(
                &storage_for_opts,
                &drive_id_for_opts,
                parent_id_for_opts.as_deref(),
                None,
                file_name_for_opts.as_deref(),
                &path_for_opts,
                if_match_for_opts.as_deref(),
                explicit_conflict,
            )
        })
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
        if let Some(id) = body
            .item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if if_match.is_none() && opts.target_item_id.as_deref() != Some(id) {
                opts.if_match = None;
                opts.expected_c_tag = None;
            }
            opts.target_item_id = Some(id.to_string());
        }
        let item = state
            .graph
            .upload_local_file_with_options(
                &drive.id,
                body.parent_id.as_deref(),
                body.file_name.as_deref(),
                &path,
                &opts,
            )
            .await
            .map_err(anyhow_api_error)?;
        let storage_for_base = state.storage.clone();
        let item_for_base = item.clone();
        let _ = tokio::task::spawn_blocking(move || {
            cli::refresh_download_baseline_after_upload(
                &storage_for_base,
                &path,
                &item_for_base,
                &opts,
            );
        })
        .await;
        item
    } else if let Some(b64) = body.content_base64.as_deref() {
        let name = body
            .file_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ApiError::bad_request("file_name is required with content_base64"))?;
        let bytes = B64_STANDARD
            .decode(b64.trim())
            .map_err(|e| ApiError::bad_request(format!("Invalid base64: {e}")))?;
        let opts = UploadOptions {
            conflict_behavior: explicit_conflict,
            if_match,
            expected_c_tag: None,
            target_item_id: body.item_id.clone(),
        };
        state
            .graph
            .upload_bytes_with_options(
                &drive.id,
                body.parent_id.as_deref(),
                name,
                bytes,
                None,
                &opts,
            )
            .await
            .map_err(anyhow_api_error)?
    } else if let Some(text) = body.content_text {
        let name = body
            .file_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ApiError::bad_request("file_name is required with content_text"))?;
        let opts = UploadOptions {
            conflict_behavior: explicit_conflict,
            if_match,
            expected_c_tag: None,
            target_item_id: body.item_id.clone(),
        };
        state
            .graph
            .upload_bytes_with_options(
                &drive.id,
                body.parent_id.as_deref(),
                name,
                text.into_bytes(),
                Some("text/plain; charset=utf-8"),
                &opts,
            )
            .await
            .map_err(anyhow_api_error)?
    } else {
        return Err(ApiError::bad_request(
            "Provide local_path, content_base64, or content_text",
        ));
    };

    let storage = state.storage.clone();
    let uploaded_for_db = uploaded.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = storage.upsert_drive_items(std::slice::from_ref(&uploaded_for_db));
    })
    .await;
    Ok(Json(json!({ "item": uploaded })))
}

pub(super) async fn handle_patch_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<PatchItemBody>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        body.drive.as_deref(),
        body.site.as_deref(),
        Persona::detect(),
        false,
    )
    .await
    .map_err(anyhow_api_error)?;
    let updated = cli::rename_or_move_item_cached(
        &state.graph,
        &state.storage,
        &drive.id,
        &id,
        None,
        body.name.as_deref(),
        body.parent_id.as_deref(),
    )
    .await
    .map_err(anyhow_api_error)?;
    Ok(Json(json!({ "item": updated })))
}

pub(super) async fn handle_delete_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ItemTargetQuery>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        q.drive.as_deref(),
        q.site.as_deref(),
        Persona::detect(),
        false,
    )
    .await
    .map_err(anyhow_api_error)?;
    state
        .graph
        .delete_item(&drive.id, &id)
        .await
        .map_err(anyhow_api_error)?;
    let storage = state.storage.clone();
    let did = drive.id.clone();
    let iid = id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = storage.delete_drive_item(&did, &iid);
    })
    .await;
    Ok(Json(
        json!({ "ok": true, "deleted": true, "drive_id": drive.id, "item_id": id }),
    ))
}

pub(super) async fn handle_share_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ShareItemBody>,
) -> Result<Json<Value>, ApiError> {
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        body.drive.as_deref(),
        body.site.as_deref(),
        Persona::detect(),
        false,
    )
    .await
    .map_err(anyhow_api_error)?;
    let link = state
        .graph
        .create_share_link(
            &drive.id,
            &id,
            &body.link_type,
            &body.scope,
            body.expires.as_deref(),
        )
        .await
        .map_err(anyhow_api_error)?;
    Ok(Json(json!({ "link": link })))
}

pub(super) async fn handle_recent(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LimitOfflineQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = q.limit.unwrap_or(30);
    let items = if limit == 0 {
        Vec::new()
    } else if q.offline {
        let storage = state.storage.clone();
        tokio::task::spawn_blocking(move || storage.list_recent_items(limit))
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?
            .map_err(anyhow_api_error)?
    } else {
        let live = state
            .graph
            .list_recent_items(limit)
            .await
            .map_err(anyhow_api_error)?;
        let storage = state.storage.clone();
        let live_for_db = live.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = storage.replace_recent_items(&live_for_db);
        })
        .await;
        live
    };
    Ok(Json(json!({ "items": items })))
}

pub(super) async fn handle_shared(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LimitOfflineQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = q.limit.unwrap_or(30);
    let items = if limit == 0 {
        Vec::new()
    } else if q.offline {
        let storage = state.storage.clone();
        tokio::task::spawn_blocking(move || storage.list_shared_items(limit))
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?
            .map_err(anyhow_api_error)?
    } else {
        let live = state
            .graph
            .list_shared_with_me(limit)
            .await
            .map_err(anyhow_api_error)?;
        let storage = state.storage.clone();
        let live_for_db = live.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = storage.replace_shared_items(&live_for_db);
        })
        .await;
        live
    };
    Ok(Json(json!({ "items": items })))
}

pub(super) async fn handle_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Value>, ApiError> {
    let drive_id = if q.drive.is_some() || q.site.is_some() {
        Some(
            resolver::resolve_target_drive(
                &state.graph,
                &state.storage,
                q.drive.as_deref(),
                q.site.as_deref(),
                Persona::detect(),
                !q.remote,
            )
            .await
            .map_err(anyhow_api_error)?
            .id,
        )
    } else {
        None
    };
    let items = cli::search_items_combined(
        &state.graph,
        &state.storage,
        &q.q,
        drive_id.as_deref(),
        q.remote,
        q.limit.unwrap_or(30),
    )
    .await
    .map_err(anyhow_api_error)?;
    Ok(Json(json!({ "query": q.q, "items": items })))
}

pub(super) async fn handle_download(
    State(state): State<Arc<AppState>>,
    Json(body): Json<DownloadBody>,
) -> Result<Json<Value>, ApiError> {
    // Checked before anything is resolved or fetched: a refused request makes no Graph call.
    if !state.allow_local_paths && body.dir.as_deref().is_some_and(|d| !d.trim().is_empty()) {
        return Err(ApiError::forbidden(DOWNLOAD_DIR_DISABLED));
    }
    let target = body
        .item_id
        .as_deref()
        .or(body.path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("item_id or path is required"))?;
    let drive = resolver::resolve_target_drive(
        &state.graph,
        &state.storage,
        body.drive.as_deref(),
        body.site.as_deref(),
        Persona::detect(),
        false,
    )
    .await
    .map_err(anyhow_api_error)?;
    let item = resolver::resolve_item(&state.graph, &state.storage, &drive.id, target, false)
        .await
        .map_err(anyhow_api_error)?;
    let dest_dir = cli::normalize_download_dir(&state.config, body.dir.as_deref());
    let downloaded = state
        .graph
        .download_item_to_file(
            item.effective_drive_id(),
            item.effective_item_id(),
            Some(&item.name),
            item.mime_type.as_deref(),
            item.download_url.as_deref(),
            &dest_dir,
        )
        .await
        .map_err(anyhow_api_error)?;
    let storage = state.storage.clone();
    let downloaded = tokio::task::spawn_blocking(move || {
        let mut dl = downloaded;
        cli::record_download_baseline(&storage, &item, &mut dl);
        dl
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    let value = serde_json::to_value(downloaded).map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(value))
}

pub(super) async fn handle_download_by_id(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(mut body): Json<DownloadBody>,
) -> Result<Json<Value>, ApiError> {
    body.item_id = Some(id);
    handle_download(State(state), Json(body)).await
}
