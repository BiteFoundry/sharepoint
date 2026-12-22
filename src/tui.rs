//! TUI entry shell: terminal raw mode, 150ms CSI/DA1/Kitty active graphics probing,
//! mouse capture, event loop, and shared IPC daemon attachment.

use std::collections::VecDeque;
use std::io::{self, BufWriter, Write};
use std::time::{Duration, Instant};

use anyhow::Result;
use bitefoundry_media::pixel_layer::flush_kitty_cleanup_if_used;
use bitefoundry_tui_chrome::{
    event_invalidates_hitmap, install_panic_hook, is_actionable_key, next_loop_deadline,
    open_resilient_terminal, refresh_cell_px_paused, register_panic_cleanup, EventReader,
    FramePacer, PasteBurstDetector, TermEventBacklog, TerminalGuard, TerminalOptions,
    BATCH_EVENT_CAP, BATCH_TIME_CAP, WHICH_KEY_TIMEOUT,
};
use ratatui::crossterm::event::{Event as CrosstermEvent, MouseEvent, MouseEventKind};
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::Terminal;
use tokio::sync::mpsc;

use crate::auth::AuthManager;
use crate::config::{AppConfig, ImageProtocolPreference, Persona};
use crate::graph::GraphClient;
use crate::img_preview::{self, TerminalGraphicsCaps};
use crate::models::CoreEvent;
use crate::storage::Storage;
use crate::sync::{self, SyncCommand};
use crate::ui::{
    self, action,
    action::Action,
    app::{AppState, UiMsg, UiState},
    event,
    overlays::Overlay,
    pixel_frame::{draw_frame, DrawState, TuiBackend, TERMINAL_WRITE_BUFFER},
};

const ACTIVITY_THROTTLE: Duration = Duration::from_secs(5);
const SPINNER_TICK_INTERVAL: Duration = Duration::from_millis(120);

fn kitty_cleanup_hook() {
    let _ = flush_kitty_cleanup_if_used(&mut io::stdout(), false);
}

fn enter_terminal(
    image_pref: ImageProtocolPreference,
) -> Result<(TerminalGuard, Terminal<TuiBackend>, TerminalGraphicsCaps)> {
    enable_raw_mode()?;
    let probed_caps = img_preview::probe_terminal_graphics_caps(image_pref);
    let _ = disable_raw_mode();

    register_panic_cleanup(kitty_cleanup_hook);
    install_panic_hook();

    let guard = TerminalGuard::enter_with_options(TerminalOptions {
        mouse: true,
        bracketed_paste: cfg!(not(windows)),
        focus_change: true,
        keyboard_enhancement: true,
    })?;
    let mut terminal = open_resilient_terminal(BufWriter::with_capacity(
        TERMINAL_WRITE_BUFFER,
        io::stdout(),
    ))?;
    terminal.hide_cursor()?;
    terminal.clear()?;
    Ok((guard, terminal, probed_caps))
}

fn has_active_spinner(app: &AppState, ui: &UiState) -> bool {
    app.sync_busy || ui.tasks.first_running().is_some()
}

