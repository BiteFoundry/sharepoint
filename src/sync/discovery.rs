use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use futures_util::StreamExt;
use tokio::sync::mpsc;

use super::{
    classify_sync_error,
    delta::{bootstrap_drive_with_delta, sync_drive_delta_once},
    drive_cursor_scope_key, effective_folder_limit, merge_sidebar_sites, run_blocking,
    sites_for_drive_refresh, DriveSyncRuntime, ErrorBackoffState, FocusTarget, FocusViewKind,
    SyncErrorKind, SyncSharedState, AUTH_EXPIRY_PAUSE_SECS, FOLDER_PAGE_SIZE,
    SIDEBAR_SITE_DISCOVERY_LIMIT, SITE_DRIVE_FETCH_CONCURRENCY,
};
use crate::{
    graph::GraphClient,
    models::{
        CoreEvent, SharePointSite, VirtualListAvailability, VirtualListKind, POLL_RETRY_SUMMARY,
    },
    storage::Storage,
};

pub(super) struct CoreDiscoveryOutcome {
    pub(super) startup_root: Option<(String, bool)>,
    pub(super) handled_focus: Option<(String, Option<String>)>,
}

pub(super) async fn sync_core_discovery(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &Arc<SyncSharedState>,
    backoff: &mut ErrorBackoffState,
    rt: &mut DriveSyncRuntime,
    pre_focus: &FocusTarget,
) -> CoreDiscoveryOutcome {
    let overlap_folder = if pre_focus.view_kind == FocusViewKind::Folder {
        pre_focus.active_drive_id.clone().map(|did| {
            (
                did,
                pre_focus.active_parent_id.clone(),
                effective_folder_limit(pre_focus.active_limit),
            )
        })
    } else {
        None
    };
    let overlap_drive_id = overlap_folder.as_ref().map(|(did, _, _)| did.clone());
    let rt_delta_unsupported = rt.delta_unsupported_drives.clone();
    let active_rt_seed = overlap_folder
        .as_ref()
        .map(|(did, _, _)| rt.snapshot_for_drive(did));
    let active_site_id = pre_focus.active_site_id.as_deref();

    let me_fut = async {
        if let Ok(me) = graph.get_me().await {
            let _ = event_tx.send(CoreEvent::ProfileLoaded(me));
        }
    };

    let my_drive_fut = async {
        match graph.get_my_drive().await {
            Ok(drive) => {
                let st = storage.clone();
                let d = drive.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = st.upsert_drives(std::slice::from_ref(&d));
                })
                .await;
                let _ = event_tx.send(CoreEvent::MyDriveLoaded(drive.clone()));
                let skipped_for_active = overlap_drive_id.as_deref() == Some(drive.id.as_str());
                let mut local_rt = DriveSyncRuntime::default();
                if rt_delta_unsupported.contains(&drive.id) {
                    local_rt.delta_unsupported_drives.insert(drive.id.clone());
                }
                let needs_bootstrap = if !skipped_for_active
                    && !local_rt.delta_unsupported_drives.contains(&drive.id)
                {
                    let st = storage.clone();
                    let scope = drive_cursor_scope_key(&drive.id);
                    run_blocking(move || st.get_sync_cursor(&scope))
                        .await
                        .is_ok_and(|cursor| cursor.is_none())
                } else {
                    false
                };
                let root_load = if needs_bootstrap {
                    let loaded = bootstrap_drive_with_delta(
                        graph,
                        storage,
                        event_tx,
                        &mut local_rt,
                        &drive.id,
                        None,
                        FOLDER_PAGE_SIZE,
                    )
                    .await
                    .is_ok();
                    Some((drive.id.clone(), loaded, local_rt))
                } else {
                    None
                };
                Ok((drive.id, root_load))
            }
            Err(err) => Err(err),
        }
    };

    let active_folder_fut = async {
        let (did, parent_id, limit) = overlap_folder?;
        let mut local_rt = active_rt_seed.unwrap_or_default();
        let res = sync_drive_delta_once(
            graph,
            storage,
            event_tx,
            &mut local_rt,
            &did,
            parent_id.as_deref(),
            limit,
        )
        .await;
        Some((did, parent_id, res, local_rt))
    };

    let sites_fut = sync_sites_once(graph, storage, event_tx, active_site_id);
    let recent_fut = fetch_and_emit_virtual_list(graph, storage, event_tx, VirtualListKind::Recent);
    let shared_fut =
        fetch_and_emit_virtual_list(graph, storage, event_tx, VirtualListKind::SharedWithMe);

    let ((), my_drive_res, active_res, (), recent_unavail, shared_unavail) = tokio::join!(
        me_fut,
        my_drive_fut,
        active_folder_fut,
        sites_fut,
        recent_fut,
        shared_fut,
    );

    apply_virtual_availability(rt, VirtualListKind::Recent, recent_unavail);
    apply_virtual_availability(rt, VirtualListKind::SharedWithMe, shared_unavail);

    let mut startup_root = None;
    let mut my_drive_id = None;
    match my_drive_res {
        Ok((did, root_load)) => {
            my_drive_id = Some(did);
            if let Some((boot_did, loaded, local_rt)) = root_load {
                rt.merge_drive_state(&boot_did, &local_rt);
                startup_root = Some((boot_did, loaded));
            }
            shared.clear_auth_pause();
            backoff.record_success();
        }
        Err(err) => {
            handle_poll_error(&err, shared, backoff, event_tx);
        }
    }

    let mut handled_focus = None;
    if let Some((did, parent_id, res, local_rt)) = active_res {
        rt.merge_drive_state(&did, &local_rt);
        let ok = match res {
            Ok(()) => true,
            Err(err) => {
                handle_poll_error(&err, shared, backoff, event_tx);
                false
            }
        };
        if startup_root.is_none()
            && parent_id.is_none()
            && my_drive_id.as_deref() == Some(did.as_str())
        {
            startup_root = Some((did.clone(), ok));
        }
        handled_focus = Some((did, parent_id));
    }

    CoreDiscoveryOutcome {
        startup_root,
        handled_focus,
    }
}

