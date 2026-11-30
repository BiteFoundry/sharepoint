use serde_json::{json, Value};

use crate::{
    cli,
    config::Persona,
    graph::{media::decode_text_file, GraphClient},
    resolver,
    storage::Storage,
};

use super::super::{
    args::{bool_or, item_target, opt_str, opt_usize, req_str, usize_or, Args},
    context::map_graph_err,
};

pub(in crate::mcp) async fn list_files(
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

pub(in crate::mcp) async fn get_file_info(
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

pub(in crate::mcp) async fn read_text_file(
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

pub(in crate::mcp) async fn search_files(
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

pub(in crate::mcp) async fn list_recent(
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

pub(in crate::mcp) async fn list_shared_with_me(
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

pub(in crate::mcp) async fn list_versions(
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
