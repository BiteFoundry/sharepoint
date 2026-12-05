use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};

use super::{list_visible_items, render_hover_scrollbar};
use crate::{
    config::DensityMode,
    models::{format_human_size, DriveItem, VirtualListAvailability},
    ui::{
        app::{AppState, Focus, UiState},
        chrome::truncate_width,
        hitmap::{ButtonId, HitMap, HitTarget, ScrollId},
    },
};

pub fn draw_list(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &mut UiState,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    ui.list_area = area;
    hitmap.add(area, HitTarget::Pane(Focus::List));

    draw_list_header(frame, area, app, ui, hitmap);

    let list_start_y = if area.height >= 4 {
        draw_list_toolbar(frame, area, ui, hitmap);
        area.y + 2
    } else {
        area.y + 1
    };

    let list_h = area.bottom().saturating_sub(list_start_y) as usize;
    if list_h == 0 {
        return;
    }
    let body_area = Rect::new(area.x, list_start_y, area.width, list_h as u16);
    ui.list_body_area = body_area;

    let items = app.sorted_visible_items();
    let visible = list_visible_items(area, ui.density);
    ui.list_scroll = if ui.list_follow_selected {
        bitefoundry_tui_chrome::selection_offset(
            ui.list_selected.unwrap_or(0),
            items.len(),
            visible,
            ui.list_scroll,
        )
    } else {
        ui.list_scroll.min(items.len().saturating_sub(visible))
    };
    if items.is_empty() {
        draw_empty_list_state(frame, body_area, app, ui);
        return;
    }

    draw_list_rows(frame, area, list_start_y, &items, ui, hitmap);
}

fn draw_list_header(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let focused = ui.focus == Focus::List;

    // Row 0: Breadcrumb bar + clickable right-side pills ([Sort], [Density], [↻])
    let breadcrumb = app.breadcrumb_label();
    let sort_label = format!("[Sort: {}]", app.sort_mode.label());
    let density_label = match ui.density {
        DensityMode::Cozy => "[Cozy]",
        DensityMode::Compact => "[Comp]",
    };
    let refresh_label = if ui.icons.is_ascii() { "[R]" } else { "[↻]" };
    let header_bg = if theme.no_color {
        Style::default()
    } else {
        Style::default().bg(theme.bg_header)
    };

    let refresh_w = unicode_width::UnicodeWidthStr::width(refresh_label) as u16;
    let density_w = unicode_width::UnicodeWidthStr::width(density_label) as u16;
    let sort_w = unicode_width::UnicodeWidthStr::width(sort_label.as_str()) as u16;
    let show_refresh = area.width > sort_w + density_w + refresh_w + 10;
    let show_density = area.width > sort_w + density_w + 8;
    let pills_total = sort_w
        + if show_density { density_w + 1 } else { 0 }
        + if show_refresh { refresh_w + 1 } else { 0 }
        + 1;
    let bc_budget = (area.width as usize).saturating_sub(pills_total as usize + 2);
    // A truncated folder says so in the header. The note shares the breadcrumb budget, so
    // the pills stay where they are; the path gives way before the note does.
    let hint = truncation_hint_for_budget(app, &breadcrumb, bc_budget);
    let hint_w = unicode_width::UnicodeWidthStr::width(hint.as_str());
    let bc_truncated = truncate_width(&breadcrumb, bc_budget.saturating_sub(hint_w));
    let bc_rendered_w = unicode_width::UnicodeWidthStr::width(bc_truncated.as_str()) as u16;
    let bc_text = format!(" {bc_truncated}");
    let bc_w = (unicode_width::UnicodeWidthStr::width(bc_text.as_str()) + hint_w) as u16;
    let pad = area.width.saturating_sub(bc_w + pills_total) as usize;

    let mut header_spans = vec![
        Span::styled(bc_text, theme.title(focused)),
        Span::styled(hint, theme.muted_style()),
        Span::styled(" ".repeat(pad), header_bg),
        Span::styled(sort_label, theme.muted_style()),
    ];
    if show_density {
        header_spans.push(Span::styled(" ", header_bg));
        header_spans.push(Span::styled(density_label, theme.muted_style()));
    }
    if show_refresh {
        header_spans.push(Span::styled(" ", header_bg));
        header_spans.push(Span::styled(refresh_label, theme.muted_style()));
    }
    header_spans.push(Span::styled(" ", header_bg));
    frame.render_widget(
        Paragraph::new(Line::from(header_spans)).style(header_bg),
        Rect::new(area.x, area.y, area.width, 1),
    );

    let bc_end_x = area
        .x
        .saturating_add(1)
        .saturating_add(bc_rendered_w)
        .min(area.right());
    if !app.folder_stack.is_empty() {
        hitmap.add_line(
            area.x,
            area.y,
            bc_end_x.saturating_sub(area.x),
            HitTarget::BreadcrumbUp,
        );
    }
    let root_label = app.breadcrumb_root_label();
    let mut seg_x = area.x.saturating_add(1);
    let root_w = unicode_width::UnicodeWidthStr::width(root_label.as_str()) as u16;
    let clipped_root_w = root_w.min(bc_end_x.saturating_sub(seg_x));
    if clipped_root_w > 0 {
        hitmap.add_line(
            seg_x,
            area.y,
            clipped_root_w,
            HitTarget::BreadcrumbSegment(0),
        );
    }
    seg_x = seg_x.saturating_add(root_w);
    for (idx, (_, folder_name)) in app.folder_stack.iter().enumerate() {
        seg_x = seg_x.saturating_add(3); // " > "
        if seg_x >= bc_end_x {
            break;
        }
        let seg_w = unicode_width::UnicodeWidthStr::width(folder_name.as_str()) as u16;
        let clipped_w = seg_w.min(bc_end_x.saturating_sub(seg_x));
        if clipped_w > 0 {
            hitmap.add_line(
                seg_x,
                area.y,
                clipped_w,
                HitTarget::BreadcrumbSegment(idx + 1),
            );
        }
        seg_x = seg_x.saturating_add(seg_w);
    }

    let mut pill_x = area.x + area.width.saturating_sub(pills_total);
    hitmap.add_line(
        pill_x,
        area.y,
        sort_w,
        HitTarget::Button(ButtonId::SortToggle),
    );
    pill_x = pill_x.saturating_add(sort_w + 1);
    if show_density {
        hitmap.add_line(
            pill_x,
            area.y,
            density_w,
            HitTarget::Button(ButtonId::DensityToggle),
        );
        pill_x = pill_x.saturating_add(density_w + 1);
    }
    if show_refresh {
        hitmap.add_line(
            pill_x,
            area.y,
            refresh_w,
            HitTarget::Button(ButtonId::Refresh),
        );
    }
}

