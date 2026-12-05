//! Mouse wheel scrolling, hit-tested click dispatch, timed double-click, drag text selection,
//! pane divider resizing, scrollbar track/thumb dragging, and hover tracking.

use std::time::Instant;

use bitefoundry_tui_mouse::encode_osc52_auto;
use ratatui::layout::{Position, Rect};

use super::super::app::{AppState, Focus, NarrowPane, UiState};
use super::super::drive_view::{inspector_body_height, list_visible_items};
use super::super::hitmap::{ButtonId, DividerId, HitTarget, ScrollId};
use super::super::nav_pane::build_nav_rows;
use super::super::overlays::{Overlay, OverlayKind, OverlayOutcome};
use super::super::toast::ToastKind;
use super::{dispatch, dispatch_workspace, drag_drop, navigation, Action};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::MouseScroll { delta, column, row } => {
            let pos = Position::new(column, row);
            if ui.inspector_scroll.area.contains(pos) {
                let vh = inspector_body_height(ui.inspector_scroll.area);
                if delta < 0 {
                    ui.inspector_scroll.scroll_up((-delta) as usize);
                } else {
                    ui.inspector_scroll.scroll_down(delta as usize, vh);
                }
            } else if ui.list_area.contains(pos) {
                let visible = list_visible_items(ui.list_area, ui.density);
                ui.list_scroll = ui
                    .list_scroll
                    .saturating_add_signed(delta as isize)
                    .min(app.current_items.len().saturating_sub(visible));
                ui.list_follow_selected = false;
            } else if ui.nav_area.contains(pos) {
                let visible = ui.nav_area.height.saturating_sub(2) as usize;
                ui.nav_scroll = ui
                    .nav_scroll
                    .saturating_add_signed(delta as isize)
                    .min(build_nav_rows(app, ui).len().saturating_sub(visible));
                ui.nav_follow_selected = false;
            } else if delta < 0 {
                return Ok(dispatch_workspace(Action::MoveUp, app, ui));
            } else {
                return Ok(dispatch_workspace(Action::MoveDown, app, ui));
            }
            Ok(false)
        }
        other => Err(other),
    }
}

pub(super) fn handle_toggle_capture(ui: &mut UiState) -> bool {
    let enabled = ui.hover.toggle_capture();
    if !enabled {
        ui.item_drag.cancel();
        ui.drag_selection.clear();
        ui.divider_drag.cancel();
        ui.scrollbar_drag.cancel();
        ui.theme_picker_hover = None;
    }
    ui.mouse_capture_dirty = true;
    ui.toast(
        if enabled {
            "Mouse capture: ON (Alt+M to toggle)"
        } else {
            "Mouse capture: OFF — terminal selection active (Alt+M to restore)"
        },
        ToastKind::Info,
    );
    false
}

/// Updates pointer hover coordinates and Theme Picker hover row.
/// Returns `true` when the pointer crossed onto another hit target (every hover visual is a
/// registered target) or another Theme Picker row, so moves within one target skip the redraw.
pub fn handle_move(column: u16, row: u16, ui: &mut UiState) -> bool {
    let prev_hit = ui.hover.pos.and_then(|p| ui.hitmap.hit(p.y, p.x));
    ui.hover.set_coords(column, row);
    let mut changed = prev_hit != ui.hitmap.hit(row, column);
    if matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))) {
        let next_hover = ui.theme_picker_layout.row_at(column, row);
        if ui.theme_picker_hover != next_hover {
            ui.theme_picker_hover = next_hover;
            changed = true;
        }
    }
    changed
}

