//! Top-level responsive layout computation and ratatui frame rendering pipeline.

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::Span,
    widgets::Paragraph,
    Frame,
};
use unicode_width::UnicodeWidthStr;

use super::{
    app::{AppState, Focus, NarrowPane, UiState},
    chrome::truncate_width,
    drive_view,
    hitmap::{ButtonId, DividerId, HitMap, HitTarget},
    nav_pane,
    toast::ToastKind,
};

/// 3-tier responsive terminal width modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    /// >= 120 columns: Left Nav + Middle File List + Right Inspector Pane.
    Wide,
    /// 80..=119 columns: Left Nav + stacked File List (45%) / Inspector (55%).
    Medium,
    /// < 80 columns: Compact top switcher + single active pane (`NarrowPane`).
    Narrow,
}

pub fn layout_mode(width: u16) -> LayoutMode {
    if width >= 120 {
        LayoutMode::Wide
    } else if width >= 80 {
        LayoutMode::Medium
    } else {
        LayoutMode::Narrow
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayoutPlan {
    pub mode: Option<LayoutMode>,
    pub compact_bar: Option<Rect>,
    pub nav: Option<Rect>,
    pub nav_divider: Option<Rect>,
    pub list: Option<Rect>,
    pub list_divider: Option<Rect>,
    pub inspector: Option<Rect>,
    pub status: Rect,
}

pub fn compute_layout(area: Rect, show_nav_rail: bool, narrow_pane: NarrowPane) -> LayoutPlan {
    compute_layout_with_widths(area, show_nav_rail, narrow_pane, None, None)
}

pub fn compute_layout_with_zoom(
    area: Rect,
    show_nav_rail: bool,
    narrow_pane: NarrowPane,
    nav_width_override: Option<u16>,
    list_width_override: Option<u16>,
    zoomed_pane: Option<Focus>,
) -> LayoutPlan {
    let Some(zoom_target) = zoomed_pane else {
        return compute_layout_with_widths(
            area,
            show_nav_rail,
            narrow_pane,
            nav_width_override,
            list_width_override,
        );
    };
    if area.width < 10 || area.height < 4 {
        return LayoutPlan {
            status: Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
            ..Default::default()
        };
    }

    let mode = layout_mode(area.width);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let body = rows[0];
    let status = rows[1];

    let zoom_inspector = zoom_target == Focus::Inspector;
    LayoutPlan {
        mode: Some(mode),
        compact_bar: None,
        nav: None,
        nav_divider: None,
        list: (!zoom_inspector).then_some(body),
        list_divider: None,
        inspector: zoom_inspector.then_some(body),
        status,
    }
}

pub fn compute_layout_with_widths(
    area: Rect,
    show_nav_rail: bool,
    narrow_pane: NarrowPane,
    nav_width_override: Option<u16>,
    list_width_override: Option<u16>,
) -> LayoutPlan {
    if area.width < 10 || area.height < 4 {
        return LayoutPlan {
            status: Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
            ..Default::default()
        };
    }

    let mode = layout_mode(area.width);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let body = rows[0];
    let status = rows[1];

    match mode {
        LayoutMode::Wide => {
            let max_nav_w = (area.width / 2).max(16);
            let nav_w = if show_nav_rail {
                nav_width_override
                    .map(|w| w.clamp(16, max_nav_w))
                    .unwrap_or(26)
            } else {
                0
            };
            let nav_sep = if nav_w > 0 { 1 } else { 0 };
            let remaining = area.width.saturating_sub(nav_w + nav_sep);
            let default_list_w = remaining.saturating_sub(36).clamp(32, 54);
            let max_list_w = remaining.saturating_sub(1 + 28).max(24);
            let list_w = list_width_override
                .map(|w| w.clamp(24, max_list_w))
                .unwrap_or(default_list_w);

            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(nav_w),
                    Constraint::Length(nav_sep),
                    Constraint::Length(list_w),
                    Constraint::Length(1),
                    Constraint::Min(28),
                ])
                .split(body);

            LayoutPlan {
                mode: Some(mode),
                compact_bar: None,
                nav: (nav_w > 0).then_some(cols[0]),
                nav_divider: (nav_sep > 0).then_some(cols[1]),
                list: Some(cols[2]),
                list_divider: Some(cols[3]),
                inspector: Some(cols[4]),
                status,
            }
        }
        LayoutMode::Medium => {
            let max_nav_w = (area.width / 2).max(16);
            let nav_w = if show_nav_rail {
                nav_width_override
                    .map(|w| w.clamp(16, max_nav_w))
                    .unwrap_or(22)
            } else {
                0
            };
            let nav_sep = if nav_w > 0 { 1 } else { 0 };
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(nav_w),
                    Constraint::Length(nav_sep),
                    Constraint::Min(30),
                ])
                .split(body);

            let right = cols[2];
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Percentage(45),
                    Constraint::Length(1),
                    Constraint::Min(4),
                ])
                .split(right);

            LayoutPlan {
                mode: Some(mode),
                compact_bar: None,
                nav: (nav_w > 0).then_some(cols[0]),
                nav_divider: (nav_sep > 0).then_some(cols[1]),
                list: Some(split[0]),
                list_divider: None,
                inspector: Some(split[2]),
                status,
            }
        }
        LayoutMode::Narrow => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(3)])
                .split(body);
            let compact_bar = Some(split[0]);
            let content = split[1];

            match narrow_pane {
                NarrowPane::Sidebar => LayoutPlan {
                    mode: Some(mode),
                    compact_bar,
                    nav: Some(content),
                    nav_divider: None,
                    list: None,
                    list_divider: None,
                    inspector: None,
                    status,
                },
                NarrowPane::Files => LayoutPlan {
                    mode: Some(mode),
                    compact_bar,
                    nav: None,
                    nav_divider: None,
                    list: Some(content),
                    list_divider: None,
                    inspector: None,
                    status,
                },
                NarrowPane::Inspector => LayoutPlan {
                    mode: Some(mode),
                    compact_bar,
                    nav: None,
                    nav_divider: None,
                    list: None,
                    list_divider: None,
                    inspector: Some(content),
                    status,
                },
            }
        }
    }
}