fn apply_virtual_availability(
    rt: &mut DriveSyncRuntime,
    kind: VirtualListKind,
    unavailable: Option<bool>,
) {
    match unavailable {
        Some(true) => {
            rt.virtual_unavailable.insert(kind);
        }
        Some(false) => {
            rt.virtual_unavailable.remove(&kind);
        }
        None => {}
    }
}

async fn fetch_and_emit_virtual_list(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    kind: VirtualListKind,
) -> Option<bool> {
    let fetch = graph.fetch_virtual_list(kind, 50).await.ok()?;
    let unavailable = match &fetch.status.availability {
        VirtualListAvailability::Available => {
            let st = storage.clone();
            let items_for_db = fetch.items.clone();
            let _ = tokio::task::spawn_blocking(move || match kind {
                VirtualListKind::Recent => {
                    let _ = st.replace_recent_items(&items_for_db);
                }
                VirtualListKind::SharedWithMe => {
                    let _ = st.replace_shared_items(&items_for_db);
                }
            })
            .await;
            match kind {
                VirtualListKind::Recent => {
                    let _ = event_tx.send(CoreEvent::RecentItemsUpdated(fetch.items));
                }
                VirtualListKind::SharedWithMe => {
                    let _ = event_tx.send(CoreEvent::SharedItemsUpdated(fetch.items));
                }
            }
            false
        }
        VirtualListAvailability::Unavailable { .. } => true,
    };
    let _ = event_tx.send(CoreEvent::VirtualListStatusUpdated {
        kind,
        status: fetch.status,
    });
    Some(unavailable)
}

pub(super) async fn sync_virtual_list_once(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    rt: &mut DriveSyncRuntime,
    kind: VirtualListKind,
) {
    let unavailable = fetch_and_emit_virtual_list(graph, storage, event_tx, kind).await;
    apply_virtual_availability(rt, kind, unavailable);
}

