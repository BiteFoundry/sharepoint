//! Identity, site, drive, and SharePoint Lists MCP tool handlers.

use serde_json::{json, Value};

use crate::{
    auth::diagnose_access_token_scopes,
    cli,
    config::{AppConfig, Persona},
    graph::GraphClient,
    storage::Storage,
};

use super::{
    args::{bool_or, opt_str, req_str, usize_or, Args},
    context::map_graph_err,
};

pub(super) async fn whoami(
    config: &AppConfig,
    graph: &GraphClient,
    persona: Persona,
) -> Result<Value, String> {
    let tokens = graph.auth().current_tokens().await;
    let source = cli::auth_source_label(tokens.as_ref(), config);
    let Some(tok) = tokens else {
        return Ok(json!({
            "authenticated": false,
            "persona": persona.as_str(),
            "auth_source": source,
        }));
    };
    let diag = diagnose_access_token_scopes(&tok.access_token);
    Ok(json!({
        "authenticated": true,
        "persona": persona.as_str(),
        "user_id": tok.user_id,
        "display_name": tok.user_display_name,
        "email": tok.user_email,
        "auth_mode": tok.auth_mode,
        "auth_source": source,
        "scope_diagnostics": diag,
    }))
}

pub(super) async fn list_sites(
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value, String> {
    let search = opt_str(args, "search")?;
    let limit = usize_or(args, "limit", 50)?;
    let offline = bool_or(args, "offline", false)?;
    let sites = map_graph_err(
        graph,
        cli::fetch_sites(
            graph,
            storage,
            search.as_deref(),
            limit,
            false,
            offline,
            false,
        )
        .await,
    )
    .await?;
    Ok(json!({ "sites": sites }))
}

pub(super) async fn list_drives(
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value, String> {
    let site = opt_str(args, "site")?;
    let offline = bool_or(args, "offline", false)?;
    let found = map_graph_err(
        graph,
        cli::discover_drives(graph, storage, site.as_deref(), false, offline, false).await,
    )
    .await?;
    Ok(json!({
        "drives": found.drives,
        "returned": found.drives.len(),
        "sites_scanned": found.sites_scanned,
        "sites_failed": found.sites_failed,
        "has_more": found.has_more,
    }))
}

pub(super) async fn list_lists(graph: &GraphClient, args: &Args<'_>) -> Result<Value, String> {
    let site_id = req_str(args, "site_id")?;
    let lists = map_graph_err(graph, graph.list_lists(&site_id).await).await?;
    Ok(json!({
        "lists": lists,
        "returned": lists.len(),
    }))
}

pub(super) async fn list_items(graph: &GraphClient, args: &Args<'_>) -> Result<Value, String> {
    let site_id = req_str(args, "site_id")?;
    let list_id = req_str(args, "list_id")?;
    let fields = match args.get("fields") {
        Some(fields) => serde_json::from_value::<Vec<String>>(fields.clone())
            .map_err(|_| "fields must be an array of internal column names".to_string())?,
        None => Vec::new(),
    };
    let cursor = match args.get("cursor") {
        None => None,
        Some(Value::String(cursor)) => Some(cursor.as_str()),
        Some(_) => return Err("cursor must be a string".to_string()),
    };
    let limit = match args.get("limit") {
        None => 50,
        Some(_) if cursor.is_some() => {
            return Err(
                "cursor and limit cannot be combined; a cursor keeps the first page's size"
                    .to_string(),
            )
        }
        Some(value) => match value.as_u64() {
            Some(limit @ 1..=200) => limit as usize,
            _ => return Err("limit must be an integer from 1 to 200".to_string()),
        },
    };
    let page = map_graph_err(
        graph,
        graph
            .list_items_page(&site_id, &list_id, &fields, limit, cursor)
            .await,
    )
    .await?;
    Ok(json!({
        "items": page.items,
        "returned": page.items.len(),
        "has_more": page.next_cursor.is_some(),
        "next_cursor": page.next_cursor,
    }))
}

pub(super) async fn list_columns(graph: &GraphClient, args: &Args<'_>) -> Result<Value, String> {
    let site_id = req_str(args, "site_id")?;
    let list_id = req_str(args, "list_id")?;
    let columns = map_graph_err(graph, graph.list_columns(&site_id, &list_id).await).await?;
    Ok(json!({ "columns": columns }))
}

pub(super) async fn update_list_item_field(
    graph: &GraphClient,
    args: &Args<'_>,
) -> Result<Value, String> {
    let site_id = req_str(args, "site_id")?;
    let list_id = req_str(args, "list_id")?;
    let item_id = req_str(args, "item_id")?;
    let field = req_str(args, "field")?;
    let value = args
        .get("value")
        .cloned()
        .ok_or_else(|| "value is required".to_string())?;
    let if_match = args
        .get("if_match")
        .map(|tag| {
            tag.as_str()
                .ok_or_else(|| "if_match must be an ETag string".to_string())
        })
        .transpose()?;
    let update = map_graph_err(
        graph,
        graph
            .update_list_item_field(&site_id, &list_id, &item_id, &field, value, if_match)
            .await,
    )
    .await?;
    Ok(json!(update))
}
