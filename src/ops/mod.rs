//! Shared domain operations used across CLI, HTTP API, MCP, and TUI layers.

pub mod drive;

pub use drive::{
    record_download_baseline, refresh_download_baseline_after_upload, rename_or_move_item_cached,
    resolve_upload_options_for_local_file, search_items_combined, DEFAULT_TEXT_PREVIEW_MAX_BYTES,
};
