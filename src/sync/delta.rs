use std::time::Instant;

use anyhow::Result;
use futures_util::StreamExt;
use tokio::sync::mpsc;

use super::{
    cached_folder_page, decode_root_id, discovery::sync_folder_once, drive_cursor_scope_key,
    encode_root_id, now_rfc3339, run_blocking, DriveSyncRuntime, FOLDER_PAGE_SIZE, MAX_DELTA_PAGES,
    MAX_DELTA_PASSES_PER_SYNC, MAX_RESYNC_ANCESTORS, MAX_RESYNC_PAGES, PARTIAL_RESYNC_SUMMARY,
    RESYNC_FOLDER_CONCURRENCY,
};
use crate::{
    graph::{
        drives::{
            is_access_denied_error, is_delta_unsupported_error, DriveDeltaChange,
            DriveDeltaPageResponse,
        },
        GraphClient,
    },
    models::{CoreEvent, SyncCursor},
    storage::Storage,
};

/// First-connection drive bootstrap with gap closure:
/// 1. Acquire latest delta start token (`?token=latest`) BEFORE reading the folder
/// 2. Read the open folder (`/children`) and persist/emit
/// 3. Immediately catch up any delta changes that occurred during the folder load
///
/// A drive whose delta feed is unsupported, or refused with `403 accessDenied` (a shared
/// folder in someone else's drive, where only the folder is readable), is marked
/// delta-unavailable and the folder is listed directly; later passes poll `/children`.
pub async fn bootstrap_drive_with_delta(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    rt: &mut DriveSyncRuntime,
    drive_id: &str,
    active_parent_id: Option<&str>,
    limit: usize,
) -> Result<()> {
    let seed_link = match graph.get_drive_delta_latest_link(drive_id).await {
        Ok(link) => Some(link),
        Err(err) if is_delta_unsupported_error(&err) || is_access_denied_error(&err) => {
            rt.delta_unsupported_drives.insert(drive_id.to_string());
            None
        }
        Err(err) => return Err(err),
    };

    let page = graph
        .list_children_detailed(drive_id, active_parent_id, Some(limit))
        .await?;
    rt.note_folder_listing(drive_id, active_parent_id, page.complete);
    let mut inferred_root_id = if active_parent_id.is_none() {
        page.items
            .iter()
            .find_map(|i| i.parent_id.clone())
            .filter(|pid| !pid.trim().is_empty() && pid != "root")
    } else {
        None
    };

    if seed_link.is_some() && inferred_root_id.is_none() {
        inferred_root_id = graph.get_drive_root_id_cached(drive_id).await.ok();
    }
    {
        let st = storage.clone();
        let did = drive_id.to_string();
        let pid = active_parent_id.map(str::to_string);
        let complete = page.complete;
        let items_for_db = page.items.clone();
        run_blocking(move || {
            if complete {
                st.replace_folder_children(&did, pid.as_deref(), &items_for_db)
            } else {
                st.upsert_drive_items(&items_for_db).map(|_| ())
            }
        })
        .await?;
    }
    let (items, truncated, progress) = if let Some(seed_url) = seed_link {
        let progress = pull_delta_pages_and_emit(
            graph,
            storage,
            event_tx,
            rt,
            drive_id,
            active_parent_id,
            limit,
            &seed_url,
            inferred_root_id,
        )
        .await?;
        let (items, truncated) =
            cached_folder_page(storage, rt, drive_id, active_parent_id, limit).await?;
        (items, truncated, progress)
    } else {
        (page.items, !page.complete, DeltaProgress::CaughtUp)
    };
    let _ = event_tx.send(CoreEvent::FolderItemsUpdated {
        drive_id: drive_id.to_string(),
        parent_id: active_parent_id.map(str::to_string),
        items,
        truncated,
    });
    rt.note_delta_progress(drive_id, progress);
    Ok(())
}