pub fn draw(frame: &mut Frame, app: &mut AppState, ui: &mut UiState) -> Option<(u16, u16)> {
    let area = frame.area();
    ui.term_width = area.width;
    ui.term_height = area.height;
    ui.pending_pixel_graphics.clear();

    let base_bg = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default()
            .bg(ui.theme.bg_canvas)
            .fg(ui.theme.fg_primary)
    };
    frame.render_widget(Paragraph::new("").style(base_bg), area);

    let plan = compute_layout_with_zoom(
        area,
        ui.show_nav_rail,
        ui.narrow_pane,
        ui.nav_width_override,
        ui.list_width_override,
        ui.zoomed_pane,
    );
    ui.nav_area = plan.nav.unwrap_or_default();
    ui.list_area = Rect::default();
    ui.inspector_scroll.area = Rect::default();
    ui.list_body_area = Rect::default();
    ui.inspector_body_area = Rect::default();

    let mut hitmap = HitMap::default();

    if let Some(bar_area) = plan.compact_bar {
        draw_compact_bar(frame, bar_area, ui, &mut hitmap);
    }

    if let Some(nav_area) = plan.nav {
        nav_pane::draw(frame, nav_area, app, ui, &mut hitmap);
    }

    if let Some(list_area) = plan.list {
        drive_view::draw_list(frame, list_area, app, ui, &mut hitmap);
    }

    if let Some(insp_area) = plan.inspector {
        drive_view::draw_inspector(frame, insp_area, app, ui, &mut hitmap);
    }

    if let Some(div) = plan.nav_divider {
        register_and_draw_divider(frame, div, DividerId::Nav, ui, &mut hitmap);
    }
    if let Some(div) = plan.list_divider {
        register_and_draw_divider(frame, div, DividerId::List, ui, &mut hitmap);
    }
    if let Some(list_area) = plan.list {
        drive_view::register_list_scrollbar(frame, list_area, app, ui, &mut hitmap);
    }

    draw_status_bar(frame, plan.status, app, ui, &mut hitmap);
    draw_toasts(frame, area, ui);

    // Docked `which-key` leader popup when awaiting follow-up chord (`g`, `y`).
    if ui.overlays.is_empty() {
        if let Some(leader) = ui.leader {
            let scope = super::action::SharePointActionScope::from_focus(ui.focus);
            let title = super::action::leader_title(leader.leader);
            let popup_area = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
            let _ = bitefoundry_tui_chrome::render_which_key_for_leader(
                frame.buffer_mut(),
                popup_area,
                &super::action::SHAREPOINT_ACTIONS,
                leader.leader,
                scope,
                title,
                &ui.theme.styles,
            );
        }
    }

    // Active drag-and-drop drop indicator & floating ghost (after workspace panes, BEFORE modals).
    if ui.item_drag.is_active() {
        let (accent_style, ghost_style, invalid_style) = if ui.theme.no_color {
            (
                Style::default().add_modifier(Modifier::REVERSED),
                Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD),
                Style::default().add_modifier(Modifier::REVERSED | Modifier::DIM),
            )
        } else {
            (
                Style::default()
                    .bg(ui.theme.bg_selected)
                    .fg(ui.theme.accent)
                    .add_modifier(Modifier::BOLD),
                Style::default()
                    .bg(ui.theme.accent)
                    .fg(ui.theme.bg_canvas)
                    .add_modifier(Modifier::BOLD),
                Style::default()
                    .bg(ui.theme.bg_elevated)
                    .fg(ui.theme.error)
                    .add_modifier(Modifier::BOLD),
            )
        };
        bitefoundry_tui_mouse::render_drag_drop_overlay(
            frame.buffer_mut(),
            &ui.item_drag,
            accent_style,
            ghost_style,
            invalid_style,
        );
    }

    let mut cursor_pos = None;
    let mut overlays = std::mem::take(&mut ui.overlays);
    let overlay_count = overlays.len();
    for (idx, overlay) in overlays.iter_mut().enumerate() {
        if idx + 1 == overlay_count {
            hitmap.clear();
            hitmap.add(area, HitTarget::OverlayBackdrop);
            let needs_scrim = !matches!(
                overlay,
                super::overlays::Overlay::ContextMenu(_)
                    | super::overlays::Overlay::ThemePicker(_)
                    | super::overlays::Overlay::Confirm(_)
                    | super::overlays::Overlay::HtmlPreview(_)
                    | super::overlays::Overlay::ImagePreview(_)
            );
            if needs_scrim {
                bitefoundry_tui_chrome::apply_backdrop_scrim(
                    frame.buffer_mut(),
                    area,
                    ui.theme.tokens(),
                );
            }
        }
        if let Some(pos) = overlay.draw(frame, area, app, ui, &mut hitmap) {
            cursor_pos = Some(pos);
        }
    }
    ui.overlays = overlays;
    ui.hitmap = hitmap;

    let sel_scroll = ui.drag_selection_scroll();
    ui.drag_selection
        .record_and_highlight(frame.buffer_mut(), sel_scroll, Style::default());

    cursor_pos
}

