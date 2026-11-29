//! Shared OneDrive & SharePoint drive operations (upload baselines, rename/move cache sync, search).

use std::path::Path;

use anyhow::{Context, Result};

use crate::{
    graph::{
        drives::{ConflictBehavior, UploadOptions},
        GraphClient,
    },
    models::{DownloadBaseline, DownloadedFile, DriveItem},
    storage::Storage,
};

pub const DEFAULT_TEXT_PREVIEW_MAX_BYTES: usize = 256 * 1024;

pub fn record_download_baseline(
    storage: &Storage,
    item: &DriveItem,
    downloaded: &mut DownloadedFile,
) {
    downloaded.drive_id = Some(item.effective_drive_id().to_string());
    downloaded.item_id = Some(item.effective_item_id().to_string());
    downloaded.e_tag = item.e_tag.clone();
    downloaded.c_tag = item.c_tag.clone();
    let baseline = DownloadBaseline {
        local_path: crate::storage::drives::normalize_local_baseline_path(&downloaded.path),
        drive_id: item.effective_drive_id().to_string(),
        item_id: item.effective_item_id().to_string(),
        parent_id: item.parent_id.clone(),
        parent_path: item.parent_path.clone(),
        remote_name: item.name.clone(),
        e_tag: item.e_tag.clone(),
        c_tag: item.c_tag.clone(),
        last_modified_at: item.last_modified_at.clone(),
        downloaded_at: chrono::Utc::now().to_rfc3339(),
    };
    let _ = storage.upsert_download_baseline(&baseline);
}

#[allow(clippy::too_many_arguments)]
pub fn resolve_upload_options_for_local_file(
    storage: &Storage,
    drive_id: &str,
    parent_id: Option<&str>,
    parent_path: Option<&str>,
    remote_name_override: Option<&str>,
    local_path: &Path,
    explicit_if_match: Option<&str>,
    explicit_conflict: Option<ConflictBehavior>,
) -> UploadOptions {
    let target_name = remote_name_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            local_path
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        });
    let matched_baseline = target_name.as_deref().and_then(|name| {
        storage
            .get_download_baseline(local_path)
            .ok()
            .flatten()
            .filter(|b| {
                b.drive_id == drive_id
                    && b.remote_name.eq_ignore_ascii_case(name)
                    && upload_parent_matches_baseline(b, parent_id, parent_path)
            })
    });

    let clean_if_match = explicit_if_match
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if clean_if_match.is_some() {
        return UploadOptions {
            conflict_behavior: explicit_conflict,
            if_match: clean_if_match,
            expected_c_tag: None,
            target_item_id: matched_baseline.map(|b| b.item_id),
        };
    }
    if let Some(conflict) = explicit_conflict {
        return UploadOptions {
            conflict_behavior: Some(conflict),
            if_match: None,
            expected_c_tag: None,
            target_item_id: None,
        };
    }

    if let Some(baseline) = matched_baseline {
        let e_tag = baseline
            .e_tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let c_tag = baseline
            .c_tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if e_tag.is_some() || c_tag.is_some() {
            return UploadOptions {
                conflict_behavior: None,
                if_match: e_tag,
                expected_c_tag: c_tag,
                target_item_id: Some(baseline.item_id),
            };
        }
    }

    UploadOptions::default()
}

pub fn refresh_download_baseline_after_upload(
    storage: &Storage,
    local_path: &Path,
    uploaded: &DriveItem,
    _used_options: &UploadOptions,
) {
    let baseline = DownloadBaseline {
        local_path: crate::storage::drives::normalize_local_baseline_path(local_path),
        drive_id: uploaded.effective_drive_id().to_string(),
        item_id: uploaded.effective_item_id().to_string(),
        parent_id: uploaded.parent_id.clone(),
        parent_path: uploaded.parent_path.clone(),
        remote_name: uploaded.name.clone(),
        e_tag: uploaded.e_tag.clone(),
        c_tag: uploaded.c_tag.clone(),
        last_modified_at: uploaded.last_modified_at.clone(),
        downloaded_at: chrono::Utc::now().to_rfc3339(),
    };
    let _ = storage.update_download_baseline_if_same_item(&baseline);
}

