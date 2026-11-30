//! TUI entry shell: terminal raw mode, 150ms CSI/DA1/Kitty active graphics probing,
//! pixel graphics overlay flush, mouse capture, event loop, and shared IPC daemon attachment.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, BufWriter, Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use bitefoundry_tui_chrome::{
    coalesce_pushed_event, earliest_deadline, is_actionable_key, is_safe_terminal_area,
    restore_terminal_best_effort, EventReader, FramePacer, SyncGuard, BATCH_EVENT_CAP,
    BATCH_TIME_CAP, WHICH_KEY_TIMEOUT,
};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::{Buffer, CellDiffOption, CellWidth};
use ratatui::crossterm::event::{
    DisableFocusChange, EnableFocusChange, Event as CrosstermEvent, KeyboardEnhancementFlags,
    MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement,
};
use ratatui::layout::{Position, Rect};
use ratatui::Terminal;
use tokio::sync::mpsc;

use crate::auth::AuthManager;
use crate::config::{AppConfig, ImageProtocolPreference, Persona};
use crate::graph::GraphClient;
use crate::img_preview::{self, ActivePixelGraphic, TerminalGraphicsCaps, TerminalImageProtocol};
use crate::models::CoreEvent;
use crate::storage::Storage;
use crate::sync::{self, SyncCommand};
use crate::ui::{
    self, action,
    action::Action,
    app::{AppState, UiMsg, UiState},
    event,
    overlays::Overlay,
};

static KITTY_USED_GLOBAL: AtomicBool = AtomicBool::new(false);