pub(super) fn handle_drag(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    // 1. Active pane divider drag
    if let Some(div_id) = ui.divider_drag.active_id() {
        match div_id {
            DividerId::Nav => {
                let max_w = (ui.term_width / 2).max(16);
                if let Some(new_w) = ui.divider_drag.update(column, 16, max_w) {
                    ui.nav_width_override = Some(new_w);
                }
            }
            DividerId::List => {
                let max_nav_w = (ui.term_width / 2).max(16);
                let nav_w = if ui.show_nav_rail {
                    ui.nav_width_override
                        .map(|w| w.clamp(16, max_nav_w))
                        .unwrap_or(26)
                } else {
                    0
                };
                let nav_sep = if nav_w > 0 { 1 } else { 0 };
                let max_list_w = ui
                    .term_width
                    .saturating_sub(nav_w + nav_sep + 1 + 28)
                    .max(24);
                if let Some(new_w) = ui.divider_drag.update(column, 24, max_list_w) {
                    ui.list_width_override = Some(new_w);
                }
            }
        }
        return false;
    }

    // 2. Active scrollbar thumb drag
    if let Some(new_offset) = ui.scrollbar_drag.update(row) {
        if let Some(scroll_id) = ui.scrollbar_drag.active_id() {
            apply_scroll_offset(scroll_id, new_offset, app, ui);
        }
        return false;
    }

    // 3. Native file/folder drag-and-drop
    if drag_drop::handle_drag(column, row, app, ui) {
        return false;
    }

    // 4. Universal buffer drag text selection; dragging past the pane edge auto-scrolls it.
    let pos = Position::new(column, row);
    ui.drag_selection
        .on_drag_at(pos, ui.drag_selection_scroll());
    let delta = ui.drag_selection.edge_scroll_delta(row);
    if let Some(pane) = ui.drag_selection.pane().filter(|_| delta != 0) {
        let scroll = Action::MouseScroll {
            delta: delta as i32,
            column: pane.x,
            row: pane.y,
        };
        let _ = try_dispatch(scroll, app, ui);
        ui.drag_selection
            .on_drag_at(pos, ui.drag_selection_scroll());
    }
    false
}

/// Copies the committed drag selection (clipboard + OSC 52 + toast), keeping it highlighted.
pub(super) fn copy_selection(ui: &mut UiState) {
    let Some(text) = ui.drag_selection.selected_text() else {
        return;
    };
    #[cfg(not(test))]
    let _ = crate::ui::app::copy_text_to_clipboard(&text);
    ui.pending_osc52 = Some(encode_osc52_auto(&text));
    let chars = text.chars().count();
    ui.toast(
        format!("Copied selection ({chars} chars)"),
        ToastKind::Success,
    );
}

pub(super) fn handle_up(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    // 1. Finish pane divider drag
    if let Some(div_id) = ui.divider_drag.active_id() {
        if let Some(final_w) = ui.divider_drag.end() {
            match div_id {
                DividerId::Nav => ui.nav_width_override = Some(final_w),
                DividerId::List => ui.list_width_override = Some(final_w),
            }
        }
        return false;
    }

    // 2. Finish scrollbar thumb drag
    if ui.scrollbar_drag.end().is_some() {
        return false;
    }

    // 3. Finish file/folder drag-and-drop
    if let Some(should_quit) = drag_drop::handle_up(column, row, app, ui) {
        return should_quit;
    }

    // 4. Commit drag text selection: stays highlighted until Ctrl+C / y copies or Esc clears.
    let scroll = ui.drag_selection_scroll();
    ui.drag_selection
        .on_up_at(Position::new(column, row), scroll);

    false
}

pub(super) fn handle_click(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    handle_click_at_with_alt(column, row, false, Instant::now(), app, ui)
}

pub(super) fn handle_alt_click(
    column: u16,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    handle_click_at_with_alt(column, row, true, Instant::now(), app, ui)
}

#[cfg(test)]
pub(super) fn handle_click_at(
    column: u16,
    row: u16,
    now: Instant,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    handle_click_at_with_alt(column, row, false, now, app, ui)
}