fn draw_list_toolbar(frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
    let theme = &ui.theme;
    let toolbar_pills: [(&str, ButtonId); 6] = [
        ("[n] New", ButtonId::NewFolder),
        ("[Ctrl+F] Up", ButtonId::UploadFile),
        ("[d] DL", ButtonId::DownloadItem),
        ("[s] Share", ButtonId::ShareItem),
        ("[r] Ren", ButtonId::RenameItem),
        ("[x] Del", ButtonId::DeleteItem),
    ];
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut cur_x = area.x.saturating_add(1);
    for (idx, (label, btn)) in toolbar_pills.iter().enumerate() {
        let w = unicode_width::UnicodeWidthStr::width(*label) as u16;
        let sep_w: u16 = if idx > 0 { 1 } else { 0 };
        if cur_x + sep_w + w > area.right() {
            break;
        }
        if sep_w > 0 {
            spans.push(Span::raw(" "));
            cur_x = cur_x.saturating_add(1);
        }
        spans.push(Span::styled((*label).to_string(), theme.muted_style()));
        hitmap.add_line(cur_x, area.y + 1, w, HitTarget::Button(*btn));
        cur_x = cur_x.saturating_add(w);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(area.x, area.y + 1, area.width, 1),
    );
}

fn draw_empty_list_state(frame: &mut Frame, body_area: Rect, app: &AppState, ui: &UiState) {
    let theme = &ui.theme;
    if app.loading_folder {
        frame.render_widget(
            Paragraph::new(Span::styled(" Loading items...", theme.muted_style()))
                .wrap(Wrap { trim: false }),
            body_area,
        );
        return;
    }
    if let Some((kind, status_opt)) = app.virtual_list_status_for_active() {
        let mut lines: Vec<Line<'static>> = Vec::new();
        match status_opt {
            Some(status) => match &status.availability {
                VirtualListAvailability::Unavailable { reason } => {
                    lines.push(Line::from(Span::styled(
                        format!(" {} unavailable: {}", kind.label(), reason),
                        Style::default().fg(theme.warning),
                    )));
                    lines.push(Line::from(Span::styled(
                        format!(" Last checked: {}", status.last_checked_at),
                        theme.muted_style(),
                    )));
                    lines.push(Line::from(Span::styled(
                        " Press Tab to switch to My Files or any SharePoint library.",
                        theme.muted_style(),
                    )));
                }
                VirtualListAvailability::Available => {
                    lines.push(Line::from(Span::styled(
                        format!(" (No {} items returned)", kind.label()),
                        theme.muted_style(),
                    )));
                    lines.push(Line::from(Span::styled(
                        format!(" Last checked: {}", status.last_checked_at),
                        theme.muted_style(),
                    )));
                    lines.push(Line::from(Span::styled(
                        " Press Tab to browse My Files or SharePoint libraries.",
                        theme.muted_style(),
                    )));
                }
            },
            None => {
                lines.push(Line::from(Span::styled(
                    format!(
                        " (No {} items — press Tab to switch to My Files or a SharePoint library)",
                        kind.label()
                    ),
                    theme.muted_style(),
                )));
            }
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body_area);
        return;
    }
    frame.render_widget(
        Paragraph::new(Span::styled(
            " (Empty folder — press Ctrl+F to upload or n to create a folder)",
            theme.muted_style(),
        ))
        .wrap(Wrap { trim: false }),
        body_area,
    );
}

