//! SharePoint & OneDrive SQLite schema initialization, WAL pragmas, and FTS5 setup.

use anyhow::{Context, Result};
use bitefoundry_sqlite::{
    apply_writer_pragmas, ensure_fts5_table, run_migrations, set_user_version, table_exists,
    user_version, FtsTokenizer, SqlitePoolConfig,
};
use rusqlite::{Connection, Transaction};

const SCHEMA_USER_VERSION_UNICODE61: i64 = 74;
const SCHEMA_USER_VERSION_TRIGRAM: i64 = 75;

const CORE_SCHEMA_SQL: &str = "
    CREATE TABLE IF NOT EXISTS sites (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        display_name TEXT NOT NULL,
        description TEXT,
        web_url TEXT,
        is_followed INTEGER NOT NULL DEFAULT 0,
        created_at TEXT,
        last_modified_at TEXT
    );

    CREATE INDEX IF NOT EXISTS idx_sites_followed_name
        ON sites(is_followed DESC, display_name COLLATE NOCASE ASC);

    CREATE TABLE IF NOT EXISTS drives (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        drive_type TEXT NOT NULL,
        site_id TEXT,
        site_name TEXT,
        web_url TEXT,
        owner_name TEXT,
        quota_total INTEGER,
        quota_used INTEGER,
        quota_remaining INTEGER,
        quota_state TEXT
    );

    CREATE INDEX IF NOT EXISTS idx_drives_site
        ON drives(site_id, name COLLATE NOCASE ASC);

    CREATE TABLE IF NOT EXISTS drive_items (
        drive_id TEXT NOT NULL,
        id TEXT NOT NULL,
        parent_id TEXT,
        parent_path TEXT NOT NULL DEFAULT '',
        name TEXT NOT NULL,
        size INTEGER NOT NULL DEFAULT 0,
        is_folder INTEGER NOT NULL DEFAULT 0,
        child_count INTEGER,
        mime_type TEXT,
        web_url TEXT,
        download_url TEXT,
        e_tag TEXT,
        c_tag TEXT,
        created_at TEXT,
        last_modified_at TEXT,
        created_by TEXT,
        last_modified_by TEXT,
        shared_scope TEXT,
        remote_drive_id TEXT,
        remote_item_id TEXT,
        PRIMARY KEY (drive_id, id)
    );

    CREATE INDEX IF NOT EXISTS idx_drive_items_parent
        ON drive_items(drive_id, parent_id, is_folder DESC, name COLLATE NOCASE ASC);

    -- Path lookups compare parent_path COLLATE NOCASE (root: IN ('', '/')) to use this index;
    -- is_folder DESC, name serves the folder listing order.
    CREATE INDEX IF NOT EXISTS idx_drive_items_path
        ON drive_items(drive_id, parent_path COLLATE NOCASE, is_folder DESC, name COLLATE NOCASE ASC);

    CREATE INDEX IF NOT EXISTS idx_drive_items_modified
        ON drive_items(last_modified_at DESC, name COLLATE NOCASE ASC);

    CREATE TABLE IF NOT EXISTS drive_item_lists (
        list_kind TEXT NOT NULL,
        position INTEGER NOT NULL,
        drive_id TEXT NOT NULL,
        item_id TEXT NOT NULL,
        PRIMARY KEY (list_kind, drive_id, item_id)
    );

    CREATE INDEX IF NOT EXISTS idx_drive_item_lists_order
        ON drive_item_lists(list_kind, position ASC);

    CREATE TABLE IF NOT EXISTS pinned_targets (
        key TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        drive_id TEXT,
        item_id TEXT,
        site_id TEXT,
        label TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS sync_cursors (
        scope_key TEXT PRIMARY KEY,
        delta_link TEXT,
        history_next_link TEXT,
        last_synced_at TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS local_download_baselines (
        local_path TEXT PRIMARY KEY,
        drive_id TEXT NOT NULL,
        item_id TEXT NOT NULL,
        parent_id TEXT,
        parent_path TEXT NOT NULL DEFAULT '',
        remote_name TEXT NOT NULL,
        e_tag TEXT,
        c_tag TEXT,
        last_modified_at TEXT,
        downloaded_at TEXT NOT NULL
    );
";

const FTS_COLUMNS: &[&str] = &[
    "drive_id UNINDEXED",
    "item_id UNINDEXED",
    "name",
    "parent_path",
    "author",
    "mime_type",
];

fn migrate_core_schema(tx: &Transaction<'_>) -> Result<()> {
    // v74/v75 redefined idx_drive_items_path; `CREATE INDEX IF NOT EXISTS` keeps an old one.
    tx.execute_batch("DROP INDEX IF EXISTS idx_drive_items_path;")
        .context("Failed to drop the old drive item path index")?;
    tx.execute_batch(CORE_SCHEMA_SQL)
        .context("Failed to create SharePoint/OneDrive SQLite schema")
}

/// Initializes SQLite tables, indexes, and FTS5 virtual table on a connection whose
/// WAL/busy PRAGMAs are already configured (e.g. by [`bitefoundry_sqlite::SqlitePool`]).
/// Returns `true` if `drive_items_fts` uses `trigram`, `false` if using `unicode61`.
pub fn init_schema(conn: &mut Connection, is_memory: bool) -> Result<bool> {
    if !is_memory {
        let ver = user_version(conn).unwrap_or(0);
        if ver == SCHEMA_USER_VERSION_TRIGRAM || ver == SCHEMA_USER_VERSION_UNICODE61 {
            let intact = [
                "drive_items_fts",
                "drive_items",
                "sites",
                "drives",
                "local_download_baselines",
            ]
            .iter()
            .all(|tbl| table_exists(conn, tbl).unwrap_or(false));
            if intact {
                return Ok(ver == SCHEMA_USER_VERSION_TRIGRAM);
            }
        }
    }

    if is_memory {
        conn.execute_batch(CORE_SCHEMA_SQL)
            .context("Failed to create SharePoint/OneDrive SQLite schema")?;
    } else {
        let ver = user_version(conn).unwrap_or(0);
        if ver >= SCHEMA_USER_VERSION_UNICODE61 {
            // Re-repair missing tables on an already-stamped DB.
            conn.execute_batch(CORE_SCHEMA_SQL)
                .context("Failed to repair SharePoint/OneDrive SQLite schema")?;
        } else {
            run_migrations(
                conn,
                &[(SCHEMA_USER_VERSION_UNICODE61, migrate_core_schema)],
            )?;
        }
    }

    let tokenizer = ensure_fts5_table(conn, "drive_items_fts", FTS_COLUMNS, None, None)
        .context("Failed to create FTS5 virtual table (drive_items_fts)")?;
    let trigram = tokenizer == FtsTokenizer::Trigram;

    if !is_memory {
        let target = if trigram {
            SCHEMA_USER_VERSION_TRIGRAM
        } else {
            SCHEMA_USER_VERSION_UNICODE61
        };
        set_user_version(conn, target).context("Failed to set SQLite user_version")?;
    }

    Ok(trigram)
}

/// Configures SQLite PRAGMAs and initializes SharePoint schema on a standalone connection.
pub fn init_connection(conn: &mut Connection, is_memory: bool) -> Result<bool> {
    apply_writer_pragmas(conn, &SqlitePoolConfig::default())
        .context("Failed to configure SQLite PRAGMAs")?;
    init_schema(conn, is_memory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_sharepoint_schema_and_user_version_fast_path() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("sharepoint_fastpath.db");

        let first_trigram = {
            let mut conn = Connection::open(&db_path).unwrap();
            let trigram = init_connection(&mut conn, false).unwrap();
            let ver = user_version(&conn).unwrap();
            assert_eq!(
                ver,
                if trigram {
                    SCHEMA_USER_VERSION_TRIGRAM
                } else {
                    SCHEMA_USER_VERSION_UNICODE61
                }
            );
            trigram
        };

        let mut conn2 = Connection::open(&db_path).unwrap();
        assert_eq!(init_connection(&mut conn2, false).unwrap(), first_trigram);
    }

    #[test]
    fn v72_and_v73_caches_get_the_new_path_index_and_keep_baselines() {
        let old_schema = CORE_SCHEMA_SQL.replace(
            "parent_path COLLATE NOCASE, is_folder DESC, name COLLATE NOCASE ASC",
            "parent_path, name COLLATE NOCASE ASC",
        );
        assert_ne!(old_schema, CORE_SCHEMA_SQL);
        for (tokenizer, old_version, new_version) in [
            ("unicode61", 72, SCHEMA_USER_VERSION_UNICODE61),
            ("trigram", 73, SCHEMA_USER_VERSION_TRIGRAM),
        ] {
            let dir = tempdir().unwrap();
            let db_path = dir.path().join("cache.db");
            {
                let conn = Connection::open(&db_path).unwrap();
                conn.execute_batch(&old_schema).unwrap();
                conn.execute_batch(&format!(
                    "CREATE VIRTUAL TABLE drive_items_fts USING fts5({}, tokenize='{tokenizer}');
                     INSERT INTO local_download_baselines
                         (local_path, drive_id, item_id, remote_name, e_tag, downloaded_at)
                     VALUES ('/dl/report.pdf', 'd1', 'i1', 'report.pdf', 'etag-1', 'now');",
                    FTS_COLUMNS.join(", ")
                ))
                .unwrap();
                set_user_version(&conn, old_version).unwrap();
            }
            // The upgrade, then the fast path of a second open.
            for _ in 0..2 {
                let mut conn = Connection::open(&db_path).unwrap();
                assert_eq!(
                    init_connection(&mut conn, false).unwrap(),
                    tokenizer == "trigram"
                );
                assert_eq!(user_version(&conn).unwrap(), new_version);
                let index_sql: String = conn
                    .query_row(
                        "SELECT sql FROM sqlite_master WHERE name = 'idx_drive_items_path'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(
                    index_sql.contains("parent_path COLLATE NOCASE, is_folder DESC"),
                    "{tokenizer}: {index_sql}"
                );
                let e_tag: String = conn
                    .query_row(
                        "SELECT e_tag FROM local_download_baselines WHERE item_id = 'i1'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(e_tag, "etag-1");
            }
        }
    }
}