/// Marks cells covered by erased pixel graphics rects with [`CellDiffOption::AlwaysUpdate`]
/// so Ratatui 0.30 repaints only the invalidated regions without a full `terminal.clear()`.
fn mark_rects_always_update(buf: &mut Buffer, rects: &[Rect]) {
    let bounds = buf.area;
    for &rect in rects {
        let clipped = rect.intersection(bounds);
        if clipped.width == 0 || clipped.height == 0 {
            continue;
        }
        for y in clipped.top()..clipped.bottom() {
            if clipped.left() > bounds.left() {
                if let Some(left_cell) = buf.cell_mut((clipped.left() - 1, y)) {
                    if matches!(left_cell.diff_option, CellDiffOption::None)
                        && left_cell.cell_width() > 1
                    {
                        left_cell.set_diff_option(CellDiffOption::AlwaysUpdate);
                    }
                }
            }
            for x in clipped.left()..clipped.right() {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    if matches!(cell.diff_option, CellDiffOption::None) {
                        cell.set_diff_option(CellDiffOption::AlwaysUpdate);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PixelReconcilePlan {
    erase_and_redraw: bool,
    delete_kitty: bool,
    erase_rects: Vec<Rect>,
    emit_desired: bool,
}

#[derive(Debug, Default)]
struct PixelLayerTracker {
    active: Vec<ActivePixelGraphic>,
    last_term_size: (u16, u16),
}

impl PixelLayerTracker {
    fn plan_transition(
        &self,
        desired: &[ActivePixelGraphic],
        term_size: (u16, u16),
        kitty_used: bool,
    ) -> PixelReconcilePlan {
        let term_resized = self.last_term_size != term_size;
        if self.active == desired && !term_resized {
            return PixelReconcilePlan {
                erase_and_redraw: false,
                delete_kitty: false,
                erase_rects: Vec::new(),
                emit_desired: false,
            };
        }

        // Avoid full `terminal.clear()` flicker when only the `#crop:...` viewport changed
        // on the exact same rect and base image for Sixel without a terminal resize.
        let sixel_crop_only = !term_resized
            && self.active.len() == 1
            && desired.len() == 1
            && self.active[0].protocol == TerminalImageProtocol::Sixel
            && desired[0].protocol == TerminalImageProtocol::Sixel
            && self.active[0].rect == desired[0].rect
            && parse_pixel_key(&self.active[0].cache_key).0
                == parse_pixel_key(&desired[0].cache_key).0;

        if sixel_crop_only {
            return PixelReconcilePlan {
                erase_and_redraw: false,
                delete_kitty: false,
                erase_rects: Vec::new(),
                emit_desired: true,
            };
        }

        let had_active = !self.active.is_empty();
        let delete_kitty = had_active
            && (kitty_used
                || self
                    .active
                    .iter()
                    .any(|g| g.protocol == TerminalImageProtocol::Kitty));
        let erase_rects = self
            .active
            .iter()
            .map(|prev| {
                Rect::new(
                    prev.rect.x,
                    prev.rect.y,
                    prev.rect.width.max(prev.cols),
                    prev.rect.height.max(prev.rows),
                )
            })
            .collect();

        PixelReconcilePlan {
            erase_and_redraw: had_active,
            delete_kitty,
            erase_rects,
            emit_desired: !desired.is_empty(),
        }
    }

    fn commit(&mut self, desired: Vec<ActivePixelGraphic>, term_size: (u16, u16)) {
        self.active = desired;
        self.last_term_size = term_size;
    }
}

fn parse_pixel_key(key: &str) -> (&str, Option<(u16, u16, u16, u16)>) {
    if let Some((base, crop_str)) = key.rsplit_once("#crop:") {
        let mut parts = crop_str.split(',');
        if let (Some(sx), Some(sy), Some(vw), Some(vh), None) = (
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next(),
        ) {
            return (base, Some((sx, sy, vw, vh)));
        }
    }
    (key, None)
}

/// Overlay Z-order guard: blocks inline pixel graphics whenever any modal overlay is active,
/// allows modal image pixels only when `ImagePreview` is top-most, and allows inline HTML
/// pixels (`html:...`) only when `HtmlPreview` is top-most.
fn pixel_graphics_allowed_for_overlays(overlays: &[Overlay], cache_key: &str) -> bool {
    if overlays.is_empty() {
        true
    } else if matches!(overlays.last(), Some(Overlay::ImagePreview(_))) {
        !cache_key.starts_with("inline:") && !cache_key.starts_with("html:")
    } else if matches!(overlays.last(), Some(Overlay::HtmlPreview(_))) {
        cache_key.starts_with("html:")
    } else {
        false
    }
}

/// Evaluates whether a pending pixel graphic fits cleanly inside its visible region and above the bottom status row.
/// Returns `Ok(placement_rect)` when safe to emit, `Err(Some((fit_w, fit_h)))` when an oversized inline image
/// should be re-decoded at exact dimensions, or `Err(None)` when the graphic must be suppressed.
fn evaluate_pixel_placement(
    cache_key: &str,
    pending_rect: Rect,
    rendered_size: (u16, u16),
    inspector_area: Rect,
    inspector_scroll_y: u16,
    term_size: (u16, u16),
) -> std::result::Result<Rect, Option<(u16, u16)>> {
    let (rendered_cols, rendered_rows) = rendered_size;
    let (term_width, term_height) = term_size;
    let mut rect = pending_rect;
    let is_inline = cache_key.starts_with("inline:");

    let (avail_w, avail_h) = if is_inline {
        let header_rows = crate::ui::drive_view::inspector_header_rows(inspector_area);
        let body_y = inspector_area.y.saturating_add(header_rows);
        let body_h = inspector_area.height.saturating_sub(header_rows);
        let body_bottom = body_y.saturating_add(body_h);
        if inspector_scroll_y > 0 {
            if rect.y < body_y.saturating_add(inspector_scroll_y) {
                return Err(None);
            }
            rect.y = rect.y.saturating_sub(inspector_scroll_y);
        }
        if rect.y >= body_bottom {
            return Err(None);
        }
        let insp_w = inspector_area.width.saturating_sub(2);
        let insp_h = body_bottom.saturating_sub(rect.y);
        (insp_w, insp_h)
    } else {
        (rect.width, rect.height)
    };

    // Never allow any pixel graphic to touch the bottom-most terminal row (`term_height - 1`),
    // preventing Sixel upward terminal scrolling that desynchronizes Ratatui's grid.
    let safe_max_h = term_height.saturating_sub(1).saturating_sub(rect.y);
    let safe_max_w = term_width.saturating_sub(rect.x);
    let fit_w = avail_w.min(safe_max_w);
    let fit_h = avail_h.min(safe_max_h);

    let min_h = if cache_key.starts_with("html:") { 1 } else { 2 };
    if fit_w < 4 || fit_h < min_h {
        return Err(None);
    }
    if rendered_cols == 0 || rendered_rows == 0 {
        return Err(None);
    }
    if rendered_cols > fit_w || rendered_rows > fit_h {
        if is_inline {
            return Err(Some((fit_w, fit_h)));
        }
        return Err(None);
    }

    Ok(Rect::new(rect.x, rect.y, rendered_cols, rendered_rows))
}

/// Frame output buffer: a full frame (and any pixel graphic escapes) leaves in one flush.
const TERMINAL_WRITE_BUFFER: usize = 64 * 1024;

type TuiBackend = CrosstermBackend<BufWriter<Stdout>>;

const ACTIVITY_THROTTLE: Duration = Duration::from_secs(5);
const SPINNER_TICK_INTERVAL: Duration = Duration::from_millis(120);

fn has_active_spinner(app: &AppState, ui: &UiState) -> bool {
    app.sync_busy || ui.tasks.first_running().is_some()
}

fn next_ui_deadline(app: &AppState, ui: &UiState, now: Instant) -> Option<Instant> {
    let spinner = has_active_spinner(app, ui).then(|| now + SPINNER_TICK_INTERVAL);
    let toast_or_leader = earliest_deadline(
        ui.toasts.next_expiry(),
        ui.leader.map(|l| l.expiry(WHICH_KEY_TIMEOUT)),
    );
    earliest_deadline(spinner, toast_or_leader)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutSnapshot {
    overlays_len: usize,
    top_overlay: Option<ui::overlays::OverlayKind>,
    focus: ui::app::Focus,
    zoomed_pane: Option<ui::app::Focus>,
    leader: Option<char>,
    show_nav_rail: bool,
    narrow_pane: ui::app::NarrowPane,
    density: crate::config::DensityMode,
    nav_width_override: Option<u16>,
    list_width_override: Option<u16>,
    collapsed_sections_len: usize,
    collapsed_sites_len: usize,
    active_source: std::mem::Discriminant<ui::app::ActiveViewSource>,
    loading_folder: bool,
    folder_depth: usize,
    items_len: usize,
    active_selected_idx: Option<usize>,
    term_size: (u16, u16),
}

impl LayoutSnapshot {
    fn capture(app: &AppState, ui: &UiState) -> Self {
        Self {
            overlays_len: ui.overlays.len(),
            top_overlay: ui.overlays.last().map(Overlay::kind),
            focus: ui.focus,
            zoomed_pane: ui.zoomed_pane,
            leader: ui.leader.map(|l| l.leader),
            show_nav_rail: ui.show_nav_rail,
            narrow_pane: ui.narrow_pane,
            density: ui.density,
            nav_width_override: ui.nav_width_override,
            list_width_override: ui.list_width_override,
            collapsed_sections_len: ui.collapsed_sections.len(),
            collapsed_sites_len: ui.collapsed_sites.len(),
            active_source: std::mem::discriminant(&app.active_source),
            loading_folder: app.loading_folder,
            folder_depth: app.folder_stack.len(),
            items_len: app.current_items.len(),
            active_selected_idx: ui.list_scroll.selected_idx,
            term_size: (ui.term_width, ui.term_height),
        }
    }
}

fn event_invalidates_hitmap(ev: &CrosstermEvent) -> bool {
    matches!(
        ev,
        CrosstermEvent::Resize(_, _)
            | CrosstermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(_)
                    | MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown,
                ..
            })
    )
}

enum LoopStep {
    Continue,
    Quit,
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
    loop_state: &mut EventLoopState,
) -> LoopStep {
    if loop_state
        .last_activity_sent
        .is_none_or(|t| t.elapsed() >= ACTIVITY_THROTTLE)
    {
        app.sync_ctrl.request(SyncCommand::NotifyUserActivity);
        loop_state.last_activity_sent = Some(Instant::now());
    }
    let maybe_action = match ev {
        CrosstermEvent::Key(key) if is_actionable_key(key) => {
            event::resolve_key_with_leader(key, ui)
        }
        CrosstermEvent::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::Moved) => {
            if action::handle_mouse_move(mouse.column, mouse.row, ui) {
                loop_state.dirty = true;
            }
            None
        }
        CrosstermEvent::Mouse(mouse) => event::mouse_to_action(mouse, &ui.hitmap),
        CrosstermEvent::Paste(text) => Some(Action::Paste(text)),
        CrosstermEvent::Resize(w, h) => {
            ui.term_width = w;
            ui.term_height = h;
            loop_state.pending_resize = true;
            loop_state.dirty = true;
            None
        }
        CrosstermEvent::FocusGained => {
            app.sync_ctrl.request(SyncCommand::FocusGained);
            None
        }
        _ => None,
    };
    if let Some(act) = maybe_action {
        loop_state.dirty = true;
        if action::dispatch(act, app, ui) {
            return LoopStep::Quit;
        }
    }
    LoopStep::Continue
}

struct TerminalGuard {
    chrome: bitefoundry_tui_chrome::TerminalGuard,
    keyboard_enhanced: bool,
    kitty_used: bool,
    pixel_tracker: PixelLayerTracker,
    last_inspector_area: Rect,
}

impl TerminalGuard {
    fn enter(
        image_pref: ImageProtocolPreference,
    ) -> Result<(Self, Terminal<TuiBackend>, TerminalGraphicsCaps)> {
        // Probe graphics & cell pixel size while raw mode is active and BEFORE
        // EnterAlternateScreen / EnableMouseCapture / EnableBracketedPaste so mouse
        // movement or console-mode swaps never race with CSI/DA1/Kitty replies.
        enable_raw_mode()?;
        let probed_caps = img_preview::probe_terminal_graphics_caps(image_pref);
        let _ = disable_raw_mode();

        let chrome = bitefoundry_tui_chrome::TerminalGuard::enter(true, cfg!(not(windows)))?;
        let mut stdout = io::stdout();
        execute!(stdout, EnableFocusChange)?;
        let keyboard_enhanced = if supports_keyboard_enhancement().unwrap_or(false) {
            execute!(
                stdout,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            )
            .is_ok()
        } else {
            false
        };

        // One frame is assembled in a 64 KiB buffer and written in a single flush, instead of
        // one console write per cell run.
        let backend =
            CrosstermBackend::new(BufWriter::with_capacity(TERMINAL_WRITE_BUFFER, stdout));
        let mut terminal = Terminal::new(backend)?;
        terminal.hide_cursor()?;
        terminal.clear()?;

        Ok((
            Self {
                chrome,
                keyboard_enhanced,
                kitty_used: false,
                pixel_tracker: PixelLayerTracker::default(),
                last_inspector_area: Rect::default(),
            },
            terminal,
            probed_caps,
        ))
    }

    fn restore(&self) {
        let mut stdout = io::stdout();
        if self.kitty_used || KITTY_USED_GLOBAL.load(Ordering::Relaxed) {
            let _ = stdout.write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
            let _ = stdout.write_all(img_preview::kitty_delete_all_sequence().as_bytes());
            let _ = stdout.flush();
        }
        if self.keyboard_enhanced {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        let _ = execute!(stdout, DisableFocusChange);
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
        // `self.chrome` drops next and calls `restore_terminal_best_effort()` + Windows console restore.
    }
}

fn install_panic_hook(keyboard_enhanced: bool) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut stdout = io::stdout();
        if KITTY_USED_GLOBAL.load(Ordering::Relaxed) {
            let _ = stdout.write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
            let _ = stdout.write_all(img_preview::kitty_delete_all_sequence().as_bytes());
            let _ = stdout.flush();
        }
        if keyboard_enhanced {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        let _ = execute!(stdout, DisableFocusChange);
        restore_terminal_best_effort();
        prev(info);
    }));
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
    let (mut guard, mut terminal, probed_caps) = TerminalGuard::enter(config.image_protocol)?;
    install_panic_hook(guard.keyboard_enhanced);

    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiMsg>();
    let user_id = graph.my_user_id().map(str::to_string);

    // Try attaching to shared IPC daemon when auto_daemon is enabled or daemon already running
    let (sync_ctrl, mut core_rx) = if config.auto_daemon {
        if let Some(conn) = crate::daemon::try_connect_tui(&config, user_id.as_deref()).await {
            (conn.sync_ctrl, conn.events_rx)
        } else {
            let (tx, rx) = mpsc::unbounded_channel::<CoreEvent>();
            let ctrl = sync::spawn_sync_engine(config.clone(), graph.clone(), storage.clone(), tx);
            (ctrl, rx)
        }
    } else {
        let (tx, rx) = mpsc::unbounded_channel::<CoreEvent>();
        let ctrl = sync::spawn_sync_engine(config.clone(), graph.clone(), storage.clone(), tx);
        (ctrl, rx)
    };

    let mut ui =
        UiState::from_config_with_options(&config, theme_override.as_deref(), no_nerd_fonts);
    if let Ok(sz) = terminal.size() {
        ui.term_width = sz.width;
        ui.term_height = sz.height;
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
    draw_frame(&mut terminal, &mut app, &mut ui, &mut guard)?;

    let (term_ev_tx, mut term_ev_rx) = mpsc::unbounded_channel::<CrosstermEvent>();
    let event_reader = EventReader::spawn(move |ev| term_ev_tx.send(ev).is_ok())?;
    let mut pacer = FramePacer::default();
    pacer.mark_rendered(Instant::now());
    let mut loop_state = EventLoopState {
        dirty: false,
        pending_resize: false,
        last_activity_sent: None,
    };
    let mut force_immediate_draw = false;
    let mut next_spinner_at: Option<Instant> = None;
    let mut term_backlog: VecDeque<CrosstermEvent> = VecDeque::new();

    loop {
        if loop_state.pending_resize {
            loop_state.pending_resize = false;
            // Windows answers the cell-size VT probe on console input: pause the reader thread
            // so the probe reads its own reply, then restore ConPTY mouse capture and resume.
            #[cfg(windows)]
            {
                event_reader.pause();
                img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
                let _ = guard.chrome.set_mouse_capture(ui.hover.capture_enabled);
                event_reader.resume();
            }
            #[cfg(not(windows))]
            {
                img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
            }
            app.rendered_images.retain(|k, _| !k.starts_with("inline:"));
            if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
                if action::dispatch(Action::LoadPreviewImage, &mut app, &mut ui) {
                    break;
                }
            } else {
                app.ensure_inspector_loaded(&ui);
            }
            loop_state.dirty = true;
            force_immediate_draw = true;
        }

        if ui.mouse_capture_dirty {
            ui.mouse_capture_dirty = false;
            let _ = guard.chrome.set_mouse_capture(ui.hover.capture_enabled);
        }

        if let Some(seq) = ui.pending_osc52.take() {
            let out = terminal.backend_mut();
            let _ = out.write_all(seq.as_bytes());
            let _ = out.flush();
        }

        if loop_state.dirty {
            let now = Instant::now();
            if force_immediate_draw || pacer.next_render_delay(now).is_none() {
                draw_frame(&mut terminal, &mut app, &mut ui, &mut guard)?;
                pacer.mark_rendered(Instant::now());
                loop_state.dirty = false;
                force_immediate_draw = false;
            }
        }

        let mut should_quit = false;
        let mut need_redraw_before_coalesce = false;
        if term_backlog.is_empty() {
            let now = Instant::now();
            if !has_active_spinner(&app, &ui) {
                next_spinner_at = None;
            } else if next_spinner_at.is_none() {
                next_spinner_at = Some(now + SPINNER_TICK_INTERVAL);
            }
            let ui_deadline = if let Some(sp_at) = next_spinner_at {
                let toast_or_leader = earliest_deadline(
                    ui.toasts.next_expiry(),
                    ui.leader.map(|l| l.expiry(WHICH_KEY_TIMEOUT)),
                );
                earliest_deadline(Some(sp_at), toast_or_leader)
            } else {
                next_ui_deadline(&app, &ui, now)
            };
            let render_deadline = if loop_state.dirty {
                pacer.next_render_deadline(now)
            } else {
                None
            };
            let wake_deadline = earliest_deadline(ui_deadline, render_deadline);

            tokio::select! {
                () = async {
                    match wake_deadline {
                        Some(deadline) => {
                            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let tick_now = Instant::now();
                    let before = ui.toasts.len();
                    ui.toasts.tick(tick_now);
                    if ui.toasts.len() != before {
                        loop_state.dirty = true;
                    }
                    if ui.leader.is_some_and(|l| l.is_expired(tick_now, WHICH_KEY_TIMEOUT)) {
                        ui.leader = None;
                        loop_state.dirty = true;
                    }
                    if has_active_spinner(&app, &ui) {
                        if next_spinner_at.is_none_or(|at| tick_now >= at) {
                            ui.spinner_tick = ui.spinner_tick.wrapping_add(1);
                            next_spinner_at = Some(tick_now + SPINNER_TICK_INTERVAL);
                            loop_state.dirty = true;
                        }
                    } else {
                        next_spinner_at = None;
                    }
                }
                Some(core_ev) = core_rx.recv() => {
                    let before = LayoutSnapshot::capture(&app, &ui);
                    app.apply_core_event(core_ev, &mut ui);
                    loop_state.dirty = true;
                    if LayoutSnapshot::capture(&app, &ui) != before {
                        need_redraw_before_coalesce = true;
                    }
                }
                Some(ui_msg) = ui_rx.recv() => {
                    let before = LayoutSnapshot::capture(&app, &ui);
                    app.apply_ui_msg(ui_msg, &mut ui);
                    loop_state.dirty = true;
                    if LayoutSnapshot::capture(&app, &ui) != before {
                        need_redraw_before_coalesce = true;
                    }
                }
                maybe_ev = term_ev_rx.recv() => {
                    match maybe_ev {
                        Some(ev) => {
                            let mut coalesced = Vec::with_capacity(1);
                            coalesce_pushed_event(&mut coalesced, ev);
                            while matches!(
                                coalesced.last(),
                                Some(CrosstermEvent::Mouse(MouseEvent {
                                    kind: MouseEventKind::Moved,
                                    ..
                                }))
                            ) {
                                match term_ev_rx.try_recv() {
                                    Ok(next_ev) => {
                                        let is_moved = matches!(
                                            next_ev,
                                            CrosstermEvent::Mouse(MouseEvent {
                                                kind: MouseEventKind::Moved,
                                                ..
                                            })
                                        );
                                        coalesce_pushed_event(&mut coalesced, next_ev);
                                        if !is_moved {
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
                            term_backlog.extend(coalesced);
                        }
                        None => should_quit = true,
                    }
                }
            }
        }
        if should_quit {
            break;
        }

        if let Some(ev) = term_backlog.pop_front() {
            let invalidates = event_invalidates_hitmap(&ev);
            let before = LayoutSnapshot::capture(&app, &ui);
            if matches!(
                handle_terminal_event(ev, &mut app, &mut ui, &mut loop_state),
                LoopStep::Quit
            ) {
                should_quit = true;
            }
            if invalidates || LayoutSnapshot::capture(&app, &ui) != before {
                need_redraw_before_coalesce = true;
            }
        }
        if should_quit {
            break;
        }

        // Dual-bounded event draining (BATCH_EVENT_CAP = 4096, BATCH_TIME_CAP = 16ms) with
        // hover-storm coalescing, stopping immediately after clicks, wheel scrolls, resizes,
        // or any layout/overlay/selection change so subsequent clicks hit-test a fresh hitmap.
        let batch_start = Instant::now();
        let mut drained = 0usize;
        while drained < BATCH_EVENT_CAP
            && batch_start.elapsed() < BATCH_TIME_CAP
            && !ui.mouse_capture_dirty
            && !need_redraw_before_coalesce
        {
            let mut progressed = false;
            while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
                match core_rx.try_recv() {
                    Ok(ev) => {
                        let before = LayoutSnapshot::capture(&app, &ui);
                        app.apply_core_event(ev, &mut ui);
                        loop_state.dirty = true;
                        drained += 1;
                        progressed = true;
                        if LayoutSnapshot::capture(&app, &ui) != before {
                            need_redraw_before_coalesce = true;
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            if need_redraw_before_coalesce {
                break;
            }
            while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
                match ui_rx.try_recv() {
                    Ok(msg) => {
                        let before = LayoutSnapshot::capture(&app, &ui);
                        app.apply_ui_msg(msg, &mut ui);
                        loop_state.dirty = true;
                        drained += 1;
                        progressed = true;
                        if LayoutSnapshot::capture(&app, &ui) != before {
                            need_redraw_before_coalesce = true;
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            if need_redraw_before_coalesce {
                break;
            }
            if term_backlog.is_empty() {
                let mut coalesced: Vec<CrosstermEvent> = Vec::new();
                while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
                    match term_ev_rx.try_recv() {
                        Ok(ev) => {
                            let stops_pull = event_invalidates_hitmap(&ev);
                            coalesce_pushed_event(&mut coalesced, ev);
                            drained += 1;
                            progressed = true;
                            if stops_pull {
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
                term_backlog.extend(coalesced);
            }
            while let Some(ev) = term_backlog.pop_front() {
                if ui.mouse_capture_dirty {
                    term_backlog.push_front(ev);
                    break;
                }
                let invalidates = event_invalidates_hitmap(&ev);
                let before = LayoutSnapshot::capture(&app, &ui);
                progressed = true;
                if matches!(
                    handle_terminal_event(ev, &mut app, &mut ui, &mut loop_state),
                    LoopStep::Quit
                ) {
                    should_quit = true;
                    break;
                }
                if invalidates || LayoutSnapshot::capture(&app, &ui) != before {
                    need_redraw_before_coalesce = true;
                    break;
                }
                if batch_start.elapsed() >= BATCH_TIME_CAP {
                    break;
                }
            }
            if should_quit || need_redraw_before_coalesce || !progressed {
                break;
            }
        }
        if need_redraw_before_coalesce {
            force_immediate_draw = true;
        }
        if should_quit {
            break;
        }
    }

    event_reader.pause();
    drop(event_reader);
    app.html_server.shutdown();
    app.sync_ctrl.request(SyncCommand::Shutdown);
    drop(guard);
    Ok(())
}

fn draw_frame(
    terminal: &mut Terminal<TuiBackend>,
    app: &mut AppState,
    ui: &mut UiState,
    guard: &mut TerminalGuard,
) -> Result<()> {
    let size = terminal.size()?;
    if !is_safe_terminal_area(Rect::new(0, 0, size.width, size.height)) {
        return Ok(());
    }

    // Nesting-safe DEC Mode 2026 (`?2026h`/`?2026l`) guard: RAII drop ensures `?2026l` is
    // emitted on early `?` return and tracked for panic-safe restoration.
    let sync_guard = SyncGuard::begin()?;

    // Render into Ratatui's back buffer first so pixel erasure can mark invalidated cells
    // with `CellDiffOption::AlwaysUpdate` and commit the frame in a single diff pass.
    terminal.autoresize()?;
    let cursor_pos = {
        let mut frame = terminal.get_frame();
        ui::draw(&mut frame, app, ui)
    };

    // Detect startup / pane-resize geometry changes in the inspector so inline images re-decode cleanly.
    if ui.inspector_scroll.area != guard.last_inspector_area {
        guard.last_inspector_area = ui.inspector_scroll.area;
        if ui.inspector_scroll.area.width > 0 && ui.inspector_scroll.area.height > 0 {
            app.rendered_images.retain(|k, _| !k.starts_with("inline:"));
            app.ensure_inspector_loaded(ui);
        }
    }

    enum DeferredPixelPayload {
        Direct(String),
        Cached {
            base_key: String,
            crop: Option<(u16, u16, u16, u16)>,
        },
    }

    // Resolve desired pixel graphic placements with overlay Z-order, scroll, crop, and overflow guards.
    // Payloads for cropped viewports are deferred until `pixel_tracker.plan_transition` confirms emission.
    let mut desired: Vec<ActivePixelGraphic> = Vec::new();
    let mut desired_sources: Vec<DeferredPixelPayload> = Vec::new();
    let pending_list = std::mem::take(&mut ui.pending_pixel_graphics);
    let body_h = crate::ui::drive_view::inspector_body_height(ui.inspector_scroll.area);
    let max_off = ui.inspector_scroll.total_lines.saturating_sub(body_h);
    let inspector_scroll_y = ui.inspector_scroll.offset.min(max_off) as u16;
    let mut redecode_requests: Vec<(String, u16, u16)> = Vec::new();

    for pending in pending_list {
        if !pixel_graphics_allowed_for_overlays(&ui.overlays, &pending.cache_key) {
            continue;
        }
        let (base_key, crop) = parse_pixel_key(&pending.cache_key);
        let resolved: Option<(TerminalImageProtocol, u16, u16, usize, DeferredPixelPayload)> =
            if let Some(direct_payload) = pending.payload {
                let len = direct_payload.len();
                Some((
                    pending.protocol,
                    pending.rect.width,
                    pending.rect.height,
                    len,
                    DeferredPixelPayload::Direct(direct_payload),
                ))
            } else {
                let Some(rendered) = app.rendered_images.get(base_key) else {
                    continue;
                };
                if let Some((sx, sy, vw, vh)) = crop {
                    rendered
                        .viewport_pixel_dims(sx, sy, vw, vh)
                        .map(|(dw, dh)| {
                            (
                                rendered.protocol,
                                dw,
                                dh,
                                rendered.pixel_payload.as_ref().map_or(0, String::len),
                                DeferredPixelPayload::Cached {
                                    base_key: base_key.to_string(),
                                    crop: Some((sx, sy, vw, vh)),
                                },
                            )
                        })
                } else {
                    rendered.pixel_payload.as_deref().map(|p| {
                        (
                            rendered.protocol,
                            rendered.cols,
                            rendered.rows,
                            p.len(),
                            DeferredPixelPayload::Cached {
                                base_key: base_key.to_string(),
                                crop: None,
                            },
                        )
                    })
                }
            };
        let Some((protocol, draw_cols, draw_rows, payload_len, source)) = resolved else {
            continue;
        };

        match evaluate_pixel_placement(
            &pending.cache_key,
            pending.rect,
            (draw_cols, draw_rows),
            ui.inspector_scroll.area,
            inspector_scroll_y,
            (ui.term_width, ui.term_height),
        ) {
            Ok(placement_rect) => {
                desired.push(ActivePixelGraphic {
                    cache_key: pending.cache_key,
                    rect: placement_rect,
                    protocol,
                    cols: draw_cols,
                    rows: draw_rows,
                    payload_len,
                });
                desired_sources.push(source);
            }
            Err(Some((fit_w, fit_h))) => {
                redecode_requests.push((base_key.to_string(), fit_w, fit_h));
            }
            Err(None) => {}
        }
    }

    for (cache_key, fit_w, fit_h) in redecode_requests {
        app.rendered_images.remove(&cache_key);
        if let Some(item) = app.active_item() {
            if app.inline_image_cache_key(&item) == cache_key {
                let bg_rgb = img_preview::color_to_rgb(
                    ui.theme.bg_canvas,
                    img_preview::color_to_rgb(ui.theme.bg_elevated, (18, 20, 26)),
                );
                app.request_image_decode(
                    &item,
                    cache_key,
                    img_preview::FitBox::fixed(fit_w, fit_h),
                    bg_rgb,
                    ui.graphics_caps,
                );
            }
        }
    }

    let term_size = (ui.term_width, ui.term_height);
    let plan = guard
        .pixel_tracker
        .plan_transition(&desired, term_size, guard.kitty_used);

    if plan.erase_and_redraw {
        let out = terminal.backend_mut();
        if plan.delete_kitty {
            let _ = out.write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
            let _ = out.write_all(img_preview::kitty_delete_all_sequence().as_bytes());
        }
        for rect in &plan.erase_rects {
            let erase = img_preview::erase_pixel_rect_sequence(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                ui.term_width,
                ui.term_height,
            );
            if !erase.is_empty() {
                let _ = out.write_all(erase.as_bytes());
            }
        }
        let _ = out.flush();
        mark_rects_always_update(terminal.current_buffer_mut(), &plan.erase_rects);
    }

    terminal.apply_buffer_with_cursor(cursor_pos.map(|(x, y)| Position::new(x, y)))?;

    if plan.emit_desired {
        let out = terminal.backend_mut();
        for (graphic, source) in desired.iter().zip(desired_sources) {
            let payload: Option<Cow<'_, str>> = match source {
                DeferredPixelPayload::Direct(p) => Some(Cow::Owned(p)),
                DeferredPixelPayload::Cached { base_key, crop } => {
                    app.rendered_images.get(&base_key).and_then(|rendered| {
                        if let Some((sx, sy, vw, vh)) = crop {
                            rendered
                                .viewport_pixel_payload(sx, sy, vw, vh)
                                .map(|(p, _, _)| Cow::Owned(p))
                        } else {
                            rendered.pixel_payload.as_deref().map(Cow::Borrowed)
                        }
                    })
                }
            };
            let Some(payload) = payload else {
                continue;
            };
            let move_seq = format!("\x1b[{};{}H", graphic.rect.y + 1, graphic.rect.x + 1);
            let _ = out.write_all(move_seq.as_bytes());
            let _ = out.write_all(payload.as_bytes());
            if graphic.protocol == TerminalImageProtocol::Kitty {
                guard.kitty_used = true;
                KITTY_USED_GLOBAL.store(true, Ordering::Relaxed);
            }
        }
        let _ = out.flush();
        if let Some((cx, cy)) = cursor_pos {
            terminal.show_cursor()?;
            terminal.set_cursor_position((cx, cy))?;
            let _ = terminal.backend_mut().flush();
        }
    } else if plan.delete_kitty {
        guard.kitty_used = false;
    }

    guard.pixel_tracker.commit(desired, term_size);

    sync_guard.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::DriveItem;
    use crate::ui::overlays::image_preview::ImagePreviewOverlay;

    #[tokio::test]
    async fn event_reader_channel_try_recv_is_non_blocking_and_wakes_immediately() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let (tx, mut rx) = mpsc::unbounded_channel::<CrosstermEvent>();

        // Empty queue returns immediately without blocking.
        let t0 = Instant::now();
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(t0.elapsed() < Duration::from_millis(5));

        // Async recv wakes immediately on single keystroke without waiting for any tick.
        let tx_bg = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let _ = tx_bg.send(CrosstermEvent::Key(KeyEvent::new(
                KeyCode::Char('j'),
                KeyModifiers::NONE,
            )));
        });
        let t1 = Instant::now();
        let ev = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("recv must wake immediately");
        assert!(matches!(
            ev,
            Some(CrosstermEvent::Key(KeyEvent {
                code: KeyCode::Char('j'),
                ..
            }))
        ));
        assert!(t1.elapsed() < Duration::from_millis(80));

        // Subsequent try_recv does not poison future async recv wakers.
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let _ = tx.send(CrosstermEvent::Resize(100, 40));
        let ev2 = tokio::time::timeout(Duration::from_millis(50), rx.recv())
            .await
            .expect("second recv must wake immediately after try_recv");
        assert_eq!(ev2, Some(CrosstermEvent::Resize(100, 40)));

        // Dropping all senders reports clean EOF.
        drop(tx);
        assert!(rx.recv().await.is_none());
    }

    fn sample_graphic(
        key: &str,
        rect: Rect,
        protocol: TerminalImageProtocol,
        payload_len: usize,
    ) -> ActivePixelGraphic {
        ActivePixelGraphic {
            cache_key: key.to_string(),
            rect,
            protocol,
            cols: rect.width,
            rows: rect.height,
            payload_len,
        }
    }

    #[test]
    fn test_pixel_tracker_image_to_non_image_triggers_erase_and_redraw() {
        let mut tracker = PixelLayerTracker::default();
        let img_a = sample_graphic(
            "inline:d1:i1",
            Rect::new(60, 10, 30, 12),
            TerminalImageProtocol::Sixel,
            4096,
        );
        tracker.commit(vec![img_a.clone()], (120, 36));

        let plan = tracker.plan_transition(&[], (120, 36), false);
        assert!(plan.erase_and_redraw);
        assert!(!plan.delete_kitty);
        assert_eq!(plan.erase_rects, vec![img_a.rect]);
        assert!(!plan.emit_desired);
    }

    #[test]
    fn test_pixel_tracker_image_a_to_image_b_erases_and_emits_b() {
        let mut tracker = PixelLayerTracker::default();
        let img_a = sample_graphic(
            "inline:d1:i1",
            Rect::new(60, 10, 30, 12),
            TerminalImageProtocol::Kitty,
            4096,
        );
        let img_b = sample_graphic(
            "inline:d1:i2",
            Rect::new(60, 10, 28, 10),
            TerminalImageProtocol::Kitty,
            3072,
        );
        tracker.commit(vec![img_a.clone()], (120, 36));

        let plan = tracker.plan_transition(&[img_b], (120, 36), true);
        assert!(plan.erase_and_redraw);
        assert!(plan.delete_kitty);
        assert_eq!(plan.erase_rects, vec![img_a.rect]);
        assert!(plan.emit_desired);
    }

    #[test]
    fn test_pixel_tracker_unchanged_spinner_tick_skips_erase_and_reemit() {
        let mut tracker = PixelLayerTracker::default();
        let img_a = sample_graphic(
            "inline:d1:i1",
            Rect::new(60, 10, 30, 12),
            TerminalImageProtocol::Sixel,
            4096,
        );
        tracker.commit(vec![img_a.clone()], (120, 36));

        let plan = tracker.plan_transition(std::slice::from_ref(&img_a), (120, 36), false);
        assert!(!plan.erase_and_redraw);
        assert!(!plan.delete_kitty);
        assert!(plan.erase_rects.is_empty());
        assert!(!plan.emit_desired);

        // Terminal resize with the same rect still forces erase + redraw + re-emit
        let resize_plan = tracker.plan_transition(&[img_a], (130, 36), false);
        assert!(resize_plan.erase_and_redraw);
        assert!(resize_plan.emit_desired);
    }

    #[test]
    fn test_overlay_z_order_guard_suppresses_pixels_under_non_image_modals() {
        let item = DriveItem {
            id: "img1".into(),
            drive_id: "d1".into(),
            name: "photo.png".into(),
            mime_type: Some("image/png".into()),
            ..Default::default()
        };
        let modal = ImagePreviewOverlay::from_folder_items(&[item], Some("img1")).unwrap();

        // No overlays: inline allowed
        assert!(pixel_graphics_allowed_for_overlays(&[], "inline:d1:img1"));

        // ImagePreview alone: modal allowed, inline blocked
        let only_img = vec![Overlay::ImagePreview(modal.clone())];
        assert!(pixel_graphics_allowed_for_overlays(
            &only_img,
            "modal:d1:img1:80x24:sixel"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &only_img,
            "inline:d1:img1"
        ));

        // CommandPalette over inline: blocked -> desired becomes [] and triggers erase
        let cmd_palette = vec![Overlay::command_palette()];
        assert!(!pixel_graphics_allowed_for_overlays(
            &cmd_palette,
            "inline:d1:img1"
        ));

        // ConfirmDialog stacked on top of ImagePreviewOverlay: BOTH modal and inline blocked
        let stacked = vec![
            Overlay::ImagePreview(modal),
            Overlay::confirm("Quit SharePoint TUI?", None),
        ];
        assert!(!pixel_graphics_allowed_for_overlays(
            &stacked,
            "modal:d1:img1:80x24:sixel"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &stacked,
            "inline:d1:img1"
        ));

        // HtmlPreviewOverlay alone: html: allowed, inline/modal blocked; stacked ConfirmDialog blocks html:
        let html_ov = crate::ui::overlays::html_preview::HtmlPreviewOverlay::new(
            "chart.html",
            "<html><body><p>Hi</p></body></html>".into(),
            None,
        );
        let only_html = vec![Overlay::HtmlPreview(Box::new(html_ov))];
        assert!(pixel_graphics_allowed_for_overlays(
            &only_html,
            "html:3:0:40:8:kitty"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &only_html,
            "inline:d1:img1"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &only_html,
            "modal:d1:img1:80x24:sixel"
        ));
        let stacked_html = vec![
            Overlay::HtmlPreview(Box::new(
                crate::ui::overlays::html_preview::HtmlPreviewOverlay::new(
                    "chart.html",
                    "<html><body><p>Hi</p></body></html>".into(),
                    None,
                ),
            )),
            Overlay::confirm("Close?", None),
        ];
        assert!(!pixel_graphics_allowed_for_overlays(
            &stacked_html,
            "html:3:0:40:8:kitty"
        ));

        // Verify tracker transitions from active image -> [] with erase_and_redraw
        let mut tracker = PixelLayerTracker::default();
        let active = sample_graphic(
            "modal:d1:img1:80x24:sixel",
            Rect::new(4, 3, 80, 24),
            TerminalImageProtocol::Sixel,
            8192,
        );
        tracker.commit(vec![active.clone()], (120, 36));
        let plan = tracker.plan_transition(&[], (120, 36), false);
        assert!(plan.erase_and_redraw);
        assert_eq!(plan.erase_rects, vec![active.rect]);
        assert!(!plan.emit_desired);
    }

    #[test]
    fn test_oversized_inline_image_suppressed_and_requests_exact_redecode() {
        let inspector_area = Rect::new(60, 0, 50, 25);
        // VersionsLoaded pushed img_y to row 18, leaving only 7 rows (y=18..25),
        // while the cached Sixel image is 12 rows tall.
        let pending_rect = Rect::new(61, 18, 40, 7);
        let res = evaluate_pixel_placement(
            "inline:d1:i1",
            pending_rect,
            (40, 12),
            inspector_area,
            0,
            (120, 26),
        );
        // Bottom-row guard reserves row 25 (`term_height - 1`), so safe_max_h = 25 - 18 = 7
        assert_eq!(res, Err(Some((48, 7))));

        // Once re-decoded to fit (40x7), placement succeeds cleanly above bottom status row
        let ok = evaluate_pixel_placement(
            "inline:d1:i1",
            pending_rect,
            (40, 7),
            inspector_area,
            0,
            (120, 26),
        );
        assert_eq!(ok, Ok(Rect::new(61, 18, 40, 7)));

        // Scrolled past the top of inspector body -> suppressed without re-decode
        let scrolled_out = evaluate_pixel_placement(
            "inline:d1:i1",
            Rect::new(61, 10, 40, 7),
            (40, 7),
            inspector_area,
            12,
            (120, 26),
        );
        assert_eq!(scrolled_out, Err(None));

        // Tiny inspector space (< 2 rows) -> suppressed completely
        let too_small = evaluate_pixel_placement(
            "inline:d1:i1",
            Rect::new(61, 24, 40, 1),
            (40, 7),
            inspector_area,
            0,
            (120, 26),
        );
        assert_eq!(too_small, Err(None));
    }

    #[test]
    fn mark_rects_always_update_forces_diff_only_in_erased_regions() {
        let prev = Buffer::with_lines([
            "abcdefghijkl",
            "한글테스트문",
            "0123456789ab",
            "zzzzzzzzzzzz",
        ]);
        let mut next = prev.clone();

        // Erase rect starts at x=3 (straddling '글' at cols 2..4) and covers rows 1..3.
        let erase = Rect::new(3, 1, 4, 2);
        mark_rects_always_update(&mut next, &[erase]);

        let updated: Vec<(u16, u16)> = prev.diff_iter(&next).map(|(x, y, _)| (x, y)).collect();
        // Straddling wide char '글' at (2, 1) and cells inside erase rect are emitted.
        assert!(updated.contains(&(2, 1)));
        assert!(updated.contains(&(4, 1)));
        assert!(updated.contains(&(3, 2)));
        assert!(updated.contains(&(6, 2)));
        // Unrelated rows stay untouched.
        assert!(!updated.iter().any(|&(_, y)| y == 0 || y == 3));
        assert!(!updated.contains(&(0, 1)));
        assert!(!updated.contains(&(8, 2)));
    }

    #[test]
    fn sixel_crop_only_skips_erase_and_redraw() {
        let mut tracker = PixelLayerTracker::default();
        let rect = Rect::new(10, 3, 80, 24);
        let top = sample_graphic(
            "modal:d1:i1:rev1:100x30:100%:10x20:sixel#crop:0,0,80,24",
            rect,
            TerminalImageProtocol::Sixel,
            12_000,
        );
        let scrolled = sample_graphic(
            "modal:d1:i1:rev1:100x30:100%:10x20:sixel#crop:0,4,80,24",
            rect,
            TerminalImageProtocol::Sixel,
            12_500,
        );
        tracker.commit(vec![top], (120, 36));

        // Same base image, same rect, Sixel, no terminal resize -> flicker-free re-emit without erase/clear
        let plan = tracker.plan_transition(std::slice::from_ref(&scrolled), (120, 36), false);
        assert!(!plan.erase_and_redraw);
        assert!(!plan.delete_kitty);
        assert!(plan.erase_rects.is_empty());
        assert!(plan.emit_desired);

        // Terminal resize still forces full erase + redraw
        let resized = tracker.plan_transition(std::slice::from_ref(&scrolled), (124, 36), false);
        assert!(resized.erase_and_redraw);
        assert!(resized.emit_desired);

        // Different rect forces erase + redraw
        let moved = sample_graphic(
            "modal:d1:i1:rev1:100x30:100%:10x20:sixel#crop:0,4,80,24",
            Rect::new(12, 3, 80, 24),
            TerminalImageProtocol::Sixel,
            12_500,
        );
        let moved_plan = tracker.plan_transition(&[moved], (120, 36), false);
        assert!(moved_plan.erase_and_redraw);

        // Different base image forces erase + redraw
        let other_img = sample_graphic(
            "modal:d1:i2:rev1:100x30:100%:10x20:sixel#crop:0,0,80,24",
            rect,
            TerminalImageProtocol::Sixel,
            12_500,
        );
        let other_plan = tracker.plan_transition(&[other_img], (120, 36), false);
        assert!(other_plan.erase_and_redraw);
    }

    #[test]
    fn test_vt_mouse_enable_and_disable_ansi_sequences() {
        let mut enable_buf = Vec::new();
        bitefoundry_tui_mouse::write_enable_mouse_any(&mut enable_buf).unwrap();
        assert_eq!(
            String::from_utf8(enable_buf).unwrap(),
            bitefoundry_tui_mouse::VT_ENABLE_MOUSE_ANY
        );
        assert!(bitefoundry_tui_mouse::VT_ENABLE_MOUSE_ANY.contains("\x1b[?1003h"));

        let mut disable_buf = Vec::new();
        bitefoundry_tui_mouse::write_disable_mouse(&mut disable_buf).unwrap();
        assert_eq!(
            String::from_utf8(disable_buf).unwrap(),
            bitefoundry_tui_mouse::VT_DISABLE_MOUSE
        );
        assert!(bitefoundry_tui_mouse::VT_DISABLE_MOUSE.contains("\x1b[?1003l"));
    }

    #[test]
    fn coalesces_burst_of_mouse_moved_events_without_dropping_next_key() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mk_move = |col: u16, row: u16| {
            CrosstermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column: col,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let key = CrosstermEvent::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT));
        let mut coalesced = Vec::new();
        coalesce_pushed_event(&mut coalesced, mk_move(10, 4));
        coalesce_pushed_event(&mut coalesced, mk_move(11, 4));
        coalesce_pushed_event(&mut coalesced, mk_move(15, 7));
        coalesce_pushed_event(&mut coalesced, key.clone());

        assert_eq!(coalesced.len(), 2);
        assert_eq!(coalesced[0], mk_move(15, 7));
        assert_eq!(
            coalesced[1], key,
            "following non-Moved event must not be dropped"
        );
    }

    #[test]
    fn event_invalidates_hitmap_for_clicks_scrolls_and_resizes() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton};

        let click = CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        let wheel = CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        let moved = CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        assert!(event_invalidates_hitmap(&click));
        assert!(event_invalidates_hitmap(&wheel));
        assert!(event_invalidates_hitmap(&CrosstermEvent::Resize(100, 30)));
        assert!(!event_invalidates_hitmap(&moved));
        assert!(!event_invalidates_hitmap(&CrosstermEvent::Key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)
        )));
    }

    #[tokio::test]
    async fn next_ui_deadline_returns_none_when_idle_and_earliest_when_active() {
        let (mut app, mut ui) = crate::ui::app::tests::make_test_app();
        let now = Instant::now();

        // Completely idle: no sync spinner, no running task, no toasts -> None (0 wakeups/sec).
        assert_eq!(next_ui_deadline(&app, &ui, now), None);

        // Sync busy -> 120ms spinner deadline.
        app.sync_busy = true;
        assert_eq!(
            next_ui_deadline(&app, &ui, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );
        app.sync_busy = false;

        // Running background task -> 120ms spinner deadline.
        ui.tasks.begin("Downloading file");
        assert_eq!(
            next_ui_deadline(&app, &ui, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );
        ui.tasks.finish("Downloading file", None);
        assert_eq!(next_ui_deadline(&app, &ui, now), None);

        // Toast active while otherwise idle -> exact toast expiry deadline.
        let toast_expiry = now + Duration::from_secs(4);
        ui.toasts.push(crate::ui::toast::Toast {
            message: "Uploaded".to_string(),
            kind: crate::ui::toast::ToastKind::Success,
            created: now,
            ttl: Duration::from_secs(4),
        });
        assert_eq!(next_ui_deadline(&app, &ui, now), Some(toast_expiry));

        // Both spinner (120ms) and toast (4s) active -> earliest deadline (spinner).
        app.sync_busy = true;
        assert_eq!(
            next_ui_deadline(&app, &ui, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );

        // Toast expiring sooner than 120ms wins over spinner.
        let soon_expiry = now + Duration::from_millis(40);
        ui.toasts.push(crate::ui::toast::Toast {
            message: "Quick".to_string(),
            kind: crate::ui::toast::ToastKind::Info,
            created: now,
            ttl: Duration::from_millis(40),
        });
        assert_eq!(next_ui_deadline(&app, &ui, now), Some(soon_expiry));

        // Active which-key leader schedules exact WHICH_KEY_TIMEOUT expiry and returns to None when cleared.
        app.sync_busy = false;
        ui.toasts.clear();
        assert_eq!(next_ui_deadline(&app, &ui, now), None);
        let leader = bitefoundry_tui_chrome::LeaderState::new('g', now);
        ui.leader = Some(leader);
        assert_eq!(
            next_ui_deadline(&app, &ui, now),
            Some(leader.expiry(WHICH_KEY_TIMEOUT))
        );
        ui.leader = None;
        assert_eq!(next_ui_deadline(&app, &ui, now), None);
        app.sync_ctrl.request(SyncCommand::Shutdown);
    }

    #[tokio::test]
    async fn layout_snapshot_is_copy_and_detects_layout_changes() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<LayoutSnapshot>();

        let (mut app, mut ui) = crate::ui::app::tests::make_test_app();
        let snap1 = LayoutSnapshot::capture(&app, &ui);
        let snap1_copy = snap1;
        assert_eq!(snap1, snap1_copy);

        ui.push_overlay(Overlay::command_palette());
        let snap2 = LayoutSnapshot::capture(&app, &ui);
        assert_ne!(snap1, snap2);

        ui.pop_overlay();
        assert_eq!(LayoutSnapshot::capture(&app, &ui), snap1);

        ui.zoomed_pane = Some(crate::ui::app::Focus::Inspector);
        let snap_zoom = LayoutSnapshot::capture(&app, &ui);
        assert_ne!(snap1, snap_zoom);
        ui.zoomed_pane = None;
        assert_eq!(LayoutSnapshot::capture(&app, &ui), snap1);

        ui.leader = Some(bitefoundry_tui_chrome::LeaderState::new(
            'g',
            Instant::now(),
        ));
        let snap_leader = LayoutSnapshot::capture(&app, &ui);
        assert_ne!(snap1, snap_leader);
        ui.leader = None;
        assert_eq!(LayoutSnapshot::capture(&app, &ui), snap1);

        app.active_source = crate::ui::app::ActiveViewSource::Recent;
        let snap3 = LayoutSnapshot::capture(&app, &ui);
        assert_ne!(snap1, snap3);

        app.sync_ctrl.request(SyncCommand::Shutdown);
    }
}
