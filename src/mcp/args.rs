//! Shared argument extraction helpers for MCP tool calls.

use serde_json::Value;

use crate::graph::drives::{explicit_if_match, ConflictBehavior};

pub(super) struct Args<'a>(&'a Value);

impl<'a> Args<'a> {
    pub(super) fn new(raw: &'a Value) -> Self {
        Self(raw)
    }

    pub(super) fn raw(&self) -> &'a Value {
        self.0
    }

    pub(super) fn get(&self, key: &str) -> Option<&'a Value> {
        self.0.get(key)
    }

    pub(super) fn str(&self, key: &str) -> Option<String> {
        self.0
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    pub(super) fn required_str(&self, key: &str) -> Result<String, String> {
        self.str(key).ok_or_else(|| format!("{key} is required"))
    }

    pub(super) fn item_target(&self) -> Result<String, String> {
        self.str("item_id")
            .or_else(|| self.str("path"))
            .ok_or_else(|| "item_id or path is required".to_string())
    }

    pub(super) fn bool(&self, key: &str) -> bool {
        self.0.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    pub(super) fn bool_or(&self, key: &str, default: bool) -> bool {
        self.0.get(key).and_then(Value::as_bool).unwrap_or(default)
    }

    pub(super) fn usize(&self, key: &str, default: usize) -> Result<usize, String> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(default),
            Some(v) => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| format!("{key} must be a non-negative integer")),
        }
    }

    pub(super) fn optional_usize(&self, key: &str) -> Result<Option<usize>, String> {
        self.0
            .get(key)
            .map(|value| {
                value
                    .as_u64()
                    .and_then(|limit| usize::try_from(limit).ok())
                    .ok_or_else(|| format!("{key} must be a non-negative integer"))
            })
            .transpose()
    }

    pub(super) fn upload_if_match(&self) -> Result<Option<String>, String> {
        match self.0.get("if_match") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(raw)) => {
                explicit_if_match(Some(raw.as_str())).map_err(|e| e.to_string())
            }
            Some(_) => Err("if_match must be a string ETag".to_string()),
        }
    }

    pub(super) fn conflict_behavior(&self) -> Result<Option<ConflictBehavior>, String> {
        match self
            .str("conflict_behavior")
            .or_else(|| self.str("conflict"))
        {
            Some(raw) => Ok(Some(
                ConflictBehavior::parse_str(&raw).map_err(|e| e.to_string())?,
            )),
            None => Ok(None),
        }
    }
}
