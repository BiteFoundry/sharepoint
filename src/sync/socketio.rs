use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::{
    sync::{mpsc, oneshot, watch, Notify},
    time,
};

use super::{
    FocusTarget, FocusViewKind, InternalTrigger, SyncSharedState, SOCKET_RECONNECT_BASE_SECS,
    SOCKET_RECONNECT_MAX_SECS, SOCKET_UNSUPPORTED_RETRY_SECS,
};
use crate::{
    graph::{
        drives::is_socketio_unsupported_error,
        socketio::{self, SocketIoSignal},
        GraphClient,
    },
    models::CoreEvent,
};

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_socketio_manager(
    graph: GraphClient,
    event_tx: mpsc::UnboundedSender<CoreEvent>,
    shared: Arc<SyncSharedState>,
    mut focus_rx: watch::Receiver<FocusTarget>,
    mut shutdown_rx: watch::Receiver<bool>,
    connected_socket_drive: Arc<Mutex<Option<String>>>,
    socket_wakeup: Arc<Notify>,
    internal_tx: mpsc::UnboundedSender<InternalTrigger>,
) {
    let mut consecutive_failures: u32 = 0;
    let mut last_drive: Option<String> = None;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let target_drive = {
            let f = focus_rx.borrow();
            if f.view_kind == FocusViewKind::Folder {
                f.active_drive_id.clone()
            } else {
                None
            }
        };

        if target_drive != last_drive {
            consecutive_failures = 0;
            last_drive = target_drive.clone();
        }

        let Some(drive_id) = target_drive else {
            if let Ok(mut g) = connected_socket_drive.lock() {
                *g = None;
            }
            tokio::select! {
                _ = shutdown_rx.changed() => if *shutdown_rx.borrow() { break; },
                res = focus_rx.changed() => if res.is_err() { break; },
            }
            continue;
        };

        if shared.is_auth_paused(Instant::now()) {
            tokio::select! {
                _ = shutdown_rx.changed() => if *shutdown_rx.borrow() { break; },
                res = focus_rx.changed() => if res.is_err() { break; },
                _ = socket_wakeup.notified() => {}
                _ = time::sleep(Duration::from_secs(5)) => {}
            }
            continue;
        }

        let sub_res = tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() { break; }
                continue;
            }
            res = focus_rx.changed() => {
                if res.is_err() { break; }
                continue;
            }
            _ = socket_wakeup.notified() => {
                consecutive_failures = 0;
                continue;
            }
            res = graph.get_drive_socketio_subscription(&drive_id) => res,
        };

        let sub = match sub_res {
            Ok(s) => s,
            Err(err) => {
                let delay = if is_socketio_unsupported_error(&err) {
                    Duration::from_secs(SOCKET_UNSUPPORTED_RETRY_SECS)
                } else {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    let secs = SOCKET_RECONNECT_BASE_SECS
                        .saturating_mul(1u64 << consecutive_failures.min(5))
                        .min(SOCKET_RECONNECT_MAX_SECS);
                    Duration::from_secs(secs)
                };
                tokio::select! {
                    _ = shutdown_rx.changed() => if *shutdown_rx.borrow() { break; },
                    res = focus_rx.changed() => if res.is_err() { break; },
                    _ = socket_wakeup.notified() => { consecutive_failures = 0; }
                    _ = time::sleep(delay) => {}
                }
                continue;
            }
        };

        let (sess_stop_tx, mut sess_stop_rx) = watch::channel(false);
        let (conn_tx, conn_rx) = oneshot::channel();
        let (sig_tx, mut sig_rx) = mpsc::unbounded_channel::<SocketIoSignal>();
        let did_for_session = drive_id.clone();
        let url_for_session = sub.notification_url.clone();

        let mut session_handle = tokio::spawn(async move {
            socketio::run_socketio_session(
                did_for_session,
                &url_for_session,
                Some(conn_tx),
                sig_tx,
                &mut sess_stop_rx,
            )
            .await
        });

        let mut was_connected = false;
        let mut conn_rx = Some(conn_rx);
        let mut focus_changed = false;
        let mut shutting_down = false;
        let mut session_joined = false;

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        shutting_down = true;
                        let _ = sess_stop_tx.send(true);
                        break;
                    }
                }
                res = focus_rx.changed() => {
                    if res.is_err() {
                        shutting_down = true;
                        let _ = sess_stop_tx.send(true);
                        break;
                    }
                    let still_same_drive = {
                        let f = focus_rx.borrow();
                        f.view_kind == FocusViewKind::Folder
                            && f.active_drive_id.as_deref() == Some(drive_id.as_str())
                    };
                    if !still_same_drive {
                        focus_changed = true;
                        let _ = sess_stop_tx.send(true);
                        break;
                    }
                }
                Ok(()) = async {
                    match conn_rx.as_mut() {
                        Some(rx) => rx.await,
                        None => std::future::pending().await,
                    }
                }, if conn_rx.is_some() => {
                    conn_rx = None;
                    was_connected = true;
                    consecutive_failures = 0;
                    if let Ok(mut g) = connected_socket_drive.lock() {
                        *g = Some(drive_id.clone());
                    }
                    let _ = event_tx.send(CoreEvent::SyncStateChanged {
                        busy: false,
                        summary: "Live (Socket.IO)".to_string(),
                    });
                    let _ = internal_tx.send(InternalTrigger::SocketConnected {
                        drive_id: drive_id.clone(),
                    });
                }
                maybe_sig = sig_rx.recv() => {
                    match maybe_sig {
                        Some(SocketIoSignal::Notification { drive_id: notif_did }) => {
                            let _ = internal_tx.send(InternalTrigger::SocketNotification {
                                drive_id: notif_did,
                            });
                        }
                        None => break,
                    }
                }
                _ = &mut session_handle => {
                    session_joined = true;
                    break;
                }
            }
        }

        if !session_joined
            && tokio::time::timeout(Duration::from_millis(500), &mut session_handle)
                .await
                .is_err()
        {
            session_handle.abort();
            let _ = session_handle.await;
        }
        if let Ok(mut g) = connected_socket_drive.lock() {
            if g.as_deref() == Some(drive_id.as_str()) {
                *g = None;
            }
        }
        if shutting_down {
            break;
        }
        if was_connected && !focus_changed {
            let _ = event_tx.send(CoreEvent::SyncStateChanged {
                busy: false,
                summary: "Synced (Poll fallback)".to_string(),
            });
        }
        if focus_changed {
            continue;
        }

        consecutive_failures = consecutive_failures.saturating_add(1);
        let delay_secs = SOCKET_RECONNECT_BASE_SECS
            .saturating_mul(1u64 << consecutive_failures.min(5))
            .min(SOCKET_RECONNECT_MAX_SECS);
        tokio::select! {
            _ = shutdown_rx.changed() => if *shutdown_rx.borrow() { break; },
            res = focus_rx.changed() => if res.is_err() { break; },
            _ = socket_wakeup.notified() => { consecutive_failures = 0; }
            _ = time::sleep(Duration::from_secs(delay_secs)) => {}
        }
    }
}