fn draw_list_rows(
    frame: &mut Frame,
    area: Rect,
    list_start_y: u16,
    items: &[&DriveItem],
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let focused = ui.focus == Focus::List;
    let selected = ui
        .list_selected
        .unwrap_or(0)
        .min(items.len().saturating_sub(1));
    let row_height: usize = if ui.density == DensityMode::Cozy {
        2
    } else {
        1
    };
    let visible_items = list_visible_items(area, ui.density);
    for (vis_idx, (idx, item)) in items
        .iter()
        .enumerate()
        .skip(ui.list_scroll)
        .take(visible_items)
        .enumerate()
    {
        let y = list_start_y + (vis_idx * row_height) as u16;
        if y >= area.bottom() {
            break;
        }
        let is_sel = idx == selected;
        let row_style = if is_sel && focused {
            theme.selection()
        } else if is_sel {
            if theme.no_color {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default().bg(theme.bg_selected).fg(theme.fg_primary)
            }
        } else {
            Style::default().fg(theme.fg_primary)
        };

        let badge_style = if is_sel && focused {
            row_style
        } else if item.is_folder {
            theme.accent_style().add_modifier(Modifier::BOLD)
        } else if item.is_image() {
            Style::default().fg(theme.success)
        } else {
            theme.muted_style()
        };
        let meta_style = if is_sel && focused {
            row_style
        } else {
            theme.muted_style()
        };

        let line1 = build_file_row_line(
            item,
            area.width as usize,
            row_style,
            badge_style,
            meta_style,
        );
        frame.render_widget(Paragraph::new(line1), Rect::new(area.x, y, area.width, 1));

        if row_height == 2 && y + 1 < area.bottom() {
            let author = item
                .last_modified_by
                .as_deref()
                .or(item.created_by.as_deref())
                .unwrap_or("");
            let sub_text = if !author.is_empty() {
                format!("        {} · {}", item.display_path(), author)
            } else {
                format!("        {}", item.display_path())
            };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    truncate_width(&sub_text, area.width as usize),
                    if is_sel && focused {
                        row_style
                    } else {
                        theme.muted_style()
                    },
                )),
                Rect::new(area.x, y + 1, area.width, 1),
            );
        }

        hitmap.add(
            Rect::new(area.x, y, area.width, row_height as u16),
            HitTarget::ListItem(idx),
        );
    }
}

/// Registers the clickable/draggable file-list scrollbar track (and draws a subtle visual
/// indicator while hovered or actively dragged so idle frames keep snapshots byte-identical).
pub fn register_list_scrollbar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let body = ui.list_body_area;
    if body.width <= 2 || body.height == 0 {
        return;
    }
    let total = app.current_items.len();
    let visible_items = list_visible_items(area, ui.density);
    if total <= visible_items {
        return;
    }
    let track = Rect::new(body.right().saturating_sub(1), body.y, 1, body.height);
    let geom =
        bitefoundry_tui_mouse::ScrollbarGeom::new(track, total, visible_items, ui.list_scroll);
    hitmap.add(
        track,
        HitTarget::Scrollbar {
            id: ScrollId::List,
            geom,
        },
    );
    if ui.scrollbar_drag.active_id() == Some(ScrollId::List) || ui.hover.is_hovered(track) {
        render_hover_scrollbar(frame, geom, &ui.theme);
    }
}

