//! Model Context Protocol (MCP) server over stdio (newline-delimited JSON-RPC 2.0)
//! exposing OneDrive & SharePoint agent tools.

mod args;
mod catalog;
mod files;
mod sites;

#[cfg(test)]
mod tests;

use std::io::Write;

use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};

use crate::{
    cli,
    config::{AppConfig, Persona},
    graph::GraphClient,
    storage::Storage,
};

pub use self::catalog::tool_catalog;
use self::args::Args;

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";
const SERVER_NAME: &str = "sharepoint";
const MAX_RPC_LINE_BYTES: usize = 8 * 1024 * 1024;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;

enum BoundedLine {
    Eof,
    Line(String),
    TooLong,
}

async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    let mut buf = Vec::new();
    let mut oversized = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if oversized {
                return Ok(BoundedLine::TooLong);
            }
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            let s = String::from_utf8(buf)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            return Ok(BoundedLine::Line(s));
        }

        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !oversized {
                if buf.len() + pos > max_bytes {
                    oversized = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(&available[..pos]);
                }
            }
            reader.consume(pos + 1);
            if oversized {
                return Ok(BoundedLine::TooLong);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            let s = String::from_utf8(buf)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            return Ok(BoundedLine::Line(s));
        } else {
            if !oversized {
                if buf.len() + available.len() > max_bytes {
                    oversized = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(available);
                }
            }
            let len = available.len();
            reader.consume(len);
        }
    }
}

pub async fn run(config: AppConfig, graph: GraphClient, storage: Storage) -> Result<()> {
    eprintln!(
        "{SERVER_NAME} MCP server ready (protocol {LATEST_PROTOCOL_VERSION}, user_id={})",
        graph.my_user_id().unwrap_or("unknown")
    );

    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = std::io::stdout();

    loop {
        match read_line_bounded(&mut reader, MAX_RPC_LINE_BYTES).await? {
            BoundedLine::Eof => break,
            BoundedLine::TooLong => {
                let err = error_response(
                    Value::Null,
                    INVALID_REQUEST,
                    format!(
                        "invalid request: line exceeds {} MiB limit",
                        MAX_RPC_LINE_BYTES / (1024 * 1024)
                    ),
                );
                stdout.write_all(encode_message(&err).as_bytes())?;
                stdout.flush()?;
            }
            BoundedLine::Line(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(response) = handle_rpc_line(&config, &graph, &storage, trimmed).await {
                    stdout.write_all(encode_message(&response).as_bytes())?;
                    stdout.flush()?;
                }
            }
        }
    }

    eprintln!("{SERVER_NAME} MCP server: stdin closed, shutting down");
    Ok(())
}

pub async fn handle_rpc_line(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    line: &str,
) -> Option<Value> {
    let message = match parse_message(line) {
        Ok(msg) => msg,
        Err(err_resp) => return Some(err_resp),
    };

    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let has_id = message.get("id").is_some();

    if method.starts_with("notifications/") || !has_id {
        return None;
    }

    match method {
        "initialize" => Some(success_response(id, initialize_result(&message))),
        "ping" => Some(success_response(id, json!({}))),
        "tools/list" => Some(success_response(id, json!({ "tools": tool_catalog() }))),
        "tools/call" => {
            let name = message
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let arguments = message
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let outcome = call_tool(config, graph, storage, name, &arguments).await;
            Some(success_response(id, tool_result(outcome)))
        }
        _ => Some(error_response(
            id,
            METHOD_NOT_FOUND,
            format!("method not found: {method}"),
        )),
    }
}

pub(super) async fn map_graph_err<T>(graph: &GraphClient, res: Result<T>) -> Result<T, String> {
    match res {
        Ok(val) => Ok(val),
        Err(err) => Err(format!(
            "{:#}",
            cli::wrap_graph_permission_error(graph, err).await
        )),
    }
}

async fn call_tool(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    name: &str,
    raw_args: &Value,
) -> Result<Value, String> {
    let args = Args::new(raw_args);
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

fn initialize_result(req: &Value) -> Value {
    let client_ver = req
        .pointer("/params/protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(LATEST_PROTOCOL_VERSION);
    let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&client_ver) {
        client_ver
    } else {
        LATEST_PROTOCOL_VERSION
    };
    json!({
        "protocolVersion": negotiated,
        "capabilities": {
            "tools": { "listChanged": false }
        },
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

fn parse_message(line: &str) -> Result<Value, Value> {
    let val: Value = serde_json::from_str(line)
        .map_err(|e| error_response(Value::Null, PARSE_ERROR, format!("parse error: {e}")))?;
    if !val.is_object() {
        return Err(error_response(
            Value::Null,
            INVALID_REQUEST,
            "invalid request: expected JSON object",
        ));
    }
    Ok(val)
}

fn success_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn error_response(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

fn tool_result(outcome: Result<Value, String>) -> Value {
    match outcome {
        Ok(val) => json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string(&val).unwrap_or_else(|_| val.to_string()),
            }],
            "structuredContent": val,
            "isError": false,
        }),
        Err(msg) => json!({
            "content": [{
                "type": "text",
                "text": msg,
            }],
            "isError": true,
        }),
    }
}

fn encode_message(val: &Value) -> String {
    let mut s = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string());
    s.push('\n');
    s
}
