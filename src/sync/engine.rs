use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::{
    sync::{mpsc, watch, Notify},
    time::{self, MissedTickBehavior},
};

use super::{
    delta::{bootstrap_drive_with_delta, sync_drive_delta_once},
    discovery::{
        handle_poll_error, sync_core_discovery, sync_folder_once, sync_sites_once,
        sync_virtual_list_once,
    },
    drive_cursor_scope_key, effective_folder_limit, fallback_idle_multiplier, run_blocking,
    socketio::run_socketio_manager,
    DriveSyncRuntime, ErrorBackoffState, FocusTarget, FocusViewKind, InternalTrigger,
    PeriodicBackoffTracker, SyncCommand, SyncController, SyncSharedState, NOTIFICATION_COALESCE_MS,
    SOCKET_SAFETY_DELTA_SECS,
};
use crate::{
    config::AppConfig,
    graph::GraphClient,
    models::{CoreEvent, VirtualListKind},
    storage::Storage,
};

struct FastLaneCtx {
    graph: GraphClient,
    storage: Storage,
    event_tx: mpsc::UnboundedSender<CoreEvent>,
    shared: Arc<SyncSharedState>,
    focus_rx: watch::Receiver<FocusTarget>,
    connected_socket_drive: Arc<Mutex<Option<String>>>,
    socket_wakeup: Arc<Notify>,
    backoff: ErrorBackoffState,
    tracker: PeriodicBackoffTracker,
    rt: DriveSyncRuntime,
    startup_root: Option<(String, bool)>,
}