/// Narrowest breadcrumb worth keeping beside the short truncation note.
const MIN_BREADCRUMB_WITH_HINT: usize = 8;

/// Picks the truncation note that fits `budget` columns next to the breadcrumb: the full
/// text when both fit, the short one when the path has to shrink, nothing when even that
/// would leave no room for the path. The result is never wider than `budget`.
fn truncation_hint_for_budget(app: &AppState, breadcrumb: &str, budget: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let Some((full, short)) = app.truncation_hint() else {
        return String::new();
    };
    if breadcrumb.width() + full.width() <= budget {
        full
    } else if short.width() + MIN_BREADCRUMB_WITH_HINT <= budget {
        short
    } else {
        String::new()
    }
}

/// Builds a single file-list row whose rendered display width never exceeds `total_w`.
/// At narrow widths (`< 40` cols), the modified date is omitted so the filename and size fit
/// cleanly without pushing metadata past the right edge.
pub(super) fn build_file_row_line(
    item: &DriveItem,
    total_w: usize,
    row_style: Style,
    badge_style: Style,
    meta_style: Style,
) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;

    if total_w == 0 {
        return Line::default();
    }

    let badge = format!("[{:<4}]", item.type_badge());
    let badge_w = badge.width();
    let name_display = if item.is_folder {
        format!("{}/", item.name)
    } else {
        item.name.clone()
    };

    // Prefix: " " + badge + " "
    let prefix_w = 2 + badge_w;
    if total_w <= prefix_w + 1 {
        let fallback = truncate_width(&format!(" {badge} {name_display}"), total_w);
        return Line::from(Span::styled(fallback, row_style));
    }

    let size_str = if item.is_folder {
        match item.child_count {
            Some(n) => format!("{n} items"),
            None => "folder".to_string(),
        }
    } else {
        format_human_size(item.size)
    };
    let date_str = item
        .last_modified_at
        .as_deref()
        .map(|s| s.get(..10).unwrap_or(s))
        .unwrap_or("");

    let full_meta = if total_w >= 40 && !date_str.is_empty() {
        format!("{size_str:>9}  {date_str}")
    } else if total_w >= 40 {
        format!("{size_str:>9}")
    } else {
        size_str.clone()
    };

    let min_name_w: usize = 4;
    let fit_meta = |candidate: &str| -> Option<(usize, usize)> {
        let mw = candidate.width();
        let needed_padded = prefix_w + 1 + mw + 1;
        if total_w >= needed_padded + min_name_w {
            return Some((total_w - needed_padded, 1));
        }
        let needed_flush = prefix_w + 1 + mw;
        if total_w >= needed_flush + min_name_w {
            return Some((total_w - needed_flush, 0));
        }
        None
    };

    let chosen_meta: Option<(&str, usize, usize)> =
        if let Some((budget, trail)) = fit_meta(&full_meta) {
            Some((full_meta.as_str(), budget, trail))
        } else if total_w >= 40 {
            fit_meta(&size_str).map(|(budget, trail)| (size_str.as_str(), budget, trail))
        } else {
            None
        };

    if let Some((meta, name_budget, trailing_w)) = chosen_meta {
        let trunc_name = truncate_width(&name_display, name_budget);
        let trunc_w = trunc_name.width();
        let meta_w = meta.width();
        let gap_w = total_w.saturating_sub(prefix_w + trunc_w + meta_w + trailing_w);
        let right_text = format!("{}{meta}{}", " ".repeat(gap_w), " ".repeat(trailing_w));
        Line::from(vec![
            Span::styled(" ", row_style),
            Span::styled(badge, badge_style),
            Span::styled(format!(" {trunc_name}"), row_style),
            Span::styled(right_text, meta_style),
        ])
    } else {
        let name_budget = total_w.saturating_sub(prefix_w);
        let trunc_name = truncate_width(&name_display, name_budget);
        Line::from(vec![
            Span::styled(" ", row_style),
            Span::styled(badge, badge_style),
            Span::styled(format!(" {trunc_name}"), row_style),
        ])
    }
}
