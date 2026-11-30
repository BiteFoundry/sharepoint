use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::models::DriveItem;

pub(super) const DRIVE_ITEM_COLS: &str = "
    drive_id, id, parent_id, parent_path, name, size, is_folder, child_count,
    mime_type, web_url, download_url, e_tag, c_tag, created_at, last_modified_at,
    created_by, last_modified_by, shared_scope, remote_drive_id, remote_item_id
";

pub(crate) fn map_drive_item_row(row: &Row<'_>) -> rusqlite::Result<DriveItem> {
    Ok(DriveItem {
        drive_id: row.get(0)?,
        id: row.get(1)?,
        parent_id: row.get(2)?,
        parent_path: row.get(3)?,
        name: row.get(4)?,
        size: row.get::<_, i64>(5)?.max(0) as u64,
        is_folder: row.get::<_, i32>(6)? != 0,
        child_count: row.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u32),
        mime_type: row.get(8)?,
        web_url: row.get(9)?,
        download_url: row.get(10)?,
        e_tag: row.get(11)?,
        c_tag: row.get(12)?,
        created_at: row.get(13)?,
        last_modified_at: row.get(14)?,
        created_by: row.get(15)?,
        last_modified_by: row.get(16)?,
        shared_scope: row.get(17)?,
        remote_drive_id: row.get(18)?,
        remote_item_id: row.get(19)?,
        description: None,
        sha256_hash: None,
        quick_xor_hash: None,
        list_item_fields: std::collections::BTreeMap::new(),
    })
}

pub(super) fn author_text(item: &DriveItem) -> String {
    match (
        item.last_modified_by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        item.created_by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (Some(m), Some(c)) if !m.eq_ignore_ascii_case(c) => format!("{m} {c}"),
        (Some(m), _) => m.to_string(),
        (None, Some(c)) => c.to_string(),
        (None, None) => String::new(),
    }
}

pub(super) fn normalize_parent_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        String::new()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

pub(super) fn item_display_path(parent_path: &str, name: &str) -> String {
    let p = normalize_parent_path(parent_path);
    if p.is_empty() {
        format!("/{name}")
    } else {
        format!("{p}/{name}")
    }
}

pub(super) fn path_matches_folder_prefix(path: &str, prefix: &str) -> bool {
    if prefix.is_empty() || path.len() < prefix.len() || !path.is_char_boundary(prefix.len()) {
        return false;
    }
    path[..prefix.len()].eq_ignore_ascii_case(prefix)
        && (path.len() == prefix.len() || path.as_bytes()[prefix.len()] == b'/')
}

pub fn has_cached_child_for_parent(
    conn: &Connection,
    drive_id: &str,
    parent_id: &str,
) -> Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM drive_items WHERE drive_id = ?1 AND parent_id = ?2 AND parent_path != '')",
        params![drive_id, parent_id],
        |r| r.get(0),
    )?;
    Ok(exists)
}

pub fn has_nested_drive_items(conn: &Connection, drive_id: &str) -> Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM drive_items WHERE drive_id = ?1 AND parent_path != '')",
        [drive_id],
        |r| r.get(0),
    )?;
    Ok(exists)
}

pub fn list_folder_children(
    conn: &Connection,
    drive_id: &str,
    parent_id: Option<&str>,
    parent_path: Option<&str>,
    limit: usize,
) -> Result<Vec<DriveItem>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let lim = limit as i64;
    if let Some(pid) = parent_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "root")
    {
        let sql = format!(
            "SELECT {DRIVE_ITEM_COLS} FROM drive_items
             WHERE drive_id = ?1 AND parent_id = ?2
             ORDER BY is_folder DESC, name COLLATE NOCASE ASC
             LIMIT ?3"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![drive_id, pid, lim], map_drive_item_row)?;
        return rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into);
    }

    let norm_path = normalize_parent_path(parent_path.unwrap_or(""));
    if norm_path.is_empty() {
        let sql = format!(
            "SELECT {DRIVE_ITEM_COLS} FROM drive_items
             WHERE drive_id = ?1 AND (parent_path = '' OR parent_path = '/')
             ORDER BY is_folder DESC, name COLLATE NOCASE ASC
             LIMIT ?2"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![drive_id, lim], map_drive_item_row)?;
        return rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into);
    }

    let sql = format!(
        "SELECT {DRIVE_ITEM_COLS} FROM drive_items
         WHERE drive_id = ?1 AND parent_path = ?2 COLLATE NOCASE
         ORDER BY is_folder DESC, name COLLATE NOCASE ASC
         LIMIT ?3"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![drive_id, norm_path, lim], map_drive_item_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub(super) fn get_drive_item_by_path_conn(
    conn: &Connection,
    drive_id: &str,
    path: &str,
) -> Result<Option<DriveItem>> {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    let (parent_path, name) = match trimmed.rsplit_once('/') {
        Some((parent, leaf)) => (format!("/{parent}"), leaf),
        None => (String::new(), trimmed),
    };
    if parent_path.is_empty() {
        let sql = format!(
            "SELECT {DRIVE_ITEM_COLS} FROM drive_items
             WHERE drive_id = ?1
               AND (parent_path = '' OR parent_path = '/')
               AND name = ?2 COLLATE NOCASE
             LIMIT 1"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        stmt.query_row(params![drive_id, name], map_drive_item_row)
            .optional()
            .map_err(Into::into)
    } else {
        let sql = format!(
            "SELECT {DRIVE_ITEM_COLS} FROM drive_items
             WHERE drive_id = ?1
               AND parent_path = ?2 COLLATE NOCASE
               AND name = ?3 COLLATE NOCASE
             LIMIT 1"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        stmt.query_row(params![drive_id, parent_path, name], map_drive_item_row)
            .optional()
            .map_err(Into::into)
    }
}

pub fn get_drive_item_by_path(
    conn: &Connection,
    drive_id: &str,
    path: &str,
) -> Result<Option<DriveItem>> {
    get_drive_item_by_path_conn(conn, drive_id, path)
}

pub fn get_drive_item(
    conn: &Connection,
    drive_id: &str,
    item_id: &str,
) -> Result<Option<DriveItem>> {
    let sql = format!(
        "SELECT {DRIVE_ITEM_COLS} FROM drive_items WHERE drive_id = ?1 AND id = ?2 LIMIT 1"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    stmt.query_row(params![drive_id, item_id], map_drive_item_row)
        .optional()
        .map_err(Into::into)
}

pub fn get_drive_item_by_id_any_drive(
    conn: &Connection,
    item_id: &str,
) -> Result<Option<DriveItem>> {
    let sql = format!("SELECT {DRIVE_ITEM_COLS} FROM drive_items WHERE id = ?1 LIMIT 1");
    let mut stmt = conn.prepare_cached(&sql)?;
    stmt.query_row([item_id], map_drive_item_row)
        .optional()
        .map_err(Into::into)
}