/// Executes one per-drive delta synchronization pass using the persisted `sync_cursors` row.
/// Falls back to bootstrap-with-delta on first connection, handles `410 Gone`/overflow resync,
/// and advances the stored cursor ONLY after the final page succeeds in SQLite.
pub async fn sync_drive_delta_once(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    rt: &mut DriveSyncRuntime,
    drive_id: &str,
    active_parent_id: Option<&str>,
    limit: usize,
) -> Result<()> {
    if rt.delta_unsupported_drives.contains(drive_id) {
        sync_folder_once(
            graph,
            storage,
            event_tx,
            rt,
            drive_id,
            active_parent_id,
            limit,
        )
        .await?;
        rt.last_delta_at
            .insert(drive_id.to_string(), Instant::now());
        return Ok(());
    }

    let scope_key = drive_cursor_scope_key(drive_id);
    for _ in 0..MAX_DELTA_PASSES_PER_SYNC {
        let st = storage.clone();
        let sk = scope_key.clone();
        let existing_cursor = run_blocking(move || st.get_sync_cursor(&sk)).await?;
        let Some(saved_delta_link) = existing_cursor
            .as_ref()
            .and_then(|c| c.delta_link.clone())
            .filter(|s| !s.trim().is_empty())
        else {
            return bootstrap_drive_with_delta(
                graph,
                storage,
                event_tx,
                rt,
                drive_id,
                active_parent_id,
                limit,
            )
            .await;
        };

        let mut known_root_id = decode_root_id(existing_cursor.as_ref());
        if known_root_id.is_none() {
            known_root_id = graph.get_drive_root_id_cached(drive_id).await.ok();
        }
        let progress = pull_delta_pages_and_emit(
            graph,
            storage,
            event_tx,
            rt,
            drive_id,
            active_parent_id,
            limit,
            &saved_delta_link,
            known_root_id,
        )
        .await?;
        rt.note_delta_progress(drive_id, progress);
        if progress == DeltaProgress::CaughtUp {
            break;
        }
        // Still behind: the cursor now points at the next unread page, so go again.
    }
    Ok(())
}

/// Where a delta pull left the drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeltaProgress {
    /// The change feed was read to its end; the cursor is a `deltaLink`.
    CaughtUp,
    /// The page budget ran out first; the cursor is the `nextLink` to continue from.
    MorePending,
}

enum DeltaPullStatus {
    Completed,
    /// The page budget ran out; the cursor was saved at the next unread page.
    MorePending,
    ResyncRequired {
        location: Option<String>,
        known_root_id: Option<String>,
    },
}

#[allow(clippy::too_many_arguments)]
async fn pull_delta_pages_once(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    rt: &DriveSyncRuntime,
    drive_id: &str,
    active_parent_id: Option<&str>,
    limit: usize,
    start_url: &str,
    mut known_root_id: Option<String>,
) -> Result<DeltaPullStatus> {
    let scope_key = drive_cursor_scope_key(drive_id);
    let mut next_url = start_url.to_string();
    let mut changed_items = false;
    let mut pages_read = 0usize;
    let mut more_pending = false;

    loop {
        pages_read += 1;

        match graph.get_drive_delta_page(drive_id, &next_url).await? {
            DriveDeltaPageResponse::ResyncRequired { location, .. } => {
                return Ok(DeltaPullStatus::ResyncRequired {
                    location,
                    known_root_id,
                });
            }
            DriveDeltaPageResponse::Page(page) => {
                for ch in &page.changes {
                    if let DriveDeltaChange::Root { id } = ch {
                        if !id.trim().is_empty() {
                            known_root_id = Some(id.clone());
                        }
                    }
                }

                // The cursor moves only with a page it belongs to, in that page's
                // transaction: to the deltaLink on the last page, or, when the budget for
                // this pull is spent, to the nextLink so the following pull continues
                // there. Pages in between leave it alone, so a failure replays from the
                // last saved position.
                let budget_spent = pages_read >= MAX_DELTA_PAGES;
                let resume_link = match &page.next_link {
                    None => Some(page.delta_link.as_ref().ok_or_else(|| {
                        anyhow::anyhow!("Graph final delta page returned no @odata.deltaLink")
                    })?),
                    Some(next) if budget_spent => Some(next),
                    Some(_) => None,
                };
                let commit_cursor = resume_link.map(|link| SyncCursor {
                    scope_key: scope_key.clone(),
                    delta_link: Some(link.clone()),
                    history_next_link: encode_root_id(known_root_id.as_deref()),
                    last_synced_at: now_rfc3339(),
                });

                let st = storage.clone();
                let did = drive_id.to_string();
                let changes = page.changes;
                let root_for_db = known_root_id.clone();
                let outcome = run_blocking(move || {
                    st.apply_delta_page(
                        &did,
                        &changes,
                        root_for_db.as_deref(),
                        commit_cursor.as_ref(),
                    )
                })
                .await?;
                if let Some(det) = outcome.detected_root_id {
                    known_root_id = Some(det);
                }
                changed_items |= outcome.upserted_count > 0 || outcome.deleted_count > 0;

                match page.next_link {
                    Some(_) if budget_spent => {
                        more_pending = true;
                        break;
                    }
                    Some(next) => next_url = next,
                    None => break,
                }
            }
        }
    }

    // A replay might find an item's new parent already saved by a previous partial pull.
    // Read the active folder after any changed pass so the old parent loses moved items.
    if changed_items {
        let (items, truncated) =
            cached_folder_page(storage, rt, drive_id, active_parent_id, limit).await?;
        let _ = event_tx.send(CoreEvent::FolderItemsUpdated {
            drive_id: drive_id.to_string(),
            parent_id: active_parent_id.map(str::to_string),
            items,
            truncated,
        });
    }

    Ok(if more_pending {
        DeltaPullStatus::MorePending
    } else {
        DeltaPullStatus::Completed
    })
}