fn next_ui_deadline(
    app: &AppState,
    ui: &UiState,
    render_deadline: Option<Instant>,
    next_spinner_at: Option<Instant>,
    now: Instant,
) -> Option<Instant> {
    let (spinner_active, extra) = match next_spinner_at {
        Some(at) => (false, Some(at)),
        None => (has_active_spinner(app, ui), None),
    };
    next_loop_deadline(
        spinner_active,
        SPINNER_TICK_INTERVAL,
        ui.toasts.next_expiry(),
        ui.leader.map(|l| l.expiry(WHICH_KEY_TIMEOUT)),
        render_deadline,
        extra,
        now,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutSnapshot {
    overlays: (usize, Option<ui::overlays::OverlayKind>),
    pane: (
        ui::app::Focus,
        Option<ui::app::Focus>,
        Option<char>,
        bool,
        ui::app::NarrowPane,
    ),
    chrome: (
        crate::config::DensityMode,
        Option<u16>,
        Option<u16>,
        usize,
        usize,
    ),
    data: (
        std::mem::Discriminant<ui::app::ActiveViewSource>,
        bool,
        usize,
        usize,
        Option<usize>,
    ),
    term_size: (u16, u16),
}

impl LayoutSnapshot {
    fn capture(app: &AppState, ui: &UiState) -> Self {
        Self {
            overlays: (ui.overlays.len(), ui.overlays.last().map(Overlay::kind)),
            pane: (
                ui.focus,
                ui.zoomed_pane,
                ui.leader.map(|l| l.leader),
                ui.show_nav_rail,
                ui.narrow_pane,
            ),
            chrome: (
                ui.density,
                ui.nav_width_override,
                ui.list_width_override,
                ui.collapsed_sections.len(),
                ui.collapsed_sites.len(),
            ),
            data: (
                std::mem::discriminant(&app.active_source),
                app.loading_folder,
                app.folder_stack.len(),
                app.current_items.len(),
                ui.list_selected,
            ),
            term_size: (ui.term_width, ui.term_height),
        }
    }
}

struct EventLoopState {
    dirty: bool,
    pending_resize: bool,
    last_activity_sent: Option<Instant>,
}

fn handle_terminal_event(
    ev: CrosstermEvent,
    app: &mut AppState,
    ui: &mut UiState,
    st: &mut EventLoopState,
) -> bool {
    if st
        .last_activity_sent
        .is_none_or(|t| t.elapsed() >= ACTIVITY_THROTTLE)
    {
        app.sync_ctrl.request(SyncCommand::NotifyUserActivity);
        st.last_activity_sent = Some(Instant::now());
    }
    let maybe_action = match ev {
        CrosstermEvent::Key(key) if is_actionable_key(key) => {
            event::resolve_key_with_leader(key, ui)
        }
        CrosstermEvent::Mouse(m) if matches!(m.kind, MouseEventKind::Moved) => {
            st.dirty |= action::handle_mouse_move(m.column, m.row, ui);
            None
        }
        CrosstermEvent::Mouse(m) => event::mouse_to_action(m, &ui.hitmap),
        CrosstermEvent::Paste(text) => Some(Action::Paste(text)),
        CrosstermEvent::Resize(w, h) => {
            ui.term_width = w;
            ui.term_height = h;
            st.pending_resize = true;
            st.dirty = true;
            None
        }
        CrosstermEvent::FocusGained => {
            app.sync_ctrl.request(SyncCommand::FocusGained);
            None
        }
        _ => None,
    };
    if let Some(act) = maybe_action {
        st.dirty = true;
        return action::dispatch(act, app, ui);
    }
    false
}

fn is_mouse_moved(ev: &CrosstermEvent) -> bool {
    matches!(
        ev,
        CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            ..
        })
    )
}

fn push_with_paste_burst(
    first: CrosstermEvent,
    rx: &mut mpsc::UnboundedReceiver<CrosstermEvent>,
    backlog: &mut TermEventBacklog,
    coalesce_paste: bool,
) -> bool {
    let mut disconnected = false;
    if coalesce_paste {
        if let CrosstermEvent::Key(k) = first {
            if PasteBurstDetector::is_candidate_key(&k) {
                let mut burst = PasteBurstDetector::new();
                burst.push(k);
                let mut trailing = None;
                while burst.len() < BATCH_EVENT_CAP {
                    match rx.try_recv() {
                        Ok(CrosstermEvent::Key(nk))
                            if PasteBurstDetector::is_candidate_key(&nk) =>
                        {
                            burst.push(nk);
                        }
                        Ok(other) => {
                            trailing = Some(other);
                            break;
                        }
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                        Err(mpsc::error::TryRecvError::Empty) => break,
                    }
                }
                match burst.into_paste_or_keys() {
                    Ok(text) => backlog.push(CrosstermEvent::Paste(text)),
                    Err(keys) => keys
                        .into_iter()
                        .for_each(|key| backlog.push(CrosstermEvent::Key(key))),
                }
                if let Some(ev) = trailing {
                    backlog.push(ev);
                }
                return disconnected;
            }
        }
    }
    backlog.push(first);
    while backlog.peek().is_some_and(is_mouse_moved) {
        match rx.try_recv() {
            Ok(ev) => {
                let moved = is_mouse_moved(&ev);
                backlog.push(ev);
                if !moved {
                    break;
                }
            }
            Err(mpsc::error::TryRecvError::Disconnected) => {
                disconnected = true;
                break;
            }
            Err(mpsc::error::TryRecvError::Empty) => break,
        }
    }
    disconnected
}

