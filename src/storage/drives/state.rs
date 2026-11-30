use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use super::{
    items_read::{map_drive_item_row, normalize_parent_path},
    items_write::upsert_drive_items,
};
use crate::models::{DownloadBaseline, DriveItem, PinnedTarget, SyncCursor};

// ---------------------------------------------------------------------------
// Recent & Shared Item Lists
// ---------------------------------------------------------------------------

pub fn replace_named_item_list(
    conn: &mut Connection,
    list_kind: &str,
    items: &[DriveItem],
) -> Result<()> {
    upsert_drive_items(conn, items)?;
    let tx = conn.transaction()?;
    {
        tx.execute(
            "DELETE FROM drive_item_lists WHERE list_kind = ?1",
            [list_kind],
        )?;
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO drive_item_lists (list_kind, position, drive_id, item_id) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (idx, item) in items.iter().enumerate() {
            stmt.execute(params![list_kind, idx as i64, item.drive_id, item.id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn list_named_items(
    conn: &Connection,
    list_kind: &str,
    limit: usize,
) -> Result<Vec<DriveItem>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let sql = "
        SELECT d.drive_id, d.id, d.parent_id, d.parent_path, d.name, d.size, d.is_folder, d.child_count,
               d.mime_type, d.web_url, d.download_url, d.e_tag, d.c_tag, d.created_at, d.last_modified_at,
               d.created_by, d.last_modified_by, d.shared_scope, d.remote_drive_id, d.remote_item_id
        FROM drive_item_lists l
        JOIN drive_items d ON d.drive_id = l.drive_id AND d.id = l.item_id
        WHERE l.list_kind = ?1
        ORDER BY l.position ASC
        LIMIT ?2
        ";
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt.query_map(params![list_kind, limit as i64], map_drive_item_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

// ---------------------------------------------------------------------------
// Pinned Sites & Folders
// ---------------------------------------------------------------------------

pub fn upsert_pin(conn: &Connection, pin: &PinnedTarget) -> Result<()> {
    conn.execute(
        "
        INSERT INTO pinned_targets (key, kind, drive_id, item_id, site_id, label)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(key) DO UPDATE SET
            kind = excluded.kind,
            drive_id = excluded.drive_id,
            item_id = excluded.item_id,
            site_id = excluded.site_id,
            label = excluded.label
        ",
        params![
            pin.key,
            pin.kind,
            pin.drive_id,
            pin.item_id,
            pin.site_id,
            pin.label
        ],
    )?;
    Ok(())
}

pub fn remove_pin(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM pinned_targets WHERE key = ?1", [key])?;
    Ok(())
}

pub fn list_pins(conn: &Connection) -> Result<Vec<PinnedTarget>> {
    let mut stmt = conn.prepare_cached(
        "SELECT key, kind, drive_id, item_id, site_id, label FROM pinned_targets ORDER BY kind ASC, label COLLATE NOCASE ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(PinnedTarget {
            key: row.get(0)?,
            kind: row.get(1)?,
            drive_id: row.get(2)?,
            item_id: row.get(3)?,
            site_id: row.get(4)?,
            label: row.get(5)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

// ---------------------------------------------------------------------------
// Sync Cursors
// ---------------------------------------------------------------------------

pub fn get_sync_cursor(conn: &Connection, scope_key: &str) -> Result<Option<SyncCursor>> {
    let mut stmt = conn.prepare_cached(
        "SELECT scope_key, delta_link, history_next_link, last_synced_at FROM sync_cursors WHERE scope_key = ?1",
    )?;
    stmt.query_row([scope_key], |row| {
        Ok(SyncCursor {
            scope_key: row.get(0)?,
            delta_link: row.get(1)?,
            history_next_link: row.get(2)?,
            last_synced_at: row.get(3)?,
        })
    })
    .optional()
    .map_err(Into::into)
}

pub fn upsert_sync_cursor(conn: &Connection, cursor: &SyncCursor) -> Result<()> {
    conn.execute(
        "
        INSERT INTO sync_cursors (scope_key, delta_link, history_next_link, last_synced_at)
        VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT(scope_key) DO UPDATE SET
            delta_link = excluded.delta_link,
            history_next_link = excluded.history_next_link,
            last_synced_at = excluded.last_synced_at
        ",
        params![
            cursor.scope_key,
            cursor.delta_link,
            cursor.history_next_link,
            cursor.last_synced_at,
        ],
    )?;
    Ok(())
}

pub fn delete_sync_cursor(conn: &Connection, scope_key: &str) -> Result<()> {
    conn.execute("DELETE FROM sync_cursors WHERE scope_key = ?1", [scope_key])?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Local Download Baselines (for conditional re-upload with If-Match)
// ---------------------------------------------------------------------------

pub fn normalize_local_baseline_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = resolved.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
        stripped.replace('/', "\\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

pub fn upsert_download_baseline(conn: &Connection, baseline: &DownloadBaseline) -> Result<()> {
    conn.execute(
        "
        INSERT INTO local_download_baselines (
            local_path, drive_id, item_id, parent_id, parent_path, remote_name,
            e_tag, c_tag, last_modified_at, downloaded_at
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
        ON CONFLICT(local_path) DO UPDATE SET
            drive_id = excluded.drive_id,
            item_id = excluded.item_id,
            parent_id = excluded.parent_id,
            parent_path = excluded.parent_path,
            remote_name = excluded.remote_name,
            e_tag = excluded.e_tag,
            c_tag = excluded.c_tag,
            last_modified_at = excluded.last_modified_at,
            downloaded_at = excluded.downloaded_at
        ",
        params![
            baseline.local_path,
            baseline.drive_id,
            baseline.item_id,
            baseline.parent_id,
            normalize_parent_path(&baseline.parent_path),
            baseline.remote_name,
            baseline.e_tag,
            baseline.c_tag,
            baseline.last_modified_at,
            baseline.downloaded_at,
        ],
    )?;
    Ok(())
}

/// Updates an existing download baseline only when the uploaded item matches the recorded
/// `(drive_id, item_id)` of the original download, preserving the original baseline across copy uploads.
pub fn update_download_baseline_if_same_item(
    conn: &Connection,
    baseline: &DownloadBaseline,
) -> Result<bool> {
    let changed = conn.execute(
        "
        UPDATE local_download_baselines
        SET parent_id = ?4,
            parent_path = ?5,
            remote_name = ?6,
            e_tag = ?7,
            c_tag = ?8,
            last_modified_at = ?9,
            downloaded_at = ?10
        WHERE local_path = ?1
          AND drive_id = ?2
          AND item_id = ?3
        ",
        params![
            baseline.local_path,
            baseline.drive_id,
            baseline.item_id,
            baseline.parent_id,
            normalize_parent_path(&baseline.parent_path),
            baseline.remote_name,
            baseline.e_tag,
            baseline.c_tag,
            baseline.last_modified_at,
            baseline.downloaded_at,
        ],
    )?;
    Ok(changed > 0)
}

pub fn get_download_baseline(
    conn: &Connection,
    local_path: &Path,
) -> Result<Option<DownloadBaseline>> {
    let key = normalize_local_baseline_path(local_path);
    let mut stmt = conn.prepare_cached(
        "
        SELECT local_path, drive_id, item_id, parent_id, parent_path, remote_name,
               e_tag, c_tag, last_modified_at, downloaded_at
        FROM local_download_baselines
        WHERE local_path = ?1
        LIMIT 1
        ",
    )?;
    stmt.query_row([key], |row| {
        Ok(DownloadBaseline {
            local_path: row.get(0)?,
            drive_id: row.get(1)?,
            item_id: row.get(2)?,
            parent_id: row.get(3)?,
            parent_path: row.get(4)?,
            remote_name: row.get(5)?,
            e_tag: row.get(6)?,
            c_tag: row.get(7)?,
            last_modified_at: row.get(8)?,
            downloaded_at: row.get(9)?,
        })
    })
    .optional()
    .map_err(Into::into)
}