pub fn spawn_sync_engine(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    event_tx: mpsc::UnboundedSender<CoreEvent>,
) -> SyncController {
    let (focus_tx, focus_rx) = watch::channel(FocusTarget::default());
    let (nudge_tx, nudge_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let shared = Arc::new(SyncSharedState::new());
    let connected_socket_drive: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let socket_wakeup = Arc::new(Notify::new());
    let (internal_tx, internal_rx) = mpsc::unbounded_channel::<InternalTrigger>();

    let ctrl = SyncController {
        focus_tx,
        nudge_tx,
        shared: Arc::clone(&shared),
        shutdown_tx: Some(shutdown_tx),
    };

    // Socket.IO Direct Notification Manager (1 outbound WebSocket for active drive only)
    tokio::spawn(run_socketio_manager(
        graph.clone(),
        event_tx.clone(),
        Arc::clone(&shared),
        focus_rx.clone(),
        shutdown_rx.clone(),
        Arc::clone(&connected_socket_drive),
        Arc::clone(&socket_wakeup),
        internal_tx,
    ));

    // Lane 1: Fast Interactive / Delta / Notification Lane
    let active_poll_ms = config.active_poll_ms.clamp(1_000, 120_000);
    let fast_ctx = FastLaneCtx {
        graph: graph.clone(),
        storage: storage.clone(),
        event_tx: event_tx.clone(),
        shared: Arc::clone(&shared),
        focus_rx: focus_rx.clone(),
        connected_socket_drive,
        socket_wakeup,
        backoff: ErrorBackoffState::new(active_poll_ms),
        tracker: PeriodicBackoffTracker::default(),
        rt: DriveSyncRuntime::default(),
        startup_root: None,
    };
    tokio::spawn(run_fast_lane(
        fast_ctx,
        active_poll_ms,
        nudge_rx,
        internal_rx,
        shutdown_rx.clone(),
    ));

    // Lane 2: Quiet Background Site/Library Discovery Lane
    let bg_ms = config.background_poll_ms.clamp(15_000, 600_000);
    tokio::spawn(run_background_discovery_lane(
        graph,
        storage,
        event_tx,
        shared,
        focus_rx,
        shutdown_rx,
        bg_ms,
    ));

    ctrl
}

async fn run_fast_lane(
    mut ctx: FastLaneCtx,
    active_poll_ms: u64,
    mut nudge_rx: mpsc::UnboundedReceiver<SyncCommand>,
    mut internal_rx: mpsc::UnboundedReceiver<InternalTrigger>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut ticker = time::interval(Duration::from_millis(active_poll_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // Skip immediate t=0 tick so startup relies on explicit Bootstrap/Socket connect.
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            maybe_internal = internal_rx.recv() => {
                let Some(trigger) = maybe_internal else { break; };
                handle_internal_trigger(&mut ctx, trigger, &mut internal_rx).await;
            }
            maybe_cmd = nudge_rx.recv() => {
                let Some(cmd) = maybe_cmd else { break; };
                if handle_sync_command(&mut ctx, cmd).await {
                    break;
                }
            }
            _ = ticker.tick() => {
                handle_fast_tick(&mut ctx).await;
            }
        }
    }
}

async fn sync_active_drive_on_trigger(ctx: &mut FastLaneCtx, drive_id: &str) {
    let focus = ctx.focus_rx.borrow().clone();
    if focus.view_kind == FocusViewKind::Folder
        && focus.active_drive_id.as_deref() == Some(drive_id)
    {
        if let Err(err) = sync_drive_delta_once(
            &ctx.graph,
            &ctx.storage,
            &ctx.event_tx,
            &mut ctx.rt,
            drive_id,
            focus.active_parent_id.as_deref(),
            effective_folder_limit(focus.active_limit),
        )
        .await
        {
            handle_poll_error(&err, &ctx.shared, &mut ctx.backoff, &ctx.event_tx);
        } else {
            ctx.shared.clear_auth_pause();
            ctx.backoff.record_success();
        }
    }
}

async fn handle_internal_trigger(
    ctx: &mut FastLaneCtx,
    trigger: InternalTrigger,
    internal_rx: &mut mpsc::UnboundedReceiver<InternalTrigger>,
) {
    match trigger {
        InternalTrigger::SocketNotification { drive_id } => {
            // Coalesce rapid notification bursts into a single delta pull.
            let coalesce_until =
                time::Instant::now() + Duration::from_millis(NOTIFICATION_COALESCE_MS);
            loop {
                let rem = coalesce_until.saturating_duration_since(time::Instant::now());
                if rem.is_zero() {
                    break;
                }
                match time::timeout(rem, internal_rx.recv()).await {
                    Ok(Some(InternalTrigger::SocketNotification { .. }))
                    | Ok(Some(InternalTrigger::SocketConnected { .. })) => continue,
                    Ok(None) | Err(_) => break,
                }
            }
            sync_active_drive_on_trigger(ctx, &drive_id).await;
        }
        InternalTrigger::SocketConnected { drive_id } => {
            sync_active_drive_on_trigger(ctx, &drive_id).await;
        }
    }
}

/// Handles one `SyncCommand`. Returns `true` when the fast lane should shut down.
async fn handle_sync_command(ctx: &mut FastLaneCtx, cmd: SyncCommand) -> bool {
    match cmd {
        SyncCommand::Shutdown => return true,
        SyncCommand::NotifyUserActivity => {
            ctx.shared.record_activity(Instant::now());
        }
        SyncCommand::Bootstrap | SyncCommand::RefreshAll => {
            handle_bootstrap_or_refresh(ctx, matches!(cmd, SyncCommand::Bootstrap)).await;
        }
        SyncCommand::FocusGained => {
            handle_focus_gained(ctx).await;
        }
        SyncCommand::SyncSites => {
            let active_site_id = ctx.focus_rx.borrow().active_site_id.clone();
            sync_sites_once(
                &ctx.graph,
                &ctx.storage,
                &ctx.event_tx,
                active_site_id.as_deref(),
            )
            .await;
        }
        SyncCommand::SyncSiteDrives { site_id, site_name } => {
            match ctx
                .graph
                .list_site_drives(&site_id, site_name.as_deref())
                .await
            {
                Ok(drives) => {
                    let st = ctx.storage.clone();
                    let drives_for_db = drives.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = st.upsert_drives(&drives_for_db);
                    })
                    .await;
                    let _ = ctx
                        .event_tx
                        .send(CoreEvent::DrivesUpdated { site_id, drives });
                }
                Err(err) => {
                    let site = site_name.as_deref().unwrap_or(site_id.as_str());
                    let _ = ctx.event_tx.send(CoreEvent::SyncError(format!(
                        "Libraries for {site}: {err:#}"
                    )));
                }
            }
        }
        SyncCommand::SyncFolder {
            drive_id,
            parent_id,
            reuse_startup_root,
            limit,
        } => {
            handle_sync_folder(
                ctx,
                &drive_id,
                parent_id.as_deref(),
                reuse_startup_root,
                limit,
            )
            .await;
        }
        SyncCommand::SyncRecent => {
            sync_virtual_list_once(
                &ctx.graph,
                &ctx.storage,
                &ctx.event_tx,
                &mut ctx.rt,
                VirtualListKind::Recent,
            )
            .await;
        }
        SyncCommand::SyncShared => {
            sync_virtual_list_once(
                &ctx.graph,
                &ctx.storage,
                &ctx.event_tx,
                &mut ctx.rt,
                VirtualListKind::SharedWithMe,
            )
            .await;
        }
    }
    false
}

