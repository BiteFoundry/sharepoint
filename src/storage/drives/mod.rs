//! SQLite persistence for SharePoint sites, drives, drive items (with FTS5 sync),
//! recent/shared lists, pinned sites/folders, and sync cursors.

mod delta;
mod items_read;
mod items_write;
mod sites;
mod state;

pub use delta::{apply_delta_page, replace_drive_items_from_resync, DeltaApplyOutcome};
pub(crate) use items_read::map_drive_item_row;
pub use items_read::{
    get_drive_item, get_drive_item_by_id_any_drive, get_drive_item_by_path,
    has_cached_child_for_parent, has_nested_drive_items, list_folder_children,
};
pub use items_write::{
    delete_drive_item, replace_folder_children, replace_folder_children_by_path,
    upsert_drive_item_after_move, upsert_drive_items,
};
pub use sites::{
    list_drives, list_sites, upsert_drives, upsert_sites, upsert_sites_with_follow_state,
};
pub use state::{
    delete_sync_cursor, get_download_baseline, get_sync_cursor, list_named_items, list_pins,
    normalize_local_baseline_path, remove_pin, replace_named_item_list,
    update_download_baseline_if_same_item, upsert_download_baseline, upsert_pin,
    upsert_sync_cursor,
};