fn register_and_draw_divider(
    frame: &mut Frame,
    div: Rect,
    id: DividerId,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    if div.width == 0 || div.height == 0 {
        return;
    }
    let hit = bitefoundry_tui_mouse::divider_hit_rect(div.x, div.y, div.height, 1);
    hitmap.add(hit, HitTarget::PaneDivider(id));
    if ui.divider_drag.active_id() == Some(id) || ui.hover.is_hovered(hit) {
        let style = if ui.theme.no_color {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(ui.theme.accent).bg(ui.theme.bg_canvas)
        };
        let buf = frame.buffer_mut();
        let glyph = if ui.icons.is_ascii() { "|" } else { "│" };
        for y in div.top()..div.bottom() {
            if let Some(cell) = buf.cell_mut((div.x, y)) {
                cell.set_symbol(glyph);
                cell.set_style(style);
            }
        }
    }
}

fn draw_compact_bar(frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
    let bar_bg = ui.theme.bar_surface_bg();
    let tonal = ui.theme.supports_tonal_surfaces() && !ui.icons.is_ascii();
    let bar_style = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default().bg(bar_bg).fg(ui.theme.fg_secondary)
    };
    frame.render_widget(Paragraph::new("").style(bar_style), area);
    let pills = if tonal {
        [
            (NarrowPane::Sidebar, " 1 Tree ", ButtonId::NarrowSidebar),
            (NarrowPane::Files, " 2 Files ", ButtonId::NarrowFiles),
            (NarrowPane::Inspector, " 3 Info ", ButtonId::NarrowInspector),
        ]
    } else {
        [
            (NarrowPane::Sidebar, " [1] Tree ", ButtonId::NarrowSidebar),
            (NarrowPane::Files, " [2] Files ", ButtonId::NarrowFiles),
            (
                NarrowPane::Inspector,
                " [3] Info ",
                ButtonId::NarrowInspector,
            ),
        ]
    };
    let mut x = area.x;
    for (pane, label, btn) in pills {
        let style = if ui.narrow_pane == pane {
            ui.theme.selection()
        } else {
            bar_style
        };
        let w = label.len() as u16;
        if x + w <= area.right() {
            frame.render_widget(
                Paragraph::new(Span::styled(label, style)),
                Rect::new(x, area.y, w, 1),
            );
            hitmap.add_line(x, area.y, w, HitTarget::Button(btn));
        }
        x = x.saturating_add(w + 1);
    }
}

