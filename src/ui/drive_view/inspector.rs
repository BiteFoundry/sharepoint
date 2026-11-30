use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};

use super::preview::{prepare_inspector_preview, render_inspector_body};
use crate::{
    models::{format_human_size, DriveItem},
    ui::{
        app::{AppState, Focus, UiState},
        chrome::truncate_width,
        hitmap::{ButtonId, HitMap, HitTarget},
        markup::MarkupKind,
    },
};

pub fn draw_inspector(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &mut UiState,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    ui.inspector_scroll.area = area;
    hitmap.add(area, HitTarget::Pane(Focus::Inspector));

    let Some(item) = app.active_item() else {
        ui.markup_cache = None;
        frame.render_widget(
            Paragraph::new(Span::styled(
                " Select a file or folder to inspect metadata, preview images, or read text",
                ui.theme.muted_style(),
            ))
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    };

    let markup_kind = MarkupKind::detect(&item);
    draw_inspector_header(frame, area, &item, markup_kind, ui, hitmap);

    let body_start_y = if area.height >= 4 {
        draw_inspector_action_bar(frame, area, &item, markup_kind, ui, hitmap);
        area.y + 2
    } else {
        area.y + 1
    };

    let body_area = Rect::new(
        area.x,
        body_start_y,
        area.width,
        area.bottom().saturating_sub(body_start_y),
    );
    if body_area.height == 0 {
        return;
    }
    ui.inspector_body_area = body_area;

    let mut lines = build_inspector_metadata_lines(&item, app, ui);
    let plan = prepare_inspector_preview(&item, markup_kind, body_area, app, ui, &mut lines);
    render_inspector_body(frame, body_area, lines, plan, ui, hitmap);
}

fn draw_inspector_header(
    frame: &mut Frame,
    area: Rect,
    item: &DriveItem,
    markup_kind: Option<MarkupKind>,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let focused = ui.focus == Focus::Inspector;
    let header_bg = if theme.no_color {
        Style::default()
    } else {
        Style::default().bg(theme.bg_header)
    };
    let title = format!(" [{}] {} ", item.type_badge(), item.name);
    let mut right_pills: Vec<(&str, Style, ButtonId)> = Vec::new();
    if markup_kind == Some(MarkupKind::Html) {
        right_pills.push((
            if ui.icons.is_ascii() {
                "[* Interactive (v)]"
            } else {
                "[⚡ Interactive (v)]"
            },
            theme.reaction_style(true),
            ButtonId::HtmlPreview,
        ));
        right_pills.push((
            if ui.icons.is_ascii() {
                "[Web Serve (o)]"
            } else {
                "[🌐 Serve (o)]"
            },
            theme.reaction_style(false),
            ButtonId::ServeHtml,
        ));
        let mode_label = if ui.render_markup {
            "[m: Rendered]"
        } else {
            "[m: Raw]"
        };
        let mode_style = if ui.render_markup {
            theme.reaction_style(true)
        } else {
            theme.muted_style()
        };
        right_pills.push((mode_label, mode_style, ButtonId::PreviewRenderToggle));
    } else if markup_kind.is_some() {
        let mode_label = if ui.render_markup {
            " [m: Rendered] "
        } else {
            " [m: Raw] "
        };
        let mode_style = if ui.render_markup {
            theme.reaction_style(true)
        } else {
            theme.muted_style()
        };
        right_pills.push((mode_label, mode_style, ButtonId::PreviewRenderToggle));
    } else if item.is_image() {
        right_pills.push((
            "[v: HD Preview]",
            theme.reaction_style(true),
            ButtonId::ImagePreview,
        ));
    }

    // Select as many right pills as fit cleanly alongside the title
    let mut chosen_pills: Vec<(&str, Style, ButtonId, u16)> = Vec::new();
    let mut used_pills_w: u16 = 0;
    for (label, style, btn) in right_pills {
        let w = unicode_width::UnicodeWidthStr::width(label) as u16;
        let gap: u16 = if chosen_pills.is_empty() { 0 } else { 1 };
        if area.width > used_pills_w + gap + w + 6 {
            chosen_pills.push((label, style, btn, w));
            used_pills_w = used_pills_w.saturating_add(gap + w);
        }
    }

    if !chosen_pills.is_empty() {
        let trailing_space: u16 = if markup_kind == Some(MarkupKind::Markdown) {
            0
        } else {
            1
        };
        let total_right = used_pills_w.saturating_add(trailing_space);
        let title_budget = (area.width as usize).saturating_sub(total_right as usize + 1);
        let trunc_title = truncate_width(&title, title_budget);
        let title_w = unicode_width::UnicodeWidthStr::width(trunc_title.as_str());
        let pad = (area.width as usize)
            .saturating_sub(title_w)
            .saturating_sub(total_right as usize);
        let mut header_spans = vec![
            Span::styled(trunc_title, theme.title(focused)),
            Span::styled(" ".repeat(pad), header_bg),
        ];
        let mut pill_x = area.x + area.width.saturating_sub(total_right);
        for (idx, (label, style, btn, w)) in chosen_pills.iter().enumerate() {
            if idx > 0 {
                header_spans.push(Span::styled(" ", header_bg));
                pill_x = pill_x.saturating_add(1);
            }
            header_spans.push(Span::styled((*label).to_string(), *style));
            hitmap.add_line(pill_x, area.y, *w, HitTarget::Button(*btn));
            pill_x = pill_x.saturating_add(*w);
        }
        if trailing_space > 0 {
            header_spans.push(Span::styled(" ", header_bg));
        }
        frame.render_widget(
            Paragraph::new(Line::from(header_spans)).style(header_bg),
            Rect::new(area.x, area.y, area.width, 1),
        );
    } else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                truncate_width(&title, area.width as usize),
                theme.title(focused),
            ))
            .style(header_bg),
            Rect::new(area.x, area.y, area.width, 1),
        );
    }
}

