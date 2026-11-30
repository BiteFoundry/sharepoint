//! SharePoint-specific argument extraction helpers backed by [`bitefoundry_mcp::Args`].

pub(super) use bitefoundry_mcp::Args;
use bitefoundry_mcp::McpError;
use serde_json::Value;

use crate::graph::drives::{explicit_if_match, ConflictBehavior};

pub(super) fn err_msg(err: McpError) -> String {
    match err {
        McpError::InvalidParams(msg) => {
            if let Some(rest) = msg.strip_prefix('\'') {
                if let Some((key, tail)) = rest.split_once('\'') {
                    return format!("{key}{tail}");
                }
            }
            msg
        }
        other => other.to_string(),
    }
}

pub(super) fn opt_str(args: &Args<'_>, key: &str) -> Result<Option<String>, String> {
    args.optional_str(key).map_err(err_msg)
}

pub(super) fn req_str(args: &Args<'_>, key: &str) -> Result<String, String> {
    args.required_str(key).map_err(err_msg)
}

pub(super) fn item_target(args: &Args<'_>) -> Result<String, String> {
    if let Some(id) = opt_str(args, "item_id")? {
        return Ok(id);
    }
    if let Some(path) = opt_str(args, "path")? {
        return Ok(path);
    }
    Err("item_id or path is required".to_string())
}

pub(super) fn bool_or(args: &Args<'_>, key: &str, default: bool) -> Result<bool, String> {
    Ok(args.optional_bool(key).map_err(err_msg)?.unwrap_or(default))
}

pub(super) fn usize_or(args: &Args<'_>, key: &str, default: usize) -> Result<usize, String> {
    Ok(args
        .optional_usize(key)
        .map_err(err_msg)?
        .unwrap_or(default))
}

pub(super) fn opt_usize(args: &Args<'_>, key: &str) -> Result<Option<usize>, String> {
    args.optional_usize(key).map_err(err_msg)
}

pub(super) fn upload_if_match(args: &Args<'_>) -> Result<Option<String>, String> {
    match args.get("if_match") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            explicit_if_match(Some(raw.as_str())).map_err(|e| e.to_string())
        }
        Some(_) => Err("if_match must be a string ETag".to_string()),
    }
}

pub(super) fn conflict_behavior(args: &Args<'_>) -> Result<Option<ConflictBehavior>, String> {
    let raw = match opt_str(args, "conflict_behavior")? {
        Some(v) => Some(v),
        None => opt_str(args, "conflict")?,
    };
    match raw {
        Some(raw) => Ok(Some(
            ConflictBehavior::parse_str(&raw).map_err(|e| e.to_string())?,
        )),
        None => Ok(None),
    }
}