fn handle_click_at_with_alt(
    column: u16,
    row: u16,
    alt: bool,
    now: Instant,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    // Any fresh click clears stale pending drag selection & item drag
    ui.drag_selection.clear();
    ui.item_drag.cancel();

    let hit = ui.hitmap.hit(row, column);

    if !ui.overlays.is_empty() {
        // Dedicated click handling for ThemePicker using ThemePickerLayout
        if matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))) {
            return handle_theme_picker_click(column, row, app, ui);
        }

        match hit {
            Some(HitTarget::Scrollbar { id, geom }) => {
                handle_scrollbar_click(id, geom, row, app, ui);
                return false;
            }
            Some(HitTarget::OverlayItem { index }) => {
                if let Some(top) = ui.overlays.last_mut() {
                    top.select(index);
                }
                return dispatch(Action::Activate, app, ui);
            }
            Some(HitTarget::Button(ButtonId::ConfirmOk)) => {
                return dispatch(Action::Input('Y'), app, ui);
            }
            Some(HitTarget::Button(ButtonId::ConfirmCancel | ButtonId::OverlayClose))
            | Some(HitTarget::OverlayBackdrop)
            | None => {
                return dispatch(Action::CloseOverlay, app, ui);
            }
            Some(HitTarget::Button(ButtonId::PreviewRenderToggle)) => {
                return dispatch(Action::TogglePreviewRenderMode, app, ui);
            }
            Some(HitTarget::Button(ButtonId::ServeHtml)) => {
                return dispatch(Action::ServeActiveHtml, app, ui);
            }
            Some(HitTarget::Button(ButtonId::ImagePrev)) => {
                return dispatch(Action::CursorLeft, app, ui);
            }
            Some(HitTarget::Button(ButtonId::ImageNext)) => {
                return dispatch(Action::CursorRight, app, ui);
            }
            Some(HitTarget::Button(ButtonId::ImageZoomOut)) => {
                return dispatch(Action::Input('-'), app, ui);
            }
            Some(HitTarget::Button(ButtonId::ImageZoomIn)) => {
                return dispatch(Action::Input('+'), app, ui);
            }
            Some(HitTarget::Button(ButtonId::ImageZoomFit)) => {
                return dispatch(Action::Input('0'), app, ui);
            }
            Some(HitTarget::Button(ButtonId::ImageProtocol)) => {
                return dispatch(Action::Input('p'), app, ui);
            }
            Some(HitTarget::OverlayBody) => {
                if matches!(ui.overlays.last(), Some(Overlay::HtmlPreview(_))) {
                    if let Some(mut top) = ui.overlays.pop() {
                        let outcome = match &mut top {
                            Overlay::HtmlPreview(ov) => ov.handle_click_at(column, row, ui),
                            _ => OverlayOutcome::Handled,
                        };
                        ui.overlays.push(top);
                        if let OverlayOutcome::Dispatch(next) = outcome {
                            return dispatch_workspace(next, app, ui);
                        }
                    }
                }
                return false;
            }
            _ => return false,
        }
    }

    match hit {
        Some(HitTarget::PaneDivider(id)) => {
            let initial_w = match id {
                DividerId::Nav => ui.nav_area.width,
                DividerId::List => ui.list_area.width,
            };
            ui.divider_drag.start(id, column, initial_w);
            return false;
        }
        Some(HitTarget::Scrollbar { id, geom }) => {
            handle_scrollbar_click(id, geom, row, app, ui);
            return false;
        }
        Some(HitTarget::Pane(focus)) => {
            ui.focus = focus;
            let pane = drag_pane_for_focus(focus, ui);
            let scroll = ui.pane_scroll_offset(pane);
            ui.drag_selection
                .on_down_at(pane, Position::new(column, row), scroll);
        }
        Some(HitTarget::NavRow(idx)) => {
            ui.focus = Focus::Nav;
            ui.nav_selected = idx;
            ui.nav_follow_selected = true;
            navigation::activate_nav_row(idx, app, ui);
        }
        Some(HitTarget::ListItem(idx)) => {
            let pos = Position::new(column, row);
            let click_kind = ui.clicks.record_at(pos, now);
            let already_sel = ui.list_selected == Some(idx);
            ui.focus = Focus::List;
            navigation::select_list_index(idx, app, ui);
            if click_kind.is_double() && already_sel {
                return dispatch(Action::Activate, app, ui);
            }
            if alt || !drag_drop::arm_list_item_drag(idx, pos, app, ui) {
                let pane = drag_pane_for_focus(Focus::List, ui);
                let scroll = ui.pane_scroll_offset(pane);
                ui.drag_selection.on_down_at(pane, pos, scroll);
            }
        }
        Some(HitTarget::BreadcrumbUp) => {
            return dispatch(Action::NavigateUp, app, ui);
        }
        Some(HitTarget::BreadcrumbSegment(seg)) => {
            if seg < app.folder_stack.len() {
                app.folder_stack.truncate(seg);
                if app.folder_stack.is_empty() {
                    if let Some(origin) = app.origin_source.take() {
                        app.active_source = origin;
                    }
                }
                app.navigate_to_active_folder(ui);
            }
        }
        Some(HitTarget::PreviewImageChip) => {
            return dispatch(Action::OpenImagePreview, app, ui);
        }
        Some(HitTarget::WebLinkUrl) => {
            return dispatch(Action::OpenActiveWebUrl, app, ui);
        }
        Some(HitTarget::Button(btn)) => match btn {
            ButtonId::Search => return dispatch(Action::OpenSearch, app, ui),
            ButtonId::CommandPalette => {
                return dispatch(Action::OpenOverlay(OverlayKind::CommandPalette), app, ui)
            }
            ButtonId::DensityToggle => return dispatch(Action::ToggleDensity, app, ui),
            ButtonId::SortToggle => return dispatch(Action::CycleSortMode, app, ui),
            ButtonId::Help => return dispatch(Action::OpenOverlay(OverlayKind::Help), app, ui),
            ButtonId::Settings => {
                return dispatch(Action::OpenOverlay(OverlayKind::Settings), app, ui)
            }
            ButtonId::Refresh => return dispatch(Action::RefreshAll, app, ui),
            ButtonId::UploadFile => return dispatch(Action::OpenFilePicker, app, ui),
            ButtonId::NewFolder => return dispatch(Action::OpenNewFolder, app, ui),
            ButtonId::DownloadItem => return dispatch(Action::DownloadSelected, app, ui),
            ButtonId::ShareItem => return dispatch(Action::CreateAndCopyShareLink, app, ui),
            ButtonId::RenameItem => return dispatch(Action::OpenRenameItem, app, ui),
            ButtonId::DeleteItem => return dispatch(Action::ConfirmDeleteSelected, app, ui),
            ButtonId::ImagePreview => return dispatch(Action::OpenImagePreview, app, ui),
            ButtonId::HtmlPreview => return dispatch(Action::OpenHtmlPreview, app, ui),
            ButtonId::ServeHtml => return dispatch(Action::ServeActiveHtml, app, ui),
            ButtonId::PreviewRenderToggle => {
                return dispatch(Action::TogglePreviewRenderMode, app, ui)
            }
            ButtonId::LinksModal => return dispatch(Action::OpenLinkExtractor, app, ui),
            ButtonId::OpenInBrowser => return dispatch(Action::OpenActiveWebUrl, app, ui),
            ButtonId::NarrowSidebar => {
                return dispatch(Action::SelectNarrowPane(NarrowPane::Sidebar), app, ui)
            }
            ButtonId::NarrowFiles => {
                return dispatch(Action::SelectNarrowPane(NarrowPane::Files), app, ui)
            }
            ButtonId::NarrowInspector => {
                return dispatch(Action::SelectNarrowPane(NarrowPane::Inspector), app, ui)
            }
            ButtonId::ZoomToggle => return dispatch(Action::ToggleZoom, app, ui),
            ButtonId::ConfirmOk
            | ButtonId::ConfirmCancel
            | ButtonId::OverlayClose
            | ButtonId::ImagePrev
            | ButtonId::ImageNext
            | ButtonId::ImageZoomOut
            | ButtonId::ImageZoomIn
            | ButtonId::ImageZoomFit
            | ButtonId::ImageProtocol => {}
        },
        _ => {}
    }

    false
}