fn draw_inspector_action_bar(
    frame: &mut Frame,
    area: Rect,
    item: &DriveItem,
    markup_kind: Option<MarkupKind>,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let bar_y = area.y + 1;
    let mut insp_pills: Vec<(&str, ButtonId)> = Vec::new();
    if item.is_image() {
        insp_pills.push(("[v: HD]", ButtonId::ImagePreview));
    } else if markup_kind == Some(MarkupKind::Html) {
        insp_pills.push(("[v: Interactive]", ButtonId::HtmlPreview));
        insp_pills.push(("[o: Serve]", ButtonId::ServeHtml));
    }
    insp_pills.push(("[u: Links]", ButtonId::LinksModal));
    insp_pills.push(("[o: Open]", ButtonId::OpenInBrowser));
    if !item.is_folder {
        insp_pills.push(("[d: DL]", ButtonId::DownloadItem));
    }
    insp_pills.push(("[s: Share]", ButtonId::ShareItem));

    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut cur_x = area.x.saturating_add(1);
    for (idx, (label, btn)) in insp_pills.iter().enumerate() {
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
        hitmap.add_line(cur_x, bar_y, w, HitTarget::Button(*btn));
        cur_x = cur_x.saturating_add(w);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(area.x, bar_y, area.width, 1),
    );
}

fn build_inspector_metadata_lines(
    item: &DriveItem,
    app: &AppState,
    ui: &UiState,
) -> Vec<Line<'static>> {
    let theme = &ui.theme;
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(meta_line("Path", &item.display_path(), theme));
    lines.push(meta_line(
        "Size",
        &if item.is_folder {
            format!(
                "Folder ({} items)",
                item.child_count
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "?".to_string())
            )
        } else {
            format!("{} ({} bytes)", format_human_size(item.size), item.size)
        },
        theme,
    ));
    if let Some(ref mime) = item.mime_type {
        lines.push(meta_line("MIME", mime, theme));
    }
    if let Some(author) = item.last_modified_by.as_ref().or(item.created_by.as_ref()) {
        lines.push(meta_line("Author", author, theme));
    }
    if let Some(ref modified) = item.last_modified_at {
        lines.push(meta_line("Modified", modified, theme));
    }
    if let Some(ref scope) = item.shared_scope {
        lines.push(meta_line("Sharing", scope, theme));
    }
    if let Some(share_url) = app.created_share_links.get(&item.id) {
        lines.push(meta_line("Share Link", share_url, theme));
    }
    if let Some(ref url) = item.web_url {
        let shown = if ui.show_link_urls {
            url.clone()
        } else {
            "[Open in Browser] (press o, h to reveal URL, u for Links)".to_string()
        };
        lines.push(meta_line("Web URL", &shown, theme));
    }

    // Version history summary if loaded
    if let Some(versions) = app.versions_for(item) {
        if !versions.is_empty() {
            lines.push(Line::from(Span::styled(
                format!(" Versions ({}):", versions.len()),
                theme.accent_style().add_modifier(Modifier::BOLD),
            )));
            for v in versions.iter().take(4) {
                lines.push(Line::from(Span::styled(
                    format!(
                        "   v{} · {} · {} · {}",
                        v.id,
                        format_human_size(v.size),
                        v.last_modified_at
                            .as_deref()
                            .map(|s| s.get(..16).unwrap_or(s))
                            .unwrap_or(""),
                        v.last_modified_by.as_deref().unwrap_or("")
                    ),
                    theme.muted_style(),
                )));
            }
        }
    }

    lines.push(Line::from(Span::styled(
        if ui.icons.is_ascii() {
            " ----------------------------------------"
        } else {
            " ────────────────────────────────────────"
        },
        theme.muted_style(),
    )));

    lines
}

fn meta_line(label: &str, value: &str, theme: &crate::ui::theme::Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {:<10} ", label), theme.muted_style()),
        Span::styled(value.to_string(), Style::default().fg(theme.fg_primary)),
    ])
}
