#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod auth;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod graph;
pub mod img_preview;
pub mod mcp;
pub mod models;
pub mod net;
pub mod ops;
pub mod resolver;
pub mod safe_text;
pub mod serve;
pub mod storage;
pub mod sync;
pub mod tui;
pub mod ui;
pub mod updater;