fn handle_theme_picker_click(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    let layout = ui.theme_picker_layout.clone();

    if !layout.is_in_modal(column, row) {
        let original_tokens = match ui.pop_overlay() {
            Some(Overlay::ThemePicker(picker)) => {
                picker.original_entry().map(|e| Box::new(e.tokens.clone()))
            }
            _ => None,
        };
        return dispatch_workspace(Action::RevertThemePreview { original_tokens }, app, ui);
    }

    if layout.is_in_filter(column, row) {
        if let Some(Overlay::ThemePicker(picker)) = ui.overlays.last_mut() {
            picker.filter_active = true;
        }
        return false;
    }

    if let Some(idx) = layout.row_at(column, row) {
        let next_action = if let Some(Overlay::ThemePicker(picker)) = ui.overlays.last_mut() {
            if picker.selected == idx {
                picker.confirm().map(|entry| {
                    (
                        true,
                        Action::ApplyTheme {
                            id: entry.id.clone(),
                            label: entry.label.clone(),
                            tokens: Box::new(entry.tokens.clone()),
                        },
                    )
                })
            } else {
                picker
                    .select_filtered(idx)
                    .map(|entry| (false, Action::PreviewTheme(Box::new(entry.tokens.clone()))))
            }
        } else {
            None
        };

        if let Some((close, act)) = next_action {
            if close {
                let _ = ui.pop_overlay();
            }
            return dispatch_workspace(act, app, ui);
        }
    }

    false
}

