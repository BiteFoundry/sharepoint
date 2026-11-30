//! Drive file, folder, search, sharing, and version-history MCP tool handlers.

use std::path::PathBuf;

use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine as _};
use serde_json::{json, Value};

use crate::{
    cli,
    config::{AppConfig, Persona},
    graph::{drives::UploadOptions, media::decode_text_file, GraphClient},
    resolver,
    storage::Storage,
};

use super::{
    args::{
        bool_or, conflict_behavior, err_msg, item_target, opt_str, opt_usize, req_str,
        upload_if_match, usize_or, Args,
    },
    context::map_graph_err,
};

pub(super) async fn list_files(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let target = match opt_str(args, "parent_id")? {
        Some(pid) => Some(pid),
        None => opt_str(args, "path")?,
    };
    let limit = usize_or(args, "limit", 100)?;
    let offline = bool_or(args, "offline", false)?;
    let compact = bool_or(args, "compact", false)?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            offline,
        )
        .await,
    )
    .await?;
    let listing = map_graph_err(
        graph,
        cli::fetch_folder_listing(
            graph,
            storage,
            &drive.id,
            target.as_deref(),
            limit,
            false,
            offline,
            false,
        )
        .await,
    )
    .await?;
    Ok(cli::folder_listing_json(&drive, &listing, compact))
}

pub(super) async fn get_file_info(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let item_q = item_target(args)?;
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let offline = bool_or(args, "offline", false)?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            offline,
        )
        .await,
    )
    .await?;
    let item = map_graph_err(
        graph,
        resolver::resolve_item(graph, storage, &drive.id, &item_q, offline).await,
    )
    .await?;
    let compact = bool_or(args, "compact", true)?;
    let fields: Option<Vec<String>> = match args.get("fields") {
        None | Some(Value::Null) => None,
        Some(val) => {
            let parsed = serde_json::from_value::<Vec<String>>(val.clone())
                .map_err(|_| "fields must be an array of field names".to_string())?;
            let cleaned: Vec<String> = parsed
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        }
    };
    if let Some(requested) = fields {
        return Ok(cli::file_info_fields_json(&item, &requested));
    }
    Ok(cli::file_info_json(
        &item,
        !compact,
        cli::DetailHint::Mcp,
        false,
    ))
}

pub(super) async fn read_text_file(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let item_q = item_target(args)?;
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let max_bytes = usize_or(args, "max_bytes", cli::DEFAULT_TEXT_PREVIEW_MAX_BYTES)?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            false,
        )
        .await,
    )
    .await?;
    let item = map_graph_err(
        graph,
        resolver::resolve_item(graph, storage, &drive.id, &item_q, false).await,
    )
    .await?;
    if item.is_folder {
        return Err(format!("'{}' is a folder, not a file.", item.name));
    }
    let bytes = map_graph_err(
        graph,
        graph
            .download_item_bytes(
                item.effective_drive_id(),
                item.effective_item_id(),
                item.download_url.as_deref(),
                max_bytes,
            )
            .await,
    )
    .await?;
    Ok(json!({
        "ok": true,
        "id": item.id,
        "drive_id": item.drive_id,
        "name": item.name,
        "mime_type": item.mime_type,
        "e_tag": item.e_tag,
        "c_tag": item.c_tag,
        "size_bytes": bytes.len(),
        "content": decode_text_file(&bytes).map_err(|err| format!("{err:#}"))?,
    }))
}

pub(super) async fn download_file(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let item_q = item_target(args)?;
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let dir = match opt_str(args, "dir")? {
        Some(d) => Some(d),
        None => opt_str(args, "out_dir")?,
    };
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            false,
        )
        .await,
    )
    .await?;
    let item = map_graph_err(
        graph,
        resolver::resolve_item(graph, storage, &drive.id, &item_q, false).await,
    )
    .await?;
    let dest_dir = cli::normalize_download_dir(config, dir.as_deref());
    let mut downloaded = map_graph_err(
        graph,
        graph
            .download_item_to_file(
                item.effective_drive_id(),
                item.effective_item_id(),
                Some(&item.name),
                item.mime_type.as_deref(),
                item.download_url.as_deref(),
                &dest_dir,
            )
            .await,
    )
    .await?;
    cli::record_download_baseline(storage, &item, &mut downloaded);
    serde_json::to_value(downloaded).map_err(|e| e.to_string())
}