async fn handle_bootstrap_or_refresh(ctx: &mut FastLaneCtx, is_startup: bool) {
    let _ = ctx.event_tx.send(CoreEvent::SyncStateChanged {
        busy: true,
        summary: "Syncing OneDrive & SharePoint...".to_string(),
    });
    let pre_focus = ctx.focus_rx.borrow().clone();
    let discovery = sync_core_discovery(
        &ctx.graph,
        &ctx.storage,
        &ctx.event_tx,
        &ctx.shared,
        &mut ctx.backoff,
        &mut ctx.rt,
        &pre_focus,
    )
    .await;
    if is_startup {
        ctx.startup_root = discovery.startup_root;
    }
    let focus = ctx.focus_rx.borrow().clone();
    match focus.view_kind {
        FocusViewKind::Folder => {
            if let Some(did) = focus.active_drive_id {
                let discovery_handled_root = is_startup
                    && focus.active_parent_id.is_none()
                    && ctx.startup_root.as_ref().is_some_and(|(id, _)| *id == did);
                let already_synced_focus = discovery
                    .handled_focus
                    .as_ref()
                    .is_some_and(|(hd, hp)| *hd == did && *hp == focus.active_parent_id);
                if !discovery_handled_root && !already_synced_focus {
                    if let Err(err) = sync_drive_delta_once(
                        &ctx.graph,
                        &ctx.storage,
                        &ctx.event_tx,
                        &mut ctx.rt,
                        &did,
                        focus.active_parent_id.as_deref(),
                        effective_folder_limit(focus.active_limit),
                    )
                    .await
                    {
                        handle_poll_error(&err, &ctx.shared, &mut ctx.backoff, &ctx.event_tx);
                    }
                }
            }
        }
        // Recent and SharedWithMe were already refreshed once by `sync_core_discovery`.
        FocusViewKind::Recent | FocusViewKind::SharedWithMe => {}
    }
    let summary = current_idle_summary(
        &ctx.connected_socket_drive,
        ctx.focus_rx.borrow().active_drive_id.as_deref(),
    );
    let _ = ctx.event_tx.send(CoreEvent::SyncStateChanged {
        busy: false,
        summary,
    });
    // Hand back the SQLite page cache the full pass grew.
    let st = ctx.storage.clone();
    let _ = run_blocking(move || {
        st.shrink_memory();
        Ok(())
    })
    .await;
}

async fn handle_focus_gained(ctx: &mut FastLaneCtx) {
    ctx.shared.record_activity(Instant::now());
    ctx.socket_wakeup.notify_one();
    let focus = ctx.focus_rx.borrow().clone();
    match focus.view_kind {
        FocusViewKind::Folder => {
            if let Some(did) = focus.active_drive_id {
                if let Err(err) = sync_drive_delta_once(
                    &ctx.graph,
                    &ctx.storage,
                    &ctx.event_tx,
                    &mut ctx.rt,
                    &did,
                    focus.active_parent_id.as_deref(),
                    effective_folder_limit(focus.active_limit),
                )
                .await
                {
                    handle_poll_error(&err, &ctx.shared, &mut ctx.backoff, &ctx.event_tx);
                } else {
                    ctx.shared.clear_auth_pause();
                    ctx.backoff.record_success();
                }
            }
        }
        FocusViewKind::Recent => {
            if !ctx
                .rt
                .virtual_unavailable
                .contains(&VirtualListKind::Recent)
            {
                sync_virtual_list_once(
                    &ctx.graph,
                    &ctx.storage,
                    &ctx.event_tx,
                    &mut ctx.rt,
                    VirtualListKind::Recent,
                )
                .await;
            }
        }
        FocusViewKind::SharedWithMe => {
            if !ctx
                .rt
                .virtual_unavailable
                .contains(&VirtualListKind::SharedWithMe)
            {
                sync_virtual_list_once(
                    &ctx.graph,
                    &ctx.storage,
                    &ctx.event_tx,
                    &mut ctx.rt,
                    VirtualListKind::SharedWithMe,
                )
                .await;
            }
        }
    }
}

async fn handle_sync_folder(
    ctx: &mut FastLaneCtx,
    drive_id: &str,
    parent_id: Option<&str>,
    reuse_startup_root: bool,
    limit: Option<usize>,
) {
    let limit = effective_folder_limit(limit);
    let initial_result = ctx
        .startup_root
        .as_ref()
        .filter(|(id, _)| reuse_startup_root && parent_id.is_none() && id == drive_id)
        .map(|(_, loaded)| *loaded);
    let result = match initial_result {
        Some(true) => Ok(()),
        Some(false) => {
            sync_folder_once(
                &ctx.graph,
                &ctx.storage,
                &ctx.event_tx,
                &mut ctx.rt,
                drive_id,
                None,
                limit,
            )
            .await
        }
        None => {
            let st = ctx.storage.clone();
            let scope = drive_cursor_scope_key(drive_id);
            match run_blocking(move || st.get_sync_cursor(&scope)).await {
                Ok(None) if !ctx.rt.delta_unsupported_drives.contains(drive_id) => {
                    bootstrap_drive_with_delta(
                        &ctx.graph,
                        &ctx.storage,
                        &ctx.event_tx,
                        &mut ctx.rt,
                        drive_id,
                        parent_id,
                        limit,
                    )
                    .await
                }
                Ok(_) => {
                    sync_folder_once(
                        &ctx.graph,
                        &ctx.storage,
                        &ctx.event_tx,
                        &mut ctx.rt,
                        drive_id,
                        parent_id,
                        limit,
                    )
                    .await
                }
                Err(err) => Err(err),
            }
        }
    };
    if let Err(err) = result {
        let _ = ctx
            .event_tx
            .send(CoreEvent::SyncError(format!("List folder: {err:#}")));
    }
}