fn draw_status_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let bar_bg = theme.bar_surface_bg();
    let tonal = theme.supports_tonal_surfaces() && !ui.icons.is_ascii();
    let bg = if theme.no_color {
        Style::default()
    } else {
        Style::default().bg(bar_bg).fg(theme.fg_secondary)
    };
    let spinner = if app.sync_busy || !ui.tasks.is_empty() {
        let ch = ui.icons.spinner_frame(ui.spinner_tick);
        format!("{ch} ")
    } else {
        String::new()
    };

    let mut pills: Vec<(&str, ButtonId)> = if tonal {
        vec![
            (" / Search ", ButtonId::Search),
            (" Ctrl+P Palette ", ButtonId::CommandPalette),
            (" Ctrl+F Upload ", ButtonId::UploadFile),
            (" Ctrl+R Sync ", ButtonId::Refresh),
            (" , Prefs ", ButtonId::Settings),
            (" ? Help ", ButtonId::Help),
        ]
    } else {
        vec![
            ("[/ Search]", ButtonId::Search),
            ("[Ctrl+P Palette]", ButtonId::CommandPalette),
            ("[Ctrl+F Upload]", ButtonId::UploadFile),
            ("[Ctrl+R Sync]", ButtonId::Refresh),
            ("[, Prefs]", ButtonId::Settings),
            ("[? Help]", ButtonId::Help),
        ]
    };
    if ui.zoomed_pane.is_some() {
        pills.push((
            if tonal { " z Unzoom " } else { "[z] Unzoom" },
            ButtonId::ZoomToggle,
        ));
    }

    let sep = if ui.icons.is_ascii() { " | " } else { " · " };
    let left_prefix = if ui.zoomed_pane.is_some() {
        format!(
            " {}{sep}[{} ZOOM]{sep}{}{}  ",
            app.persona.display_name(),
            ui.icons.zoom,
            spinner,
            app.sync_summary
        )
    } else {
        format!(
            " {}{sep}{}{}  ",
            app.persona.display_name(),
            spinner,
            app.sync_summary
        )
    };

    let mut chosen: Vec<(&str, ButtonId, u16)> = Vec::new();
    let mut right_w: u16 = 0;
    const PILL_GAP: u16 = 1;
    for (label, btn) in pills.iter().rev() {
        let w = label.width() as u16;
        if area.width > right_w + w + PILL_GAP + 12 {
            chosen.push((*label, *btn, w));
            right_w = right_w.saturating_add(w + PILL_GAP);
        }
    }
    chosen.reverse();

    let left_budget = (area.width as usize).saturating_sub(right_w as usize + 1);
    let left_trunc = truncate_width(&left_prefix, left_budget);
    let left_w = left_trunc.width();
    let pad = (area.width as usize)
        .saturating_sub(left_w)
        .saturating_sub(right_w as usize);

    let mut spans = vec![
        Span::styled(left_trunc, bg),
        Span::styled(" ".repeat(pad), bg),
    ];
    let mut pill_x = area.x + area.width.saturating_sub(right_w);
    let pill_style = if tonal {
        theme.surface_pill_label_style(false)
    } else {
        bg
    };
    for (label, btn, w) in &chosen {
        spans.push(Span::styled((*label).to_string(), pill_style));
        hitmap.add_line(pill_x, area.y, *w, HitTarget::Button(*btn));
        pill_x = pill_x.saturating_add(*w);
        spans.push(Span::styled(" ", bg));
        pill_x = pill_x.saturating_add(1);
    }

    frame.render_widget(
        Paragraph::new(ratatui::text::Line::from(spans)).style(bg),
        area,
    );
}

fn draw_toasts(frame: &mut Frame, area: Rect, ui: &UiState) {
    let Some(toast) = ui.toasts.latest() else {
        return;
    };
    let theme = &ui.theme;
    let color = match toast.level {
        ToastKind::Info => theme.accent,
        ToastKind::Success => theme.success,
        ToastKind::Warning => theme.warning,
        ToastKind::Error => theme.error,
    };
    let text = format!(" {} ", toast.message);
    let w = (text.width() as u16 + 2).min(area.width.saturating_sub(2));
    let rect = Rect::new(
        area.right().saturating_sub(w + 1),
        area.bottom().saturating_sub(3),
        w,
        1,
    );
    bitefoundry_tui_chrome::clear_box_area(frame.buffer_mut(), rect);
    let elev_bg = theme.elevated_surface_bg();
    let style = if theme.no_color {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default().bg(elev_bg).fg(color)
    };
    frame.render_widget(
        Paragraph::new(Span::styled(truncate_width(&text, w as usize), style)),
        rect,
    );
}
