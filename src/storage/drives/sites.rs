use anyhow::Result;
use rusqlite::{params, Connection, Row};

use crate::models::{DriveInfo, SharePointSite};

// ---------------------------------------------------------------------------
// Sites
// ---------------------------------------------------------------------------

pub fn upsert_sites(conn: &mut Connection, sites: &[SharePointSite]) -> Result<()> {
    upsert_sites_inner(conn, sites, false)
}

/// Upserts an authoritative site list with exact follow state (reflecting site unfollows).
pub fn upsert_sites_with_follow_state(
    conn: &mut Connection,
    sites: &[SharePointSite],
) -> Result<()> {
    upsert_sites_inner(conn, sites, true)
}

fn upsert_sites_inner(
    conn: &mut Connection,
    sites: &[SharePointSite],
    authoritative_follow_state: bool,
) -> Result<()> {
    let tx = conn.transaction()?;
    {
        if authoritative_follow_state {
            tx.execute(
                "UPDATE sites SET is_followed = 0 WHERE is_followed != 0",
                [],
            )?;
        }
        if !sites.is_empty() {
            let follow_expr = if authoritative_follow_state {
                "excluded.is_followed"
            } else {
                "MAX(sites.is_followed, excluded.is_followed)"
            };
            let sql = format!(
                "
                INSERT INTO sites (id, name, display_name, description, web_url, is_followed, created_at, last_modified_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    display_name = excluded.display_name,
                    description = COALESCE(excluded.description, sites.description),
                    web_url = COALESCE(excluded.web_url, sites.web_url),
                    is_followed = {follow_expr},
                    created_at = COALESCE(excluded.created_at, sites.created_at),
                    last_modified_at = COALESCE(excluded.last_modified_at, sites.last_modified_at)
                "
            );
            let mut stmt = tx.prepare_cached(&sql)?;
            for s in sites {
                stmt.execute(params![
                    s.id,
                    s.name,
                    s.display_name,
                    s.description,
                    s.web_url,
                    if s.is_followed { 1i32 } else { 0i32 },
                    s.created_at,
                    s.last_modified_at,
                ])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn list_sites(conn: &Connection) -> Result<Vec<SharePointSite>> {
    let mut stmt = conn.prepare_cached(
        "
        SELECT id, name, display_name, description, web_url, is_followed, created_at, last_modified_at
        FROM sites
        ORDER BY is_followed DESC, display_name COLLATE NOCASE ASC
        ",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SharePointSite {
            id: row.get(0)?,
            name: row.get(1)?,
            display_name: row.get(2)?,
            description: row.get(3)?,
            web_url: row.get(4)?,
            is_followed: row.get::<_, i32>(5)? != 0,
            created_at: row.get(6)?,
            last_modified_at: row.get(7)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

// ---------------------------------------------------------------------------
// Drives
// ---------------------------------------------------------------------------

pub fn upsert_drives(conn: &mut Connection, drives: &[DriveInfo]) -> Result<()> {
    if drives.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "
            INSERT INTO drives (id, name, drive_type, site_id, site_name, web_url, owner_name, quota_total, quota_used, quota_remaining, quota_state)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                drive_type = excluded.drive_type,
                site_id = COALESCE(excluded.site_id, drives.site_id),
                site_name = COALESCE(excluded.site_name, drives.site_name),
                web_url = COALESCE(excluded.web_url, drives.web_url),
                owner_name = COALESCE(excluded.owner_name, drives.owner_name),
                quota_total = COALESCE(excluded.quota_total, drives.quota_total),
                quota_used = COALESCE(excluded.quota_used, drives.quota_used),
                quota_remaining = COALESCE(excluded.quota_remaining, drives.quota_remaining),
                quota_state = COALESCE(excluded.quota_state, drives.quota_state)
            ",
        )?;
        for d in drives {
            stmt.execute(params![
                d.id,
                d.name,
                d.drive_type,
                d.site_id,
                d.site_name,
                d.web_url,
                d.owner_name,
                d.quota_total.map(|v| v as i64),
                d.quota_used.map(|v| v as i64),
                d.quota_remaining.map(|v| v as i64),
                d.quota_state,
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn list_drives(conn: &Connection, site_id: Option<&str>) -> Result<Vec<DriveInfo>> {
    let map_row = |row: &Row<'_>| -> rusqlite::Result<DriveInfo> {
        Ok(DriveInfo {
            id: row.get(0)?,
            name: row.get(1)?,
            drive_type: row.get(2)?,
            site_id: row.get(3)?,
            site_name: row.get(4)?,
            web_url: row.get(5)?,
            owner_name: row.get(6)?,
            quota_total: row.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u64),
            quota_used: row.get::<_, Option<i64>>(8)?.map(|v| v.max(0) as u64),
            quota_remaining: row.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u64),
            quota_state: row.get(10)?,
        })
    };

    if let Some(sid) = site_id.map(str::trim).filter(|s| !s.is_empty()) {
        let mut stmt = conn.prepare_cached(
            "
            SELECT id, name, drive_type, site_id, site_name, web_url, owner_name,
                   quota_total, quota_used, quota_remaining, quota_state
            FROM drives
            WHERE site_id = ?1
            ORDER BY name COLLATE NOCASE ASC
            ",
        )?;
        let rows = stmt.query_map([sid], map_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        let mut stmt = conn.prepare_cached(
            "
            SELECT id, name, drive_type, site_id, site_name, web_url, owner_name,
                   quota_total, quota_used, quota_remaining, quota_state
            FROM drives
            ORDER BY (site_id IS NOT NULL) ASC, site_name COLLATE NOCASE ASC, name COLLATE NOCASE ASC
            ",
        )?;
        let rows = stmt.query_map([], map_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}