async fn handle_fast_tick(ctx: &mut FastLaneCtx) {
    let now = Instant::now();
    if ctx.shared.is_auth_paused(now) || ctx.backoff.is_backed_off(now) {
        return;
    }
    let (idle, seq) = ctx.shared.idle_snapshot(now);
    if !ctx
        .tracker
        .on_tick_with_multiplier(fallback_idle_multiplier(idle), seq)
    {
        return;
    }
    let focus = ctx.focus_rx.borrow().clone();
    match focus.view_kind {
        FocusViewKind::Folder => {
            if let Some(did) = focus.active_drive_id {
                let socket_live = ctx
                    .connected_socket_drive
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .as_deref()
                    == Some(did.as_str());
                if socket_live {
                    let due_safety = ctx.rt.last_delta_at.get(&did).is_none_or(|t| {
                        t.elapsed() >= Duration::from_secs(SOCKET_SAFETY_DELTA_SECS)
                    });
                    if !due_safety {
                        return;
                    }
                }
                match sync_drive_delta_once(
                    &ctx.graph,
                    &ctx.storage,
                    &ctx.event_tx,
                    &mut ctx.rt,
                    &did,
                    focus.active_parent_id.as_deref(),
                    effective_folder_limit(focus.active_limit),
                )
                .await
                {
                    Ok(()) => {
                        ctx.shared.clear_auth_pause();
                        if ctx.backoff.record_success() {
                            let summary = current_idle_summary(
                                &ctx.connected_socket_drive,
                                Some(did.as_str()),
                            );
                            let _ = ctx.event_tx.send(CoreEvent::SyncStateChanged {
                                busy: false,
                                summary,
                            });
                        }
                    }
                    Err(err) => {
                        handle_poll_error(&err, &ctx.shared, &mut ctx.backoff, &ctx.event_tx);
                    }
                }
            }
        }
        FocusViewKind::Recent => {
            if !ctx
                .rt
                .virtual_unavailable
                .contains(&VirtualListKind::Recent)
            {
                sync_virtual_list_once(
                    &ctx.graph,
                    &ctx.storage,
                    &ctx.event_tx,
                    &mut ctx.rt,
                    VirtualListKind::Recent,
                )
                .await;
            }
        }
        FocusViewKind::SharedWithMe => {
            if !ctx
                .rt
                .virtual_unavailable
                .contains(&VirtualListKind::SharedWithMe)
            {
                sync_virtual_list_once(
                    &ctx.graph,
                    &ctx.storage,
                    &ctx.event_tx,
                    &mut ctx.rt,
                    VirtualListKind::SharedWithMe,
                )
                .await;
            }
        }
    }
}

async fn run_background_discovery_lane(
    graph: GraphClient,
    storage: Storage,
    event_tx: mpsc::UnboundedSender<CoreEvent>,
    shared: Arc<SyncSharedState>,
    focus_rx: watch::Receiver<FocusTarget>,
    mut shutdown_rx: watch::Receiver<bool>,
    bg_ms: u64,
) {
    let mut ticker = time::interval(Duration::from_millis(bg_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // Skip immediate t=0 tick (Bootstrap handles initial discovery).
    ticker.tick().await;
    let mut tracker = PeriodicBackoffTracker::default();
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = ticker.tick() => {
                let now = Instant::now();
                if shared.is_auth_paused(now) {
                    continue;
                }
                let (idle, seq) = shared.idle_snapshot(now);
                if !tracker.on_tick(idle, seq) {
                    continue;
                }
                let active_site_id = focus_rx.borrow().active_site_id.clone();
                sync_sites_once(&graph, &storage, &event_tx, active_site_id.as_deref()).await;
            }
        }
    }
}

pub(super) fn current_idle_summary(
    connected_socket_drive: &Arc<Mutex<Option<String>>>,
    active_drive_id: Option<&str>,
) -> String {
    let live = active_drive_id.is_some()
        && connected_socket_drive
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .as_deref()
            == active_drive_id;
    if live {
        "Live (Socket.IO)".to_string()
    } else {
        "Synced".to_string()
    }
}