fn upload_parent_matches_baseline(
    baseline: &DownloadBaseline,
    target_parent_id: Option<&str>,
    target_parent_path: Option<&str>,
) -> bool {
    fn norm_pid(p: Option<&str>) -> Option<&str> {
        p.map(str::trim).filter(|s| !s.is_empty() && *s != "root")
    }
    fn norm_pp(p: &str) -> String {
        let t = p.trim().trim_end_matches('/');
        if t.is_empty() || t == "/" {
            String::new()
        } else if t.starts_with('/') {
            t.to_string()
        } else {
            format!("/{t}")
        }
    }

    let t_pid = norm_pid(target_parent_id);
    let b_pid = norm_pid(baseline.parent_id.as_deref());
    let b_pp = norm_pp(&baseline.parent_path);
    let t_pp = target_parent_path.map(norm_pp);

    match (t_pid, b_pid) {
        (None, None) => b_pp.is_empty(),
        (None, Some(_)) => b_pp.is_empty() && t_pp.as_deref().unwrap_or("").is_empty(),
        (Some(tp), Some(bp)) if tp == bp => true,
        _ => t_pp
            .as_deref()
            .is_some_and(|tp| tp.eq_ignore_ascii_case(&b_pp)),
    }
}

pub async fn search_items_combined(
    graph: &GraphClient,
    storage: &Storage,
    query: &str,
    drive_id: Option<&str>,
    remote: bool,
    limit: usize,
) -> Result<Vec<DriveItem>> {
    if query.trim().is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    if !remote {
        return Ok(storage
            .search_items(query, drive_id, limit)?
            .into_iter()
            .map(|h| h.item)
            .collect());
    }

    let remote_items = if let Some(did) = drive_id {
        graph.search_drive(did, query, limit).await?
    } else {
        match graph.search_across_sites(query, limit).await {
            Ok(items) => items,
            Err(cross_err) => {
                // Fallback to personal drive search when `/search/query` is unavailable
                let me = graph.get_my_drive().await.with_context(|| {
                    format!(
                        "Cross-site search failed ({cross_err:#}); personal drive fallback failed"
                    )
                })?;
                graph
                    .search_drive(&me.id, query, limit)
                    .await
                    .with_context(|| {
                        format!(
                            "Cross-site search failed ({cross_err:#}); personal drive search fallback failed"
                        )
                    })?
            }
        }
    };

    let _ = storage.upsert_drive_items(&remote_items);

    let mut results = Vec::with_capacity(limit.min(remote_items.len()));
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for item in remote_items {
        if results.len() >= limit {
            break;
        }
        if seen.insert((item.drive_id.clone(), item.id.clone())) {
            results.push(item);
        }
    }

    if results.len() < limit {
        let local_items =
            storage.search_items(query, drive_id, limit.saturating_add(seen.len()))?;
        for hit in local_items {
            if results.len() >= limit {
                break;
            }
            if seen.insert((hit.item.drive_id.clone(), hit.item.id.clone())) {
                results.push(hit.item);
            }
        }
    }

    Ok(results)
}

/// Resolves pre-PATCH folder path when needed (so `upsert_drive_item_after_move` can rewrite
/// cached descendant paths even when the target folder row was not yet cached), executes
/// `rename_or_move_item`, and updates the SQLite cache atomically.
pub async fn rename_or_move_item_cached(
    graph: &GraphClient,
    storage: &Storage,
    drive_id: &str,
    item_id: &str,
    known_pre_patch_item: Option<&DriveItem>,
    new_name: Option<&str>,
    new_parent_id: Option<&str>,
) -> Result<DriveItem> {
    let pre_patch_folder_path = match known_pre_patch_item {
        Some(item) => item.is_folder.then(|| item.display_path()),
        None => {
            let folder_cached = storage
                .get_drive_item(drive_id, item_id)
                .ok()
                .flatten()
                .is_some();
            if !folder_cached
                && !storage
                    .has_cached_child_for_parent(drive_id, item_id)
                    .unwrap_or(false)
                && storage.has_nested_drive_items(drive_id).unwrap_or(false)
            {
                graph
                    .get_item(drive_id, item_id)
                    .await
                    .ok()
                    .filter(|existing| existing.is_folder)
                    .map(|existing| existing.display_path())
            } else {
                None
            }
        }
    };
    let updated = graph
        .rename_or_move_item(drive_id, item_id, new_name, new_parent_id)
        .await?;
    let _ = storage.upsert_drive_item_after_move(&updated, pre_patch_folder_path.as_deref());
    Ok(updated)
}