pub(super) async fn sync_sites_once(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    active_site_id: Option<&str>,
) {
    let (followed_res, discovered_res) = tokio::join!(
        graph.list_followed_sites(),
        graph.list_sites(Some("*"), SIDEBAR_SITE_DISCOVERY_LIMIT),
    );
    let authoritative_follow = followed_res.is_ok();
    let combined: Vec<SharePointSite> = merge_sidebar_sites(
        followed_res.unwrap_or_default(),
        discovered_res.unwrap_or_default(),
    );
    if authoritative_follow || !combined.is_empty() {
        let st = storage.clone();
        let sites_for_db = combined.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if authoritative_follow {
                let _ = st.upsert_sites_with_follow_state(&sites_for_db);
            } else {
                let _ = st.upsert_sites(&sites_for_db);
            }
        })
        .await;
    }
    if !combined.is_empty() || authoritative_follow {
        let _ = event_tx.send(CoreEvent::SitesUpdated(combined.clone()));
        let mut targets: Vec<(String, Option<String>)> =
            sites_for_drive_refresh(&combined, active_site_id)
                .into_iter()
                .map(|site| (site.id.clone(), Some(site.effective_name().to_string())))
                .collect();
        if let Some(sid) = active_site_id.map(str::trim).filter(|s| !s.is_empty()) {
            if !targets.iter().any(|(id, _)| id == sid) {
                targets.push((sid.to_string(), None));
            }
        }
        // `buffered` preserves site priority order (followed sites first, ensuring deterministic
        // initial SharePoint library selection) while overlapping up to 4 drive fetches.
        let mut stream = futures_util::stream::iter(targets)
            .map(|(site_id, site_name)| async move {
                let res = graph.list_site_drives(&site_id, site_name.as_deref()).await;
                (site_id, res)
            })
            .buffered(SITE_DRIVE_FETCH_CONCURRENCY);
        while let Some((site_id, res)) = stream.next().await {
            if let Ok(drives) = res {
                let st = storage.clone();
                let drives_for_db = drives.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = st.upsert_drives(&drives_for_db);
                })
                .await;
                let _ = event_tx.send(CoreEvent::DrivesUpdated { site_id, drives });
            }
        }
    }
}

pub(super) async fn sync_folder_once(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    rt: &mut DriveSyncRuntime,
    drive_id: &str,
    parent_id: Option<&str>,
    limit: usize,
) -> Result<()> {
    let page = graph
        .list_children_detailed(drive_id, parent_id, Some(limit))
        .await?;
    rt.note_folder_listing(drive_id, parent_id, page.complete);
    {
        let st = storage.clone();
        let did = drive_id.to_string();
        let pid = parent_id.map(str::to_string);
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
    let _ = event_tx.send(CoreEvent::FolderItemsUpdated {
        drive_id: drive_id.to_string(),
        parent_id: parent_id.map(str::to_string),
        items: page.items,
        truncated: !page.complete,
    });
    Ok(())
}

pub(super) fn handle_poll_error(
    err: &anyhow::Error,
    shared: &Arc<SyncSharedState>,
    backoff: &mut ErrorBackoffState,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
) {
    let now = Instant::now();
    match classify_sync_error(err) {
        SyncErrorKind::Unauthorized401 => {
            shared.pause_auth(now, Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
            let _ = event_tx.send(CoreEvent::SyncError(format!("{err:#}")));
        }
        SyncErrorKind::Forbidden403 => {
            let _ = event_tx.send(CoreEvent::SyncError(format!("{err:#}")));
        }
        SyncErrorKind::Transient => {
            if backoff.record_transient_failure(now) {
                let _ = event_tx.send(CoreEvent::SyncStateChanged {
                    busy: false,
                    summary: POLL_RETRY_SUMMARY.to_string(),
                });
            }
        }
    }
}