pub(super) async fn upload_file(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let parent_id = opt_str(args, "parent_id")?;
    let file_name = opt_str(args, "file_name")?;
    let target_item_id = opt_str(args, "item_id")?;
    let if_match = upload_if_match(args)?;
    let explicit_conflict = conflict_behavior(args)?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            false,
        )
        .await,
    )
    .await?;
    let (resolved_parent_id, resolved_parent_path) = match parent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "/" && *s != "root")
    {
        Some(p) if p.starts_with('/') || p.contains('/') => {
            let folder = map_graph_err(
                graph,
                resolver::resolve_item_for_write(graph, storage, &drive.id, p).await,
            )
            .await?;
            (Some(folder.id.clone()), Some(folder.display_path()))
        }
        Some(pid) => (Some(pid.to_string()), None),
        None => (None, Some(String::new())),
    };

    let uploaded = if let Some(lp) = opt_str(args, "local_path")? {
        let path = PathBuf::from(lp);
        let mut opts = cli::resolve_upload_options_for_local_file(
            storage,
            &drive.id,
            resolved_parent_id.as_deref(),
            resolved_parent_path.as_deref(),
            file_name.as_deref(),
            &path,
            if_match.as_deref(),
            explicit_conflict,
        );
        if let Some(explicit_id) = target_item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if if_match
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
                && opts.target_item_id.as_deref() != Some(explicit_id)
            {
                opts.if_match = None;
                opts.expected_c_tag = None;
            }
            opts.target_item_id = Some(explicit_id.to_string());
        }
        let item = map_graph_err(
            graph,
            graph
                .upload_local_file_with_options(
                    &drive.id,
                    resolved_parent_id.as_deref(),
                    file_name.as_deref(),
                    &path,
                    &opts,
                )
                .await,
        )
        .await?;
        cli::refresh_download_baseline_after_upload(storage, &path, &item, &opts);
        item
    } else if let Some(b64) = opt_str(args, "content_base64")? {
        let name =
            file_name.ok_or_else(|| "file_name is required with content_base64".to_string())?;
        let bytes = B64_STANDARD
            .decode(b64.trim())
            .map_err(|e| format!("Invalid base64: {e}"))?;
        let opts = UploadOptions {
            conflict_behavior: explicit_conflict,
            if_match,
            expected_c_tag: None,
            target_item_id,
        };
        map_graph_err(
            graph,
            graph
                .upload_bytes_with_options(
                    &drive.id,
                    resolved_parent_id.as_deref(),
                    &name,
                    bytes,
                    None,
                    &opts,
                )
                .await,
        )
        .await?
    } else if let Some(text) = args.optional_text("content_text").map_err(err_msg)? {
        let name =
            file_name.ok_or_else(|| "file_name is required with content_text".to_string())?;
        let opts = UploadOptions {
            conflict_behavior: explicit_conflict,
            if_match,
            expected_c_tag: None,
            target_item_id,
        };
        map_graph_err(
            graph,
            graph
                .upload_bytes_with_options(
                    &drive.id,
                    resolved_parent_id.as_deref(),
                    &name,
                    text.into_bytes(),
                    Some("text/plain; charset=utf-8"),
                    &opts,
                )
                .await,
        )
        .await?
    } else {
        return Err("Provide local_path, content_base64, or content_text".to_string());
    };
    let _ = storage.upsert_drive_items(std::slice::from_ref(&uploaded));
    Ok(json!({ "item": uploaded }))
}

pub(super) async fn create_folder(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let name = req_str(args, "name")?;
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let parent_id = opt_str(args, "parent_id")?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            false,
        )
        .await,
    )
    .await?;
    let resolved_parent_id = match parent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "/" && !s.eq_ignore_ascii_case("root"))
    {
        Some(p) if p.starts_with('/') || p.contains('/') => {
            let folder = map_graph_err(
                graph,
                resolver::resolve_item_for_write(graph, storage, &drive.id, p).await,
            )
            .await?;
            Some(folder.id)
        }
        Some(pid) => Some(pid.to_string()),
        None => None,
    };
    let folder = map_graph_err(
        graph,
        graph
            .create_folder(&drive.id, resolved_parent_id.as_deref(), &name)
            .await,
    )
    .await?;
    let _ = storage.upsert_drive_items(std::slice::from_ref(&folder));
    Ok(json!({ "item": folder }))
}

pub(super) async fn move_or_rename_item(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let item_q = item_target(args)?;
    let new_name = match opt_str(args, "new_name")? {
        Some(n) => Some(n),
        None => opt_str(args, "name")?,
    };
    let new_parent_id = match opt_str(args, "new_parent_id")? {
        Some(p) => Some(p),
        None => opt_str(args, "parent_id")?,
    };
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            false,
        )
        .await,
    )
    .await?;
    let item_fut = resolver::resolve_item_for_write(graph, storage, &drive.id, &item_q);
    let parent_fut = async {
        match new_parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) if p == "/" || p.eq_ignore_ascii_case("root") => Ok(Some("root".to_string())),
            Some(p) if p.starts_with('/') || p.contains('/') => {
                resolver::resolve_item_for_write(graph, storage, &drive.id, p)
                    .await
                    .map(|folder| Some(folder.id))
            }
            Some(pid) => Ok(Some(pid.to_string())),
            None => Ok(None),
        }
    };
    let (item_res, parent_res) = tokio::join!(item_fut, parent_fut);
    let item = map_graph_err(graph, item_res).await?;
    let resolved_parent_id = map_graph_err(graph, parent_res).await?;
    let updated = map_graph_err(
        graph,
        cli::rename_or_move_item_cached(
            graph,
            storage,
            &drive.id,
            &item.id,
            Some(&item),
            new_name.as_deref(),
            resolved_parent_id.as_deref(),
        )
        .await,
    )
    .await?;
    Ok(json!({ "item": updated }))
}