#[allow(clippy::too_many_arguments)]
async fn pull_delta_pages_and_emit(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    rt: &mut DriveSyncRuntime,
    drive_id: &str,
    active_parent_id: Option<&str>,
    limit: usize,
    start_url: &str,
    known_root_id: Option<String>,
) -> Result<DeltaProgress> {
    match pull_delta_pages_once(
        graph,
        storage,
        event_tx,
        rt,
        drive_id,
        active_parent_id,
        limit,
        start_url,
        known_root_id,
    )
    .await?
    {
        DeltaPullStatus::Completed => Ok(DeltaProgress::CaughtUp),
        DeltaPullStatus::MorePending => Ok(DeltaProgress::MorePending),
        DeltaPullStatus::ResyncRequired {
            location,
            known_root_id,
        } => {
            resync_drive_after_410_or_overflow(
                graph,
                storage,
                event_tx,
                rt,
                drive_id,
                active_parent_id,
                limit,
                location,
                known_root_id,
            )
            .await?;
            // A resync ends on a fresh deltaLink, so the drive is caught up.
            Ok(DeltaProgress::CaughtUp)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resync_drive_after_410_or_overflow(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    rt: &mut DriveSyncRuntime,
    drive_id: &str,
    active_parent_id: Option<&str>,
    limit: usize,
    location: Option<String>,
    mut known_root_id: Option<String>,
) -> Result<()> {
    let scope_key = drive_cursor_scope_key(drive_id);

    // Tier 1: If Graph returned a `Location` header on 410 Gone, attempt a bounded authoritative resync.
    if let Some(loc_url) = location.filter(|s| !s.trim().is_empty()) {
        let mut next_url = loc_url;
        let mut collected: Vec<DriveDeltaChange> = Vec::new();
        let mut final_delta_link: Option<String> = None;
        let mut bounded_ok = true;

        for _ in 0..MAX_RESYNC_PAGES {
            match graph.get_drive_delta_page(drive_id, &next_url).await {
                Ok(DriveDeltaPageResponse::Page(page)) => {
                    for ch in &page.changes {
                        if let DriveDeltaChange::Root { id } = ch {
                            if !id.trim().is_empty() {
                                known_root_id = Some(id.clone());
                            }
                        }
                    }
                    collected.extend(page.changes);
                    if let Some(next) = page.next_link {
                        next_url = next;
                    } else {
                        final_delta_link = page.delta_link;
                        break;
                    }
                }
                _ => {
                    bounded_ok = false;
                    break;
                }
            }
        }

        if bounded_ok {
            if let Some(dl) = final_delta_link {
                let cursor = SyncCursor {
                    scope_key: scope_key.clone(),
                    delta_link: Some(dl),
                    history_next_link: encode_root_id(known_root_id.as_deref()),
                    last_synced_at: now_rfc3339(),
                };
                let st = storage.clone();
                let did = drive_id.to_string();
                let root_for_db = known_root_id.clone();
                run_blocking(move || {
                    st.replace_drive_items_from_resync(
                        &did,
                        &collected,
                        root_for_db.as_deref(),
                        &cursor,
                    )
                })
                .await?;
                // The resync enumerated the whole drive, so the cache is now the full picture.
                rt.incomplete_folders.retain(|(drive, _)| drive != drive_id);
                let (items, truncated) =
                    cached_folder_page(storage, rt, drive_id, active_parent_id, limit).await?;
                let _ = event_tx.send(CoreEvent::FolderItemsUpdated {
                    drive_id: drive_id.to_string(),
                    parent_id: active_parent_id.map(str::to_string),
                    items,
                    truncated,
                });
                // Hand back the SQLite page cache the whole-drive rewrite grew.
                let st = storage.clone();
                let _ = run_blocking(move || {
                    st.shrink_memory();
                    Ok(())
                })
                .await;
                return Ok(());
            }
        }
    }

    // Tier 2: Overflow or no/failed `Location` header — seed fresh `?token=latest` BEFORE
    // authoritatively reconciling root + active folder, then catch up any gap delta.
    let fresh_seed = graph.get_drive_delta_latest_link(drive_id).await?;

    // The folders between the root and the open one are re-listed too, so walking back up
    // the breadcrumb never shows rows the resync could not check. Read the chain from the
    // cache before the root re-list can drop part of it.
    let ancestors = match active_parent_id {
        Some(pid) => {
            let st = storage.clone();
            let did = drive_id.to_string();
            let pid = pid.to_string();
            let root_for_db = known_root_id.clone();
            run_blocking(move || cached_ancestor_ids(&st, &did, &pid, root_for_db.as_deref()))
                .await?
        }
        None => Vec::new(),
    };

    // Always reconcile root on overflow/410 so deleted/added root items are never stale.
    // The root is listed in full only when it is the folder on screen.
    // Fetch root, active folder, and cached ancestors concurrently under a bounded cap
    // (after `fresh_seed` was acquired for gap closure).
    let root_limit = if active_parent_id.is_none() {
        limit
    } else {
        FOLDER_PAGE_SIZE
    };
    let mut folder_requests: Vec<(Option<String>, usize, bool)> =
        Vec::with_capacity(1 + usize::from(active_parent_id.is_some()) + ancestors.len());
    folder_requests.push((None, root_limit, true));
    if let Some(pid) = active_parent_id {
        folder_requests.push((Some(pid.to_string()), limit, true));
        for ancestor in &ancestors {
            folder_requests.push((Some(ancestor.clone()), FOLDER_PAGE_SIZE, false));
        }
    }
    let fetched_folders: Vec<_> = futures_util::stream::iter(folder_requests)
        .map(|(folder_id, lim, required)| async move {
            let res = graph
                .list_children_detailed(drive_id, folder_id.as_deref(), Some(lim))
                .await;
            (folder_id, required, res)
        })
        .buffered(RESYNC_FOLDER_CONCURRENCY)
        .collect()
        .await;

    for (folder_id, required, res) in fetched_folders {
        let page = match res {
            Ok(page) => page,
            Err(err) if required => return Err(err),
            // An ancestor that is gone or unreadable is left for its own visit to settle;
            // it must not stop the open folder from being brought up to date.
            Err(_) => continue,
        };
        if folder_id.is_none() {
            if let Some(det_root) = page
                .items
                .iter()
                .find_map(|i| i.parent_id.clone())
                .filter(|pid| !pid.trim().is_empty() && pid != "root")
            {
                known_root_id = Some(det_root);
            }
            if known_root_id.is_none() {
                known_root_id = graph.get_drive_root_id_cached(drive_id).await.ok();
            }
        }
        rt.note_folder_listing(drive_id, folder_id.as_deref(), page.complete);
        let st = storage.clone();
        let did = drive_id.to_string();
        let fid = folder_id.clone();
        let complete = page.complete;
        let items = page.items;
        run_blocking(move || {
            if complete {
                st.replace_folder_children(&did, fid.as_deref(), &items)
            } else {
                st.upsert_drive_items(&items).map(|_| ())
            }
        })
        .await?;
    }
    let (items, truncated) =
        cached_folder_page(storage, rt, drive_id, active_parent_id, limit).await?;
    let _ = event_tx.send(CoreEvent::FolderItemsUpdated {
        drive_id: drive_id.to_string(),
        parent_id: active_parent_id.map(str::to_string),
        items,
        truncated,
    });

    // Catch up any edits that occurred while reconciling root + active folder and commit cursor.
    match pull_delta_pages_once(
        graph,
        storage,
        event_tx,
        rt,
        drive_id,
        active_parent_id,
        limit,
        &fresh_seed,
        known_root_id,
    )
    .await?
    {
        // Folders other than the root, the open one and its ancestors were not checked.
        // Their cached rows stay (stale beats missing offline) and refresh when opened.
        DeltaPullStatus::Completed | DeltaPullStatus::MorePending => {
            let _ = event_tx.send(CoreEvent::SyncStateChanged {
                busy: false,
                summary: PARTIAL_RESYNC_SUMMARY.to_string(),
            });
            Ok(())
        }
        DeltaPullStatus::ResyncRequired { .. } => {
            anyhow::bail!("Graph requested another drive resync")
        }
    }
}

/// The cached folders strictly between the drive root and `folder_id`, nearest first.
/// Stops at the root, at a row the cache does not hold, or after `MAX_RESYNC_ANCESTORS`.
fn cached_ancestor_ids(
    storage: &Storage,
    drive_id: &str,
    folder_id: &str,
    root_id: Option<&str>,
) -> Result<Vec<String>> {
    let is_root = |id: &str| id.trim().is_empty() || id == "root" || Some(id) == root_id;
    let mut ancestors = Vec::new();
    let mut current = folder_id.to_string();
    while ancestors.len() < MAX_RESYNC_ANCESTORS {
        let Some(item) = storage.get_drive_item(drive_id, &current)? else {
            break;
        };
        let Some(parent) = item.parent_id.filter(|p| !is_root(p)) else {
            break;
        };
        if parent == folder_id || ancestors.contains(&parent) {
            break; // A cycle in a corrupt cache must not spin.
        }
        ancestors.push(parent.clone());
        current = parent;
    }
    Ok(ancestors)
}
