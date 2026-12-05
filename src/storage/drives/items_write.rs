use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Result;
use bitefoundry_sqlite::escape_like;
use rusqlite::{params, Connection, OptionalExtension};

use super::items_read::{
    author_text, get_drive_item_by_path_conn, item_display_path, normalize_parent_path,
    path_matches_folder_prefix,
};
use crate::models::DriveItem;

pub(super) fn upsert_drive_items_tx(
    tx: &rusqlite::Transaction<'_>,
    items: &[DriveItem],
) -> Result<usize> {
    upsert_drive_items_tx_with_moves(tx, items, &[])
}

type FolderPathMap = HashMap<(String, String), String>;
type DescendantRow = (
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

struct FolderBatchSnapshot {
    batch_keys: HashSet<(String, String)>,
    pre_batch_folder_paths: FolderPathMap,
    final_folder_paths: FolderPathMap,
}

fn snapshot_pre_batch_folder_paths(
    tx: &rusqlite::Transaction<'_>,
    items: &[DriveItem],
) -> Result<FolderBatchSnapshot> {
    let mut batch_keys: HashSet<(String, String)> = HashSet::with_capacity(items.len());
    let mut pre_batch_folder_paths: FolderPathMap = HashMap::new();
    let mut final_folder_paths: FolderPathMap = HashMap::new();

    let mut get_prev_folder_stmt = tx.prepare_cached(
        "SELECT is_folder, parent_path, name FROM drive_items WHERE drive_id = ?1 AND id = ?2",
    )?;
    let mut get_child_parent_path_stmt = tx.prepare_cached(
        "SELECT parent_path FROM drive_items WHERE drive_id = ?1 AND parent_id = ?2 AND parent_path != '' LIMIT 1",
    )?;

    for item in items {
        let key = (item.drive_id.clone(), item.id.clone());
        batch_keys.insert(key.clone());
        if !item.is_folder {
            continue;
        }
        if !pre_batch_folder_paths.contains_key(&key) {
            let prev: Option<(i32, String, String)> = get_prev_folder_stmt
                .query_row(params![item.drive_id, item.id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            let old_full = match prev {
                Some((was_folder, old_pp, old_name)) if was_folder != 0 => {
                    Some(item_display_path(&old_pp, &old_name))
                }
                Some(_) => None,
                None => get_child_parent_path_stmt
                    .query_row(params![item.drive_id, item.id], |r| r.get::<_, String>(0))
                    .optional()?
                    .map(|pp| normalize_parent_path(&pp))
                    .filter(|pp| !pp.is_empty()),
            };
            if let Some(old) = old_full {
                pre_batch_folder_paths.insert(key.clone(), old);
            }
        }
        let norm_parent_path = normalize_parent_path(&item.parent_path);
        final_folder_paths.insert(key, item_display_path(&norm_parent_path, &item.name));
    }

    Ok(FolderBatchSnapshot {
        batch_keys,
        pre_batch_folder_paths,
        final_folder_paths,
    })
}

fn upsert_items_and_fts_tx(tx: &rusqlite::Transaction<'_>, items: &[DriveItem]) -> Result<usize> {
    let mut upsert_stmt = tx.prepare_cached(
        "
        INSERT INTO drive_items (
            drive_id, id, parent_id, parent_path, name, size, is_folder, child_count,
            mime_type, web_url, download_url, e_tag, c_tag, created_at, last_modified_at,
            created_by, last_modified_by, shared_scope, remote_drive_id, remote_item_id
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, ?11, ?12, ?13, ?14, ?15,
            ?16, ?17, ?18, ?19, ?20
        )
        ON CONFLICT(drive_id, id) DO UPDATE SET
            parent_id = COALESCE(excluded.parent_id, drive_items.parent_id),
            parent_path = excluded.parent_path,
            name = excluded.name,
            size = excluded.size,
            is_folder = excluded.is_folder,
            child_count = COALESCE(excluded.child_count, drive_items.child_count),
            mime_type = COALESCE(excluded.mime_type, drive_items.mime_type),
            web_url = COALESCE(excluded.web_url, drive_items.web_url),
            download_url = COALESCE(excluded.download_url, drive_items.download_url),
            e_tag = COALESCE(excluded.e_tag, drive_items.e_tag),
            c_tag = CASE
                WHEN excluded.c_tag IS NOT NULL THEN excluded.c_tag
                WHEN excluded.e_tag IS NOT NULL AND drive_items.e_tag IS NOT NULL AND excluded.e_tag != drive_items.e_tag THEN NULL
                WHEN excluded.size != drive_items.size THEN NULL
                WHEN excluded.last_modified_at IS NOT NULL AND drive_items.last_modified_at IS NOT NULL AND excluded.last_modified_at != drive_items.last_modified_at THEN NULL
                ELSE drive_items.c_tag
            END,
            created_at = COALESCE(excluded.created_at, drive_items.created_at),
            last_modified_at = COALESCE(excluded.last_modified_at, drive_items.last_modified_at),
            created_by = COALESCE(excluded.created_by, drive_items.created_by),
            last_modified_by = COALESCE(excluded.last_modified_by, drive_items.last_modified_by),
            shared_scope = COALESCE(excluded.shared_scope, drive_items.shared_scope),
            remote_drive_id = COALESCE(excluded.remote_drive_id, drive_items.remote_drive_id),
            remote_item_id = COALESCE(excluded.remote_item_id, drive_items.remote_item_id)
        ",
    )?;
    let mut get_rowid_stmt =
        tx.prepare_cached("SELECT rowid FROM drive_items WHERE drive_id = ?1 AND id = ?2")?;
    let mut del_fts_stmt = tx.prepare_cached("DELETE FROM drive_items_fts WHERE rowid = ?1")?;
    let mut ins_fts_stmt = tx.prepare_cached(
        "
        INSERT INTO drive_items_fts (rowid, drive_id, item_id, name, parent_path, author, mime_type)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ",
    )?;

    let mut written = 0usize;
    for item in items {
        let norm_parent_path = normalize_parent_path(&item.parent_path);
        upsert_stmt.execute(params![
            item.drive_id,
            item.id,
            item.parent_id,
            norm_parent_path,
            item.name,
            item.size as i64,
            if item.is_folder { 1i32 } else { 0i32 },
            item.child_count.map(|c| c as i64),
            item.mime_type,
            item.web_url,
            item.download_url,
            item.e_tag,
            item.c_tag,
            item.created_at,
            item.last_modified_at,
            item.created_by,
            item.last_modified_by,
            item.shared_scope,
            item.remote_drive_id,
            item.remote_item_id,
        ])?;
        let rowid: i64 = get_rowid_stmt.query_row(params![item.drive_id, item.id], |r| r.get(0))?;
        del_fts_stmt.execute([rowid])?;
        ins_fts_stmt.execute(params![
            rowid,
            item.drive_id,
            item.id,
            item.name,
            norm_parent_path,
            author_text(item),
            item.mime_type.as_deref().unwrap_or(""),
        ])?;
        written += 1;
    }
    Ok(written)
}

// Folder contents are read as UNION ALL arms rather than one OR, so every arm searches an index
// (`parent_id`, `parent_path` equality, the LIKE prefix as a range) even before ANALYZE has run;
// a deduplicating UNION would merge both arms in id order off the primary key instead.
// Rows found twice are skipped by the callers.

/// Rows directly in folder `?2` and below it (`?3` = escaped `?2` + `/%`).
const MOVED_FOLDER_ROWS_SQL: &str =
    "SELECT rowid, id, parent_path, name, last_modified_by, created_by, mime_type
     FROM drive_items WHERE drive_id = ?1 AND parent_path = ?2 COLLATE NOCASE
     UNION ALL
     SELECT rowid, id, parent_path, name, last_modified_by, created_by, mime_type
     FROM drive_items WHERE drive_id = ?1 AND parent_path COLLATE NOCASE LIKE ?3 ESCAPE '\\'";

/// Children of folder id `?2` plus rows in or below its path `?3` (`?4` = escaped `?3` + `/%`).
const FOLDER_SUBTREE_ROWS_SQL: &str = "SELECT rowid, id, is_folder, parent_path, name
     FROM drive_items WHERE drive_id = ?1 AND parent_id = ?2
     UNION ALL
     SELECT rowid, id, is_folder, parent_path, name
     FROM drive_items WHERE drive_id = ?1 AND parent_path = ?3 COLLATE NOCASE
     UNION ALL
     SELECT rowid, id, is_folder, parent_path, name
     FROM drive_items WHERE drive_id = ?1 AND parent_path COLLATE NOCASE LIKE ?4 ESCAPE '\\'";

/// Ids of the rows directly in the folder at path `?2` whose id is `?3`.
const FOLDER_CHILD_IDS_SQL: &str =
    "SELECT id FROM drive_items WHERE drive_id = ?1 AND parent_path = ?2 COLLATE NOCASE
     UNION ALL
     SELECT id FROM drive_items WHERE drive_id = ?1 AND parent_id = ?3";

fn rewrite_moved_folder_descendants_tx(
    tx: &rusqlite::Transaction<'_>,
    batch_keys: &HashSet<(String, String)>,
    moved_by_drive: HashMap<String, Vec<(String, String)>>,
) -> Result<()> {
    for (drive_id, mut moves) in moved_by_drive {
        // Longest original folder prefix first so each cached descendant is rewritten exactly once.
        moves.sort_by_key(|(old_prefix, _)| std::cmp::Reverse(old_prefix.len()));
        let mut seen_rowids: HashSet<i64> = HashSet::new();
        let mut descendants: Vec<DescendantRow> = Vec::new();
        {
            let mut stmt = tx.prepare_cached(MOVED_FOLDER_ROWS_SQL)?;
            for (old_prefix, _) in &moves {
                let like_pat = format!("{}/%", escape_like(old_prefix));
                let mapped = stmt.query_map(params![drive_id, old_prefix, like_pat], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                })?;
                for row_res in mapped {
                    let row = row_res?;
                    if batch_keys.contains(&(drive_id.clone(), row.1.clone())) {
                        continue;
                    }
                    if seen_rowids.insert(row.0) {
                        descendants.push(row);
                    }
                }
            }
        }

        if descendants.is_empty() {
            continue;
        }
        let mut upd_path = tx.prepare_cached(
            "UPDATE drive_items SET parent_path = ?1 WHERE drive_id = ?2 AND id = ?3",
        )?;
        let mut del_fts = tx.prepare_cached("DELETE FROM drive_items_fts WHERE rowid = ?1")?;
        let mut ins_fts = tx.prepare_cached(
            "INSERT INTO drive_items_fts (rowid, drive_id, item_id, name, parent_path, author, mime_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for (rowid, id, pp, name, mod_by, cr_by, mime) in descendants {
            let Some((old_prefix, new_prefix)) = moves
                .iter()
                .find(|(old_p, _)| path_matches_folder_prefix(&pp, old_p))
            else {
                continue;
            };
            let suffix = pp.get(old_prefix.len()..).unwrap_or("");
            let updated_pp = format!("{new_prefix}{suffix}");
            if updated_pp == pp {
                continue;
            }
            upd_path.execute(params![updated_pp, drive_id, id])?;
            del_fts.execute([rowid])?;
            let dummy = DriveItem {
                last_modified_by: mod_by,
                created_by: cr_by,
                ..Default::default()
            };
            ins_fts.execute(params![
                rowid,
                drive_id,
                id,
                name,
                updated_pp,
                author_text(&dummy),
                mime.as_deref().unwrap_or(""),
            ])?;
        }
    }
    Ok(())
}

pub(super) fn upsert_drive_items_tx_with_moves(
    tx: &rusqlite::Transaction<'_>,
    items: &[DriveItem],
    extra_moved_folders: &[(String, String, String)],
) -> Result<usize> {
    if items.is_empty() {
        return Ok(0);
    }

    // Snapshot pre-batch folder paths before applying any UPSERT in this transaction.
    let FolderBatchSnapshot {
        batch_keys,
        pre_batch_folder_paths,
        final_folder_paths,
    } = snapshot_pre_batch_folder_paths(tx, items)?;
    let written = upsert_items_and_fts_tx(tx, items)?;

    let mut moved_by_drive: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for (drive_id, old_full, new_full) in extra_moved_folders {
        if !old_full.is_empty() && old_full != new_full {
            moved_by_drive
                .entry(drive_id.clone())
                .or_default()
                .push((old_full.clone(), new_full.clone()));
        }
    }
    for (key, old_full) in pre_batch_folder_paths {
        if let Some(new_full) = final_folder_paths.get(&key) {
            if !old_full.is_empty() && old_full != *new_full {
                moved_by_drive
                    .entry(key.0)
                    .or_default()
                    .push((old_full, new_full.clone()));
            }
        }
    }

    rewrite_moved_folder_descendants_tx(tx, &batch_keys, moved_by_drive)?;
    Ok(written)
}

pub fn upsert_drive_items(conn: &mut Connection, items: &[DriveItem]) -> Result<usize> {
    if items.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let written = upsert_drive_items_tx(&tx, items)?;
    tx.commit()?;
    Ok(written)
}

pub fn upsert_drive_item_after_move(
    conn: &mut Connection,
    item: &DriveItem,
    old_folder_path: Option<&str>,
) -> Result<usize> {
    let tx = conn.transaction()?;
    let extra_moves = if item.is_folder {
        old_folder_path
            .map(normalize_parent_path)
            .filter(|old| !old.is_empty())
            .map(|old| {
                let new_full =
                    item_display_path(&normalize_parent_path(&item.parent_path), &item.name);
                vec![(item.drive_id.clone(), old, new_full)]
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let written = upsert_drive_items_tx_with_moves(&tx, std::slice::from_ref(item), &extra_moves)?;
    tx.commit()?;
    Ok(written)
}

/// Deletes an item and, if it is a cached folder, recursively deletes all cached descendants
/// from `drive_items`, `drive_items_fts`, and `drive_item_lists`.
pub(super) fn delete_item_and_descendants_tx(
    tx: &rusqlite::Transaction<'_>,
    drive_id: &str,
    item_id: &str,
) -> Result<()> {
    let mut visited_ids: HashSet<String> = HashSet::new();
    let mut to_delete: Vec<(i64, String)> = Vec::new();
    let mut folder_queue: VecDeque<(String, String)> = VecDeque::new();

    let root_row: Option<(i64, i32, String, String)> = tx
        .query_row(
            "SELECT rowid, is_folder, parent_path, name FROM drive_items WHERE drive_id = ?1 AND id = ?2",
            params![drive_id, item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    if let Some((rid, is_folder, pp, name)) = root_row {
        visited_ids.insert(item_id.to_string());
        to_delete.push((rid, item_id.to_string()));
        if is_folder != 0 {
            folder_queue.push_back((item_id.to_string(), item_display_path(&pp, &name)));
        }
    } else {
        tx.execute(
            "DELETE FROM drive_item_lists WHERE drive_id = ?1 AND item_id = ?2",
            params![drive_id, item_id],
        )?;
        return Ok(());
    }

    while let Some((folder_id, folder_path)) = folder_queue.pop_front() {
        let like_pat = format!("{}/%", escape_like(&folder_path));
        let children: Vec<(i64, String, i32, String, String)> = {
            let mut stmt = tx.prepare_cached(FOLDER_SUBTREE_ROWS_SQL)?;
            let mapped = stmt
                .query_map(params![drive_id, folder_id, folder_path, like_pat], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (rid, cid, is_folder, pp, name) in children {
            if visited_ids.insert(cid.clone()) {
                to_delete.push((rid, cid.clone()));
                if is_folder != 0 {
                    folder_queue.push_back((cid, item_display_path(&pp, &name)));
                }
            }
        }
    }

    let mut del_fts = tx.prepare_cached("DELETE FROM drive_items_fts WHERE rowid = ?1")?;
    let mut del_item =
        tx.prepare_cached("DELETE FROM drive_items WHERE drive_id = ?1 AND id = ?2")?;
    let mut del_list =
        tx.prepare_cached("DELETE FROM drive_item_lists WHERE drive_id = ?1 AND item_id = ?2")?;
    for (rid, id) in to_delete {
        del_fts.execute([rid])?;
        del_item.execute(params![drive_id, id])?;
        del_list.execute(params![drive_id, id])?;
    }
    Ok(())
}

/// Replaces cached children for a specific `(drive_id, parent_id)` folder view so deleted items vanish cleanly.
pub fn replace_folder_children(
    conn: &mut Connection,
    drive_id: &str,
    parent_id: Option<&str>,
    items: &[DriveItem],
) -> Result<()> {
    let pid = parent_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "root");
    let tx = conn.transaction()?;
    {
        let existing_ids: Vec<String> = if let Some(p) = pid {
            let mut stmt = tx.prepare_cached(
                "SELECT id FROM drive_items WHERE drive_id = ?1 AND parent_id = ?2",
            )?;
            let mapped = stmt.query_map(params![drive_id, p], |r| r.get(0))?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = tx.prepare_cached(
                "SELECT id FROM drive_items WHERE drive_id = ?1 AND parent_path COLLATE NOCASE IN ('', '/')",
            )?;
            let mapped = stmt.query_map([drive_id], |r| r.get(0))?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let incoming: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
        for id in existing_ids {
            if !incoming.contains(id.as_str()) {
                delete_item_and_descendants_tx(&tx, drive_id, &id)?;
            }
        }
        upsert_drive_items_tx(&tx, items)?;
    }
    tx.commit()?;
    Ok(())
}

/// Replaces cached children for a folder addressed by logical path (e.g. `"/Projects"` or `"Projects"`).
pub fn replace_folder_children_by_path(
    conn: &mut Connection,
    drive_id: &str,
    folder_path: &str,
    items: &[DriveItem],
) -> Result<()> {
    let norm_path = normalize_parent_path(folder_path);
    if norm_path.is_empty() {
        return replace_folder_children(conn, drive_id, None, items);
    }

    let tx = conn.transaction()?;
    {
        let folder_id = get_drive_item_by_path_conn(&tx, drive_id, &norm_path)?
            .filter(|it| it.is_folder)
            .map(|it| it.id);
        let existing_ids: HashSet<String> = if let Some(ref fid) = folder_id {
            let mut stmt = tx.prepare_cached(FOLDER_CHILD_IDS_SQL)?;
            let mapped = stmt.query_map(params![drive_id, norm_path, fid], |r| r.get(0))?;
            mapped.collect::<rusqlite::Result<HashSet<_>>>()?
        } else {
            let mut stmt = tx.prepare_cached(
                "SELECT id FROM drive_items
                 WHERE drive_id = ?1 AND parent_path = ?2 COLLATE NOCASE",
            )?;
            let mapped = stmt.query_map(params![drive_id, norm_path], |r| r.get(0))?;
            mapped.collect::<rusqlite::Result<HashSet<_>>>()?
        };

        let incoming: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
        for id in existing_ids {
            if !incoming.contains(id.as_str()) {
                delete_item_and_descendants_tx(&tx, drive_id, &id)?;
            }
        }
        upsert_drive_items_tx(&tx, items)?;
    }
    tx.commit()?;
    Ok(())
}

pub fn delete_drive_item(conn: &mut Connection, drive_id: &str, item_id: &str) -> Result<()> {
    let tx = conn.transaction()?;
    delete_item_and_descendants_tx(&tx, drive_id, item_id)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::{Connection, Params};

    use super::{FOLDER_CHILD_IDS_SQL, FOLDER_SUBTREE_ROWS_SQL, MOVED_FOLDER_ROWS_SQL};

    fn plan(conn: &Connection, sql: &str, params: impl Params) -> String {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let details = stmt
            .query_map(params, |row| row.get::<_, String>(3))
            .unwrap();
        details.map(Result::unwrap).collect::<Vec<_>>().join(" | ")
    }

    /// Real bindings on the bundled SQLite, without ANALYZE statistics (a fresh cache).
    #[test]
    fn path_queries_search_the_path_index() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::storage::db::init_schema(&mut conn, true).unwrap();
        let exact = "idx_drive_items_path (drive_id=? AND parent_path=?)";
        let prefix = "idx_drive_items_path (drive_id=? AND parent_path>? AND parent_path<?)";

        let moved = plan(
            &conn,
            MOVED_FOLDER_ROWS_SQL,
            ("d1", "/Docs/Sub", "/Docs/Sub/%"),
        );
        assert!(moved.contains(exact) && moved.contains(prefix), "{moved}");
        let subtree = plan(
            &conn,
            FOLDER_SUBTREE_ROWS_SQL,
            ("d1", "folder-1", "/Docs/Sub", "/Docs/Sub/%"),
        );
        assert!(
            subtree.contains("idx_drive_items_parent (drive_id=? AND parent_id=?)")
                && subtree.contains(exact)
                && subtree.contains(prefix),
            "{subtree}"
        );
        let child_ids = plan(&conn, FOLDER_CHILD_IDS_SQL, ("d1", "/Docs/Sub", "folder-1"));
        assert!(
            child_ids.contains(exact)
                && child_ids.contains("idx_drive_items_parent (drive_id=? AND parent_id=?)"),
            "{child_ids}"
        );

        // The filters and order of items_read.rs: folder listing, path lookup, root listing.
        let listing = plan(
            &conn,
            "SELECT * FROM drive_items WHERE drive_id = ?1 AND parent_path = ?2 COLLATE NOCASE
             ORDER BY is_folder DESC, name COLLATE NOCASE ASC LIMIT ?3",
            ("d1", "/Docs/Sub", 100),
        );
        assert!(
            listing.contains(exact) && !listing.contains("TEMP B-TREE"),
            "{listing}"
        );
        let lookup = plan(
            &conn,
            "SELECT * FROM drive_items WHERE drive_id = ?1 AND parent_path = ?2 COLLATE NOCASE
             AND name = ?3 COLLATE NOCASE LIMIT 1",
            ("d1", "/Docs/Sub", "report.pdf"),
        );
        assert!(lookup.contains(exact), "{lookup}");
        let root = plan(
            &conn,
            "SELECT * FROM drive_items WHERE drive_id = ?1 AND parent_path COLLATE NOCASE IN ('', '/')
             ORDER BY is_folder DESC, name COLLATE NOCASE ASC LIMIT ?2",
            ("d1", 100),
        );
        assert!(root.contains(exact), "{root}");
    }
}