pub(super) async fn delete_item(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    args.required_true("confirm")
        .map_err(|_| "delete_item requires confirm: true".to_string())?;
    let item_q = item_target(args)?;
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            false,
        )
        .await,
    )
    .await?;
    let item = map_graph_err(
        graph,
        resolver::resolve_item_for_write(graph, storage, &drive.id, &item_q).await,
    )
    .await?;
    map_graph_err(graph, graph.delete_item(&drive.id, &item.id).await).await?;
    let _ = storage.delete_drive_item(&drive.id, &item.id);
    Ok(json!({
        "ok": true,
        "deleted": true,
        "drive_id": drive.id,
        "item_id": item.id,
        "name": item.name,
    }))
}

pub(super) async fn search_files(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let query = req_str(args, "query")?;
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let remote = bool_or(args, "remote", true)?;
    let limit = usize_or(args, "limit", 30)?;
    let drive_id = if drive_q.is_some() || site_q.is_some() {
        Some(
            map_graph_err(
                graph,
                resolver::resolve_target_drive(
                    graph,
                    storage,
                    drive_q.as_deref(),
                    site_q.as_deref(),
                    persona,
                    !remote,
                )
                .await,
            )
            .await?
            .id,
        )
    } else {
        None
    };
    let items = map_graph_err(
        graph,
        cli::search_items_combined(graph, storage, &query, drive_id.as_deref(), remote, limit)
            .await,
    )
    .await?;
    Ok(json!({ "query": query, "items": items }))
}

pub(super) async fn create_share_link(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let item_q = item_target(args)?;
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let link_type = opt_str(args, "type")?.unwrap_or_else(|| "view".to_string());
    let scope = opt_str(args, "scope")?.unwrap_or_else(|| "organization".to_string());
    let expires = opt_str(args, "expires")?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            false,
        )
        .await,
    )
    .await?;
    let item = map_graph_err(
        graph,
        resolver::resolve_item(graph, storage, &drive.id, &item_q, false).await,
    )
    .await?;
    let link = map_graph_err(
        graph,
        graph
            .create_share_link(
                item.effective_drive_id(),
                item.effective_item_id(),
                &link_type,
                &scope,
                expires.as_deref(),
            )
            .await,
    )
    .await?;
    Ok(json!({ "link": link }))
}

pub(super) async fn list_recent(
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value, String> {
    let limit = usize_or(args, "limit", 30)?;
    let offline = bool_or(args, "offline", false)?;
    let items = if limit == 0 {
        Vec::new()
    } else if offline {
        storage
            .list_recent_items(limit)
            .map_err(|e| e.to_string())?
    } else {
        let live = map_graph_err(graph, graph.list_recent_items(limit).await).await?;
        let _ = storage.replace_recent_items(&live);
        live
    };
    Ok(json!({ "items": items }))
}

pub(super) async fn list_shared_with_me(
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value, String> {
    let limit = usize_or(args, "limit", 30)?;
    let offline = bool_or(args, "offline", false)?;
    let items = if limit == 0 {
        Vec::new()
    } else if offline {
        storage
            .list_shared_items(limit)
            .map_err(|e| e.to_string())?
    } else {
        let live = map_graph_err(graph, graph.list_shared_with_me(limit).await).await?;
        let _ = storage.replace_shared_items(&live);
        live
    };
    Ok(json!({ "items": items }))
}

pub(super) async fn list_versions(
    graph: &GraphClient,
    storage: &Storage,
    persona: Persona,
    args: &Args<'_>,
) -> Result<Value, String> {
    let item_q = item_target(args)?;
    let limit = opt_usize(args, "limit")?;
    let drive_q = opt_str(args, "drive")?;
    let site_q = opt_str(args, "site")?;
    let drive = map_graph_err(
        graph,
        resolver::resolve_target_drive(
            graph,
            storage,
            drive_q.as_deref(),
            site_q.as_deref(),
            persona,
            false,
        )
        .await,
    )
    .await?;
    let item = map_graph_err(
        graph,
        resolver::resolve_item(graph, storage, &drive.id, &item_q, false).await,
    )
    .await?;
    let page = map_graph_err(
        graph,
        graph
            .list_item_versions_page(item.effective_drive_id(), item.effective_item_id(), limit)
            .await,
    )
    .await?;
    Ok(json!({
        "item_id": item.id,
        "drive_id": item.drive_id,
        "versions": page.versions,
        "returned": page.versions.len(),
        "has_more": page.has_more,
    }))
}