struct BatchBudget {
    start: Instant,
    drained: usize,
    progressed: bool,
}

impl BatchBudget {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            drained: 0,
            progressed: false,
        }
    }

    fn has_room(&self) -> bool {
        self.drained < BATCH_EVENT_CAP && self.start.elapsed() < BATCH_TIME_CAP
    }

    fn drain<T>(
        &mut self,
        rx: &mut mpsc::UnboundedReceiver<T>,
        app: &mut AppState,
        ui: &mut UiState,
        dirty: &mut bool,
        mut apply: impl FnMut(&mut AppState, T, &mut UiState),
    ) -> bool {
        while self.has_room() {
            let Ok(item) = rx.try_recv() else { break };
            let before = LayoutSnapshot::capture(app, ui);
            apply(app, item, ui);
            *dirty = true;
            self.drained += 1;
            self.progressed = true;
            if LayoutSnapshot::capture(app, ui) != before {
                return true;
            }
        }
        false
    }
}

pub async fn run_tui(
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    persona: Persona,
    theme_override: Option<String>,
    no_nerd_fonts: bool,
) -> Result<()> {
    let (guard, mut terminal, probed_caps) = enter_terminal(config.image_protocol)?;
    let mut draw_state = DrawState::default();
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiMsg>();
    let user_id = graph.my_user_id().map(str::to_string);

    let daemon_conn = if config.auto_daemon {
        crate::daemon::try_connect_tui(&config, user_id.as_deref()).await
    } else {
        None
    };
    let (sync_ctrl, mut core_rx) = if let Some(conn) = daemon_conn {
        (conn.sync_ctrl, conn.events_rx)
    } else {
        let (tx, rx) = mpsc::unbounded_channel::<CoreEvent>();
        let ctrl = sync::spawn_sync_engine(config.clone(), graph.clone(), storage.clone(), tx);
        (ctrl, rx)
    };

    let mut ui =
        UiState::from_config_with_options(&config, theme_override.as_deref(), no_nerd_fonts);
    if let Ok(sz) = terminal.size() {
        (ui.term_width, ui.term_height) = (sz.width, sz.height);
    }
    ui.graphics_caps = probed_caps;
    let mut app = AppState::new(
        config,
        persona,
        auth,
        graph,
        storage,
        sync_ctrl.clone(),
        ui_tx,
    );
    app.spawn_bootstrap_from_cache();
    sync_ctrl.request(SyncCommand::Bootstrap);
    draw_frame(&mut terminal, &mut app, &mut ui, &mut draw_state)?;

    let (term_ev_tx, mut term_ev_rx) = mpsc::unbounded_channel::<CrosstermEvent>();
    let event_reader = EventReader::spawn(move |ev| term_ev_tx.send(ev).is_ok())?;
    let coalesce_paste = !guard.bracketed_paste_enabled();
    let mut pacer = FramePacer::default();
    pacer.mark_rendered(Instant::now());
    let mut st = EventLoopState {
        dirty: false,
        pending_resize: false,
        last_activity_sent: None,
    };
    let mut force_immediate_draw = false;
    let mut next_spinner_at: Option<Instant> = None;
    let mut term_backlog = TermEventBacklog::new();
    let mut pending_batch: VecDeque<CrosstermEvent> = VecDeque::new();

    let mut wait_for_writes = false;
    loop {
        app.pending_writes();
        if st.pending_resize {
            st.pending_resize = false;
            refresh_cell_px_paused(Some(&event_reader), &guard, || {
                img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
            });

            app.rendered_images.retain(|k, _| !k.starts_with("inline:"));
            if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
                if action::dispatch(Action::LoadPreviewImage, &mut app, &mut ui) {
                    break;
                }
            } else {
                app.ensure_inspector_loaded(&ui);
            }
            st.dirty = true;
            force_immediate_draw = true;
        }
        if ui.mouse_capture_dirty {
            ui.mouse_capture_dirty = false;
            let _ = guard.set_mouse_capture(ui.hover.capture_enabled);
        }
        if let Some(seq) = ui.pending_osc52.take() {
            let out = terminal.backend_mut().inner_mut();
            let _ = out.write_all(seq.as_bytes());
            let _ = out.flush();
        }
        if st.dirty && (force_immediate_draw || pacer.next_render_delay(Instant::now()).is_none()) {
            draw_frame(&mut terminal, &mut app, &mut ui, &mut draw_state)?;
            pacer.mark_rendered(Instant::now());
            st.dirty = false;
            force_immediate_draw = false;
        }

        let mut should_quit = false;
        let mut need_redraw = false;
        if pending_batch.is_empty() && term_backlog.is_empty() {
            let now = Instant::now();
            next_spinner_at = has_active_spinner(&app, &ui)
                .then(|| next_spinner_at.unwrap_or(now + SPINNER_TICK_INTERVAL));
            let render_dl = st
                .dirty
                .then(|| pacer.next_render_deadline(now).unwrap_or(now));
            let wake_deadline = next_ui_deadline(&app, &ui, render_dl, next_spinner_at, now);

            tokio::select! {
                () = async {
                    match wake_deadline {
                        Some(dl) => tokio::time::sleep_until(tokio::time::Instant::from_std(dl)).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let tick_now = Instant::now();
                    let before = ui.toasts.len();
                    ui.toasts.tick(tick_now);
                    st.dirty |= ui.toasts.len() != before;
                    if ui.leader.is_some_and(|l| l.is_expired(tick_now, WHICH_KEY_TIMEOUT)) {
                        ui.leader = None;
                        st.dirty = true;
                    }
                    if has_active_spinner(&app, &ui) && next_spinner_at.is_none_or(|at| tick_now >= at) {
                        ui.spinner_tick = ui.spinner_tick.wrapping_add(1);
                        next_spinner_at = Some(tick_now + SPINNER_TICK_INTERVAL);
                        st.dirty = true;
                    }
                }
                Some(core_ev) = core_rx.recv() => {
                    let before = LayoutSnapshot::capture(&app, &ui);
                    app.apply_core_event(core_ev, &mut ui);
                    st.dirty = true;
                    need_redraw = LayoutSnapshot::capture(&app, &ui) != before;
                }
                Some(ui_msg) = ui_rx.recv() => {
                    let before = LayoutSnapshot::capture(&app, &ui);
                    app.apply_ui_msg(ui_msg, &mut ui);
                    st.dirty = true;
                    need_redraw = LayoutSnapshot::capture(&app, &ui) != before;
                }
                maybe_ev = term_ev_rx.recv() => match maybe_ev {
                    Some(ev) => should_quit = push_with_paste_burst(ev, &mut term_ev_rx, &mut term_backlog, coalesce_paste),
                    None => should_quit = true,
                }
            }
        }
        if should_quit {
            break;
        }

        let mut batch = BatchBudget::new();
        while batch.has_room() && !ui.mouse_capture_dirty && !need_redraw {
            batch.progressed = false;
            if batch.drain(
                &mut core_rx,
                &mut app,
                &mut ui,
                &mut st.dirty,
                AppState::apply_core_event,
            ) || batch.drain(
                &mut ui_rx,
                &mut app,
                &mut ui,
                &mut st.dirty,
                AppState::apply_ui_msg,
            ) {
                need_redraw = true;
                break;
            }
            if pending_batch.is_empty() && term_backlog.is_empty() {
                while batch.has_room() {
                    match term_ev_rx.try_recv() {
                        Ok(ev) => {
                            let stops = event_invalidates_hitmap(&ev);
                            should_quit |= push_with_paste_burst(
                                ev,
                                &mut term_ev_rx,
                                &mut term_backlog,
                                coalesce_paste,
                            );
                            batch.drained += 1;
                            batch.progressed = true;
                            if stops || should_quit {
                                break;
                            }
                        }
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            should_quit = true;
                            break;
                        }
                        Err(mpsc::error::TryRecvError::Empty) => break,
                    }
                }
            }
            if pending_batch.is_empty() && !term_backlog.is_empty() {
                let rem = BATCH_TIME_CAP.saturating_sub(batch.start.elapsed());
                pending_batch
                    .extend(term_backlog.drain_batch(BATCH_EVENT_CAP - batch.drained, rem));
            }
            while let Some(ev) = pending_batch.pop_front() {
                if ui.mouse_capture_dirty {
                    pending_batch.push_front(ev);
                    break;
                }
                let invalidates = event_invalidates_hitmap(&ev);
                let before = LayoutSnapshot::capture(&app, &ui);
                batch.progressed = true;
                if handle_terminal_event(ev, &mut app, &mut ui, &mut st) {
                    wait_for_writes = !ui.force_quit;
                    should_quit = true;
                    break;
                }
                if invalidates || LayoutSnapshot::capture(&app, &ui) != before {
                    need_redraw = true;
                    break;
                }
                if batch.start.elapsed() >= BATCH_TIME_CAP {
                    break;
                }
            }
            if should_quit || need_redraw || !batch.progressed {
                break;
            }
        }
        force_immediate_draw |= need_redraw;
        if should_quit {
            break;
        }
    }

    if wait_for_writes {
        for write in app.in_flight_writes.drain(..) {
            let _ = write.await;
        }
        while let Ok(msg) = ui_rx.try_recv() {
            app.apply_ui_msg(msg, &mut ui);
        }
    }
    event_reader.pause();
    drop(event_reader);
    app.html_server.shutdown();
    app.sync_ctrl.request(SyncCommand::Shutdown);
    let _ =
        flush_kitty_cleanup_if_used(&mut io::stdout(), draw_state.pixel_tracker.was_kitty_used());
    drop(guard);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn next_ui_deadline_returns_none_when_idle_and_earliest_when_active() {
        let (mut app, mut ui) = crate::ui::app::tests::make_test_app();
        let now = Instant::now();
        assert_eq!(next_ui_deadline(&app, &ui, None, None, now), None);
        app.sync_busy = true;
        assert_eq!(
            next_ui_deadline(&app, &ui, None, None, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );
        app.sync_busy = false;
        ui.tasks.begin("Downloading");
        assert_eq!(
            next_ui_deadline(&app, &ui, None, None, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );
        ui.tasks.finish("Downloading", None);
        assert_eq!(next_ui_deadline(&app, &ui, None, None, now), None);
        ui.toasts.push(crate::ui::toast::Toast {
            message: "Uploaded".into(),
            level: crate::ui::toast::ToastKind::Success,
            created_at: now,
            ttl: Duration::from_secs(4),
        });
        assert_eq!(
            next_ui_deadline(&app, &ui, None, None, now),
            Some(now + Duration::from_secs(4))
        );
        app.sync_busy = true;
        assert_eq!(
            next_ui_deadline(&app, &ui, None, None, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );
        ui.toasts.push(crate::ui::toast::Toast {
            message: "Quick".into(),
            level: crate::ui::toast::ToastKind::Info,
            created_at: now,
            ttl: Duration::from_millis(40),
        });
        assert_eq!(
            next_ui_deadline(&app, &ui, None, None, now),
            Some(now + Duration::from_millis(40))
        );
        app.sync_busy = false;
        ui.toasts.clear();
        let leader = bitefoundry_tui_chrome::LeaderState::new('g', now);
        ui.leader = Some(leader);
        assert_eq!(
            next_ui_deadline(&app, &ui, None, None, now),
            Some(leader.expiry(WHICH_KEY_TIMEOUT))
        );
        app.sync_ctrl.request(SyncCommand::Shutdown);
    }

    #[tokio::test]
    async fn layout_snapshot_is_copy_and_detects_layout_changes() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<LayoutSnapshot>();
        let (app, mut ui) = crate::ui::app::tests::make_test_app();
        let snap1 = LayoutSnapshot::capture(&app, &ui);
        ui.push_overlay(Overlay::command_palette());
        assert_ne!(snap1, LayoutSnapshot::capture(&app, &ui));
        ui.pop_overlay();
        assert_eq!(LayoutSnapshot::capture(&app, &ui), snap1);
        ui.zoomed_pane = Some(crate::ui::app::Focus::Inspector);
        assert_ne!(snap1, LayoutSnapshot::capture(&app, &ui));
        ui.zoomed_pane = None;
        ui.leader = Some(bitefoundry_tui_chrome::LeaderState::new(
            'g',
            Instant::now(),
        ));
        assert_ne!(snap1, LayoutSnapshot::capture(&app, &ui));
        app.sync_ctrl.request(SyncCommand::Shutdown);
    }
}