fn drag_pane_for_focus(focus: Focus, ui: &UiState) -> Rect {
    match focus {
        Focus::Inspector => {
            if ui.inspector_body_area.width > 0 && ui.inspector_body_area.height > 0 {
                ui.inspector_body_area
            } else {
                ui.inspector_scroll.area
            }
        }
        Focus::List => {
            if ui.list_body_area.width > 0 && ui.list_body_area.height > 0 {
                ui.list_body_area
            } else {
                ui.list_area
            }
        }
        Focus::Nav => ui.nav_body_area(),
        Focus::Overlay => Rect::default(),
    }
}

fn handle_scrollbar_click(
    id: ScrollId,
    geom: bitefoundry_tui_mouse::ScrollbarGeom,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) {
    if let Some(next) = ui.scrollbar_drag.handle_click(id, geom, row) {
        apply_scroll_offset(id, next, app, ui);
    }
}

fn apply_scroll_offset(id: ScrollId, offset: usize, app: &mut AppState, ui: &mut UiState) {
    match id {
        ScrollId::Inspector => {
            let vh = inspector_body_height(ui.inspector_scroll.area);
            let max_off = ui.inspector_scroll.total_lines.saturating_sub(vh);
            ui.inspector_scroll.offset = offset.min(max_off);
        }
        ScrollId::List => {
            let total = app.current_items.len();
            if total == 0 {
                return;
            }
            let visible = list_visible_items(ui.list_area, ui.density);
            let max_off = total.saturating_sub(visible);
            let clamped = offset.min(max_off);
            ui.list_scroll = clamped;
            let target_idx = if clamped == 0 {
                0
            } else {
                clamped
                    .saturating_add(visible.saturating_sub(1))
                    .min(total - 1)
            };
            ui.focus = Focus::List;
            navigation::select_list_index(target_idx, app, ui);
        }
        ScrollId::ImagePreview => {
            if let Some(Overlay::ImagePreview(ov)) = ui.overlays.last_mut() {
                ov.scroll_y = offset.min(u16::MAX as usize) as u16;
            }
        }
        ScrollId::Help => {
            if let Some(Overlay::Help(help)) = ui.overlays.last_mut() {
                help.scroll_y = (offset.min(u16::MAX as usize) as u16).min(help.max_scroll_y);
            }
        }
    }
}
