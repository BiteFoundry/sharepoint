//! Model Context Protocol (MCP) server over stdio (newline-delimited JSON-RPC 2.0)
//! exposing OneDrive & SharePoint agent tools via [`bitefoundry_mcp`].

mod args;
mod catalog;
mod context;
mod files;
mod sites;

#[cfg(test)]
mod tests;

use anyhow::Result;
use bitefoundry_mcp::{
    handle_json_line, run_stdio, BoxFuture, McpError, McpHandler, McpServerConfig, McpToolDef,
    ReadOnlyPolicy, ToolCallOutput, LATEST_PROTOCOL_VERSION,
};
#[cfg(test)]
use bitefoundry_mcp::{
    read_line_bounded, truncate_output_chars, validate_schema_additional_properties, BoundedLine,
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR,
};
use serde_json::Value;

use crate::{
    config::{AppConfig, Persona},
    graph::GraphClient,
    storage::Storage,
};

pub use self::catalog::tool_catalog;
use self::{
    args::{err_msg, Args},
    catalog::tool_defs,
};

const SERVER_NAME: &str = "sharepoint";

fn server_config() -> McpServerConfig {
    McpServerConfig::new(SERVER_NAME, env!("CARGO_PKG_VERSION"))
}

struct SharepointMcpHandler {
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    tools: Vec<McpToolDef>,
}

impl SharepointMcpHandler {
    fn new(config: AppConfig, graph: GraphClient, storage: Storage) -> Self {
        Self {
            config,
            graph,
            storage,
            tools: tool_defs(),
        }
    }
}

impl McpHandler for SharepointMcpHandler {
    fn tools(&self) -> &[McpToolDef] {
        &self.tools
    }

    fn call_tool<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
    ) -> BoxFuture<'a, Result<ToolCallOutput, McpError>> {
        Box::pin(async move {
            let outcome =
                call_tool(&self.config, &self.graph, &self.storage, name, &arguments).await;
            Ok(to_tool_output(outcome))
        })
    }
}

/// Runs the stdio MCP server until stdin reaches EOF.
pub async fn run(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    read_only: bool,
    max_output_chars: usize,
) -> Result<()> {
    eprintln!(
        "{SERVER_NAME} MCP server ready (protocol {LATEST_PROTOCOL_VERSION}, user_id={})",
        graph.my_user_id().unwrap_or("unknown")
    );
    let handler = SharepointMcpHandler::new(config, graph, storage);
    let server = server_config()
        .with_read_only(read_only)
        .with_read_only_policy(ReadOnlyPolicy::HideFromListAndReject)
        .with_max_output_chars(max_output_chars);
    run_stdio(server, handler).await?;
    eprintln!("{SERVER_NAME} MCP server: stdin closed, shutting down");
    Ok(())
}

/// Single-line JSON-RPC handler exposed for deterministic unit & integration testing.
pub async fn handle_rpc_line(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    line: &str,
) -> Option<Value> {
    let handler = SharepointMcpHandler::new(config.clone(), graph.clone(), storage.clone());
    let resp = handle_json_line(line, &server_config(), &handler).await?;
    serde_json::from_str(&resp).ok()
}

async fn call_tool(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    name: &str,
    raw_args: &Value,
) -> Result<Value, String> {
    let args = Args::new(raw_args).map_err(err_msg)?;
    let persona = Persona::detect();

    match name {
        "whoami" => sites::whoami(config, graph, persona).await,
        "list_sites" => sites::list_sites(graph, storage, &args).await,
        "list_drives" => sites::list_drives(graph, storage, &args).await,
        "list_lists" => sites::list_lists(graph, &args).await,
        "list_items" => sites::list_items(graph, &args).await,
        "list_columns" => sites::list_columns(graph, &args).await,
        "update_list_item_field" => sites::update_list_item_field(graph, &args).await,
        "list_files" => files::list_files(graph, storage, persona, &args).await,
        "get_file_info" => files::get_file_info(graph, storage, persona, &args).await,
        "read_text_file" => files::read_text_file(graph, storage, persona, &args).await,
        "download_file" => files::download_file(config, graph, storage, persona, &args).await,
        "upload_file" => files::upload_file(graph, storage, persona, &args).await,
        "create_folder" => files::create_folder(graph, storage, persona, &args).await,
        "move_or_rename_item" => files::move_or_rename_item(graph, storage, persona, &args).await,
        "delete_item" => files::delete_item(graph, storage, persona, &args).await,
        "search_files" => files::search_files(graph, storage, persona, &args).await,
        "create_share_link" => files::create_share_link(graph, storage, persona, &args).await,
        "list_recent" => files::list_recent(graph, storage, &args).await,
        "list_shared_with_me" => files::list_shared_with_me(graph, storage, &args).await,
        "list_versions" => files::list_versions(graph, storage, persona, &args).await,
        other => Err(format!("unknown tool: {other}")),
    }
}

fn to_tool_output(outcome: Result<Value, String>) -> ToolCallOutput {
    match outcome {
        Ok(val) => ToolCallOutput::json_structured(&val)
            .unwrap_or_else(|_| ToolCallOutput::text(val.to_string()).with_structured_content(val)),
        Err(msg) => ToolCallOutput::error(msg),
    }
}
