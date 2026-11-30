//! Minimal-Chrome middle file list (breadcrumb + sorted entries) and right inspector pane
//! (file metadata + version history + live inline image preview + live text/code preview).

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};

use crate::{
    config::DensityMode,
    models::{format_human_size, VirtualListAvailability},
    ui::{
        app::{AppState, Focus, PendingPixelGraphic, UiState},
        chrome::{truncate_width, wrap_lines_to_width, wrapped_line_count},
        hitmap::{ButtonId, HitMap, HitTarget, ScrollId},
        markup::{self, CachedMarkupPreview, MarkupCacheKey, MarkupKind},
    },
};

/// File-list entries that fit in the list pane `area` at `density`: the breadcrumb bar
/// and, when the pane is tall enough, the toolbar sit above the entries.
pub fn list_visible_items(area: Rect, density: DensityMode) -> usize {
    let header_rows = if area.height >= 4 { 2 } else { 1 };
    let list_h = area.height.saturating_sub(header_rows) as usize;
    let row_height: usize = if density == DensityMode::Cozy { 2 } else { 1 };
    (list_h / row_height).max(1)
}

/// Number of header rows rendered at the top of the Inspector pane (title row + action pill bar when tall enough).
pub fn inspector_header_rows(area: Rect) -> u16 {
    if area.height >= 4 {
        2
    } else {
        1
    }
}

/// Scrollable body height of the Inspector pane in terminal rows.
pub fn inspector_body_height(area: Rect) -> usize {
    area.height.saturating_sub(inspector_header_rows(area)) as usize
}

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
    ui.list_scroll.area = area;
    hitmap.add(area, HitTarget::Pane(Focus::List));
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
    let bc_text = format!(
        " {}",
        truncate_width(&breadcrumb, bc_budget.saturating_sub(hint_w))
    );
    let bc_w = (unicode_width::UnicodeWidthStr::width(bc_text.as_str()) + hint_w) as u16;
    let pad = area.width.saturating_sub(bc_w + pills_total) as usize;

    let mut header_spans = vec![
        Span::styled(bc_text, theme.title(focused)),
        Span::styled(hint, theme.muted_style()),
        Span::styled(" ".repeat(pad), header_bg),
        Span::styled(sort_label.clone(), theme.muted_style()),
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
    if !app.folder_stack.is_empty() {
        hitmap.add_line(area.x, area.y, 12.min(area.width), HitTarget::BreadcrumbUp);
    }

    // Row 1: Clickable action toolbar strip
    let mut list_start_y = area.y + 1;
    if area.height >= 4 {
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
        list_start_y = area.y + 2;
    }

    let list_h = area.bottom().saturating_sub(list_start_y) as usize;
    if list_h == 0 {
        return;
    }
    ui.list_body_area = Rect::new(area.x, list_start_y, area.width, list_h as u16);

    let items = app.sorted_visible_items();
    ui.list_scroll.total_lines = items.len();
    if items.is_empty() {
        if app.loading_folder {
            frame.render_widget(
                Paragraph::new(Span::styled(" Loading items...", theme.muted_style()))
                    .wrap(Wrap { trim: false }),
                Rect::new(area.x, list_start_y, area.width, list_h as u16),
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
            frame.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }),
                Rect::new(area.x, list_start_y, area.width, list_h as u16),
            );
            return;
        }
        frame.render_widget(
            Paragraph::new(Span::styled(
                " (Empty folder — press Ctrl+F to upload or n to create a folder)",
                theme.muted_style(),
            ))
            .wrap(Wrap { trim: false }),
            Rect::new(area.x, list_start_y, area.width, list_h as u16),
        );
        return;
    }

    let selected = ui
        .list_scroll
        .selected_idx
        .unwrap_or(0)
        .min(items.len().saturating_sub(1));
    let row_height: usize = if ui.density == DensityMode::Cozy {
        2
    } else {
        1
    };
    let visible_items = list_visible_items(area, ui.density);
    let skip = bitefoundry_tui_chrome::selection_offset(selected, items.len(), visible_items, 0);

    for (vis_idx, (idx, item)) in items
        .iter()
        .enumerate()
        .skip(skip)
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
    let theme = &ui.theme;
    let focused = ui.focus == Focus::Inspector;

    let Some(item) = app.active_item() else {
        ui.markup_cache = None;
        frame.render_widget(
            Paragraph::new(Span::styled(
                " Select a file or folder to inspect metadata, preview images, or read text",
                theme.muted_style(),
            ))
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    };

    // Row 0: Inspector Title (+ clickable pills for HTML/Markdown/Image items)
    let markup_kind = MarkupKind::detect(&item);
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

    // Row 1: Clickable Inspector Action Pills ([u: Links], [o: Open], [v: HD], [d: DL], [s: Share])
    let mut body_start_y = area.y + 1;
    if area.height >= 4 {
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
            hitmap.add_line(cur_x, body_start_y, w, HitTarget::Button(*btn));
            cur_x = cur_x.saturating_add(w);
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(area.x, body_start_y, area.width, 1),
        );
        body_start_y = area.y + 2;
    }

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
    if let Some(versions) = app.versions_for(&item) {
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

    // Live inline image preview for image files
    let active_preview_key = AppState::text_preview_key(item.effective_drive_id(), &item.id);
    if !item.is_text_previewable()
        || ui
            .markup_cache
            .as_ref()
            .is_some_and(|cached| cached.key.item_id != active_preview_key)
    {
        ui.markup_cache = None;
    }

    let mut inline_image_chip: Option<(usize, u16, usize)> = None;
    let mut deferred_pixel_graphic: Option<(
        String,
        usize,
        u16,
        u16,
        crate::img_preview::TerminalImageProtocol,
    )> = None;
    let mut halfblock_lines: Option<&[Line<'static>]> = None;
    let mut use_markup_cache = false;

    if item.is_image() && ui.inline_images {
        let preview_key = app.inline_image_cache_key(&item);
        if let Some(rendered) = app.rendered_images.get(&preview_key) {
            lines.push(Line::from(Span::styled(
                format!(
                    " Image Preview ({}x{} · {} · press v for HD overlay):",
                    rendered.width_px,
                    rendered.height_px,
                    rendered.protocol.label()
                ),
                theme.accent_style(),
            )));
            let img_doc_row = wrapped_line_count(&lines, body_area.width);
            if rendered.protocol.is_pixel()
                && rendered.pixel_payload.is_some()
                && ui.overlays.is_empty()
            {
                let chip_w = body_area.width.saturating_sub(2).min(rendered.cols);
                if chip_w > 0 && rendered.rows > 0 {
                    deferred_pixel_graphic = Some((
                        preview_key,
                        img_doc_row,
                        chip_w,
                        rendered.rows,
                        rendered.protocol,
                    ));
                    inline_image_chip = Some((img_doc_row, chip_w, rendered.rows as usize));
                }
            } else {
                let chip_h = rendered.lines.len();
                let chip_w = body_area.width.saturating_sub(2).min(rendered.cols.max(1));
                halfblock_lines = Some(rendered.lines.as_slice());
                if chip_w > 0 && chip_h > 0 {
                    inline_image_chip = Some((img_doc_row, chip_w, chip_h));
                }
            }
        } else if let Some(err) = app.image_preview_error_for(&item) {
            lines.push(Line::from(Span::styled(
                format!(" Image preview unavailable: {err}"),
                Style::default().fg(theme.warning),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                " Loading inline image preview...",
                theme.muted_style(),
            )));
        }
    } else if item.is_text_previewable() {
        if let Some(content) = app.text_preview_for(&item) {
            let rendered_mode = markup_kind.is_some() && ui.render_markup;
            let cache_key = MarkupCacheKey::new(
                &active_preview_key,
                markup_kind,
                rendered_mode,
                app.text_preview_gen,
                body_area.width,
                ui.theme_preset,
                theme.no_color,
                ui.show_link_urls,
            );
            let cache_hit = ui.markup_cache.as_ref().is_some_and(|c| c.key == cache_key);
            if !cache_hit {
                let mut body_lines: Vec<Line<'static>> = Vec::new();
                if let Some(kind) = markup_kind {
                    if rendered_mode {
                        body_lines.push(Line::from(Span::styled(
                            format!(
                                " {} Preview (Rendered · m Raw · u Links · h href {}):",
                                kind.label(),
                                if ui.show_link_urls { "ON" } else { "OFF" }
                            ),
                            theme.accent_style(),
                        )));
                        let render_w = body_area.width.saturating_sub(2);
                        body_lines.extend(markup::render_markup(
                            kind,
                            content,
                            render_w,
                            ui.show_link_urls,
                            theme,
                        ));
                    } else {
                        let total_lines = content.lines().count();
                        body_lines.push(Line::from(Span::styled(
                            format!(
                                " {} Source (Raw · {} lines · m Render · u Links):",
                                kind.label(),
                                total_lines
                            ),
                            theme.accent_style(),
                        )));
                        push_capped_raw_preview_lines(&mut body_lines, content, total_lines, theme);
                    }
                } else {
                    let total_lines = content.lines().count();
                    body_lines.push(Line::from(Span::styled(
                        format!(
                            " File Preview ({} lines · u Links · h href {}):",
                            total_lines,
                            if ui.show_link_urls { "ON" } else { "OFF" }
                        ),
                        theme.accent_style(),
                    )));
                    push_capped_raw_preview_lines(&mut body_lines, content, total_lines, theme);
                }
                let wrapped_lines = wrap_lines_to_width(body_lines, body_area.width);
                ui.markup_cache = Some(CachedMarkupPreview {
                    key: cache_key,
                    wrapped_lines,
                });
            }
            use_markup_cache = true;
        } else if let Some(err) = app.text_preview_error_for(&item) {
            lines.push(Line::from(Span::styled(
                format!(" Text preview unavailable: {err}"),
                Style::default().fg(theme.warning),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                " Loading text preview...",
                theme.muted_style(),
            )));
        }
    } else if item.is_folder {
        lines.push(Line::from(Span::styled(
            " Press Enter to open folder, n to create subfolder, Ctrl+F to upload file, Ctrl+V to paste PNG.",
            theme.muted_style(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            " Binary file — press d to download, s to create share link, o to open in browser.",
            theme.muted_style(),
        )));
    }

    let wrapped_prefix = wrap_lines_to_width(lines, body_area.width);
    let body_slice: &[Line<'static>] = if use_markup_cache {
        ui.markup_cache
            .as_ref()
            .map_or(&[], |c| c.wrapped_lines.as_slice())
    } else if let Some(hb) = halfblock_lines {
        hb
    } else {
        &[]
    };

    let prefix_len = wrapped_prefix.len();
    let visual_lines = prefix_len + body_slice.len();
    ui.inspector_scroll.total_lines = visual_lines;
    let avail_h = body_area.height as usize;
    let max_off = visual_lines.saturating_sub(avail_h);
    ui.inspector_scroll.offset = ui.inspector_scroll.offset.min(max_off);
    let scroll_y = ui.inspector_scroll.offset as u16;

    if let Some((preview_key, img_doc_row, chip_w, img_rows, protocol)) = deferred_pixel_graphic {
        let img_y = body_area.y.saturating_add(img_doc_row as u16);
        let scrolled_y = img_y.saturating_sub(scroll_y);
        if img_doc_row >= ui.inspector_scroll.offset && scrolled_y < body_area.bottom() {
            let avail_px_h = body_area.bottom().saturating_sub(scrolled_y);
            let rect = Rect::new(body_area.x + 1, img_y, chip_w, avail_px_h.min(img_rows));
            if rect.width > 0 && rect.height > 0 {
                ui.pending_pixel_graphics.push(PendingPixelGraphic {
                    cache_key: preview_key,
                    rect,
                    protocol,
                    payload: None,
                });
            }
        }
    }

    if let Some((img_doc_row, chip_w, chip_h)) = inline_image_chip {
        let view_top = ui.inspector_scroll.offset;
        let view_bot = view_top.saturating_add(avail_h);
        let vis_top = img_doc_row.max(view_top);
        let vis_bot = img_doc_row.saturating_add(chip_h).min(view_bot);
        if vis_bot > vis_top {
            let chip_y = body_area.y.saturating_add((vis_top - view_top) as u16);
            let vis_h = (vis_bot - vis_top) as u16;
            hitmap.add(
                Rect::new(body_area.x + 1, chip_y, chip_w, vis_h),
                HitTarget::PreviewImageChip,
            );
        }
    }

    let view_top = ui.inspector_scroll.offset;
    let view_bot = view_top.saturating_add(avail_h).min(visual_lines);
    let mut visible_lines: Vec<Line<'static>> =
        Vec::with_capacity(view_bot.saturating_sub(view_top));
    if view_top < prefix_len {
        let p_end = view_bot.min(prefix_len);
        visible_lines.extend(
            wrapped_prefix
                .into_iter()
                .skip(view_top)
                .take(p_end - view_top),
        );
    }
    if view_bot > prefix_len {
        let b_start = view_top.saturating_sub(prefix_len);
        let b_end = view_bot - prefix_len;
        visible_lines.extend(body_slice[b_start..b_end].iter().cloned());
    }

    frame.render_widget(Paragraph::new(visible_lines), body_area);

    if visual_lines > avail_h && body_area.width > 2 {
        let track = Rect::new(
            body_area.right().saturating_sub(1),
            body_area.y,
            1,
            body_area.height,
        );
        let geom = bitefoundry_tui_mouse::ScrollbarGeom::new(
            track,
            visual_lines,
            avail_h,
            ui.inspector_scroll.offset,
        );
        hitmap.add(
            track,
            HitTarget::Scrollbar {
                id: ScrollId::Inspector,
                geom,
            },
        );
        if ui.scrollbar_drag.active_id() == Some(ScrollId::Inspector) || ui.hover.is_hovered(track)
        {
            render_hover_scrollbar(frame, geom, &ui.theme);
        }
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
    let selected = ui
        .list_scroll
        .selected_idx
        .unwrap_or(0)
        .min(total.saturating_sub(1));
    let skip = bitefoundry_tui_chrome::selection_offset(selected, total, visible_items, 0);
    let track = Rect::new(body.right().saturating_sub(1), body.y, 1, body.height);
    let geom = bitefoundry_tui_mouse::ScrollbarGeom::new(track, total, visible_items, skip);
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

fn render_hover_scrollbar(
    frame: &mut Frame,
    geom: bitefoundry_tui_mouse::ScrollbarGeom,
    theme: &crate::ui::theme::Theme,
) {
    let thumb_style = if theme.no_color {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default().fg(theme.accent)
    };
    let track_style = theme.muted_style();
    bitefoundry_tui_mouse::render_scrollbar(
        frame.buffer_mut(),
        geom,
        thumb_style,
        track_style,
        bitefoundry_tui_mouse::ScrollbarStyle::TrackAndThumb,
    );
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

/// Maximum number of raw preview lines rendered before appending an explicit truncation banner.
const RAW_PREVIEW_LINE_CAP: usize = 500;

/// Builds a single file-list row whose rendered display width never exceeds `total_w`.
/// At narrow widths (`< 40` cols), the modified date is omitted so the filename and size fit
/// cleanly without pushing metadata past the right edge.
fn build_file_row_line(
    item: &crate::models::DriveItem,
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

fn push_capped_raw_preview_lines(
    lines: &mut Vec<Line<'static>>,
    content: &str,
    total_lines: usize,
    theme: &crate::ui::theme::Theme,
) {
    for raw_line in content.lines().take(RAW_PREVIEW_LINE_CAP) {
        lines.push(Line::from(Span::styled(
            format!(" {raw_line}"),
            Style::default().fg(theme.fg_primary),
        )));
    }
    if total_lines > RAW_PREVIEW_LINE_CAP {
        let remaining = total_lines - RAW_PREVIEW_LINE_CAP;
        lines.push(Line::from(Span::styled(
            format!(" … ({remaining} more lines omitted — press 'o' or download for full file)"),
            theme.muted_style(),
        )));
    }
}

fn meta_line(label: &str, value: &str, theme: &crate::ui::theme::Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {:<10} ", label), theme.muted_style()),
        Span::styled(value.to_string(), Style::default().fg(theme.fg_primary)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    use tempfile::tempdir;
    use tokio::sync::{mpsc, watch};

    use crate::{
        auth::AuthManager,
        config::{AppConfig, EnvVarGuard, Persona, TEST_ENV_LOCK},
        graph::GraphClient,
        models::DriveItem,
        storage::Storage,
        sync::{FocusTarget, SyncCommand, SyncController},
        ui::{
            action::{dispatch, Action},
            app::UiMsg,
            overlays::{
                command_palette::CommandPalette,
                context_menu::{ContextMenu, ContextTarget},
                settings::SettingsState,
                OverlayOutcome,
            },
        },
    };

    fn build_test_app_and_ui() -> (AppState, UiState, mpsc::UnboundedReceiver<UiMsg>) {
        let cfg = AppConfig::default();
        let auth = AuthManager::new(cfg.clone()).expect("auth");
        let graph = GraphClient::new(cfg.clone(), auth.clone()).expect("graph");
        let storage = Storage::open_in_memory().expect("storage");
        let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
        let (nudge_tx, _nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
        let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
        let (ui_tx, ui_rx) = mpsc::unbounded_channel::<UiMsg>();
        let ui = UiState::from_config(&cfg);
        let app = AppState::new(
            cfg,
            Persona::SharePoint,
            auth,
            graph,
            storage,
            sync_ctrl,
            ui_tx,
        );
        (app, ui, ui_rx)
    }

    fn render_inspector_to_string(
        app: &AppState,
        ui: &mut UiState,
        hitmap: &mut HitMap,
        width: u16,
        height: u16,
    ) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw_inspector(frame, area, app, ui, hitmap);
            })
            .expect("draw");
        let buf = terminal.backend().buffer();
        let mut lines = Vec::with_capacity(height as usize);
        for y in 0..height {
            let mut row = String::new();
            for x in 0..width {
                row.push_str(buf[(x, y)].symbol());
            }
            lines.push(row);
        }
        lines.join("\n")
    }

    fn render_list_header(app: &AppState, ui: &mut UiState, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 12)).expect("terminal");
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw_list(frame, area, app, ui, &mut hitmap);
            })
            .expect("draw");
        let buf = terminal.backend().buffer();
        (0..width).map(|x| buf[(x, 0)].symbol()).collect()
    }

    /// Screen column of `needle` in a rendered row of single-width cells.
    fn column_of(row: &str, needle: &str) -> Option<usize> {
        row.find(needle).map(|byte| row[..byte].chars().count())
    }

    #[tokio::test]
    async fn drive_view_shows_truncation_suffix() {
        let (mut app, mut ui, _ui_rx) = build_test_app_and_ui();
        app.active_source = crate::ui::app::ActiveViewSource::Drive {
            drive_id: "d1".into(),
            label: "Docs".into(),
        };
        app.current_items = (0..200)
            .map(|i| DriveItem {
                id: format!("it-{i}"),
                drive_id: "d1".into(),
                name: format!("file-{i:03}.txt"),
                ..Default::default()
            })
            .collect();

        for width in [60u16, 80, 120] {
            app.folder_stack.clear();
            app.current_items_truncated = false;
            let plain = render_list_header(&app, &mut ui, width);
            assert!(!plain.contains("200"), "width {width}: {plain}");
            let pills_at = column_of(&plain, "[Sort:").expect("sort pill");

            app.current_items_truncated = true;
            let marked = render_list_header(&app, &mut ui, width);
            assert!(marked.contains(" · "), "width {width}: {marked}");
            assert!(marked.contains("200"), "width {width}: {marked}");
            assert!(marked.contains("SharePoint"), "width {width}: {marked}");
            assert_eq!(
                column_of(&marked, "[Sort:"),
                Some(pills_at),
                "width {width}: {marked}"
            );

            // A path that fills the header gives way to the short note; the pills stay put.
            app.folder_stack = vec![(
                "f1".into(),
                "A folder name long enough to fill any header".repeat(3),
            )];
            let deep = render_list_header(&app, &mut ui, width);
            assert!(deep.contains(" · 200+"), "width {width}: {deep}");
            assert_eq!(
                column_of(&deep, "[Sort:"),
                Some(pills_at),
                "width {width}: {deep}"
            );
        }

        app.folder_stack.clear();
        let wide = render_list_header(&app, &mut ui, 120);
        assert!(wide.contains("first 200 shown · L loads more"), "{wide}");

        // At the row ceiling the note points at the CLI instead of the key.
        app.folder_item_limit = crate::sync::MAX_FOLDER_ITEMS;
        let capped = render_list_header(&app, &mut ui, 120);
        assert!(capped.contains("ls --limit"), "{capped}");
        assert!(!capped.contains("L loads more"), "{capped}");
        app.folder_item_limit = crate::sync::FOLDER_PAGE_SIZE;

        // Too narrow for any note beside the path: the header still renders.
        let narrow = render_list_header(&app, &mut ui, 24);
        assert!(narrow.contains("[Sort:"), "{narrow}");
    }

    #[tokio::test]
    async fn inspector_renders_markdown_and_toggles_raw_via_hitmap_and_action() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let cfg_dir = tempdir().unwrap();
        let _env = EnvVarGuard::set(&[(
            "SHAREPOINT_CONFIG_DIR",
            Some(cfg_dir.path().to_str().unwrap()),
        )]);

        let (mut app, mut ui, _rx) = build_test_app_and_ui();
        let md_item = DriveItem {
            id: "md-1".into(),
            drive_id: "d1".into(),
            name: "README.md".into(),
            size: 120,
            ..Default::default()
        };
        app.current_items = vec![md_item.clone()];
        app.active_selected_id = Some(md_item.id.clone());
        app.set_text_preview(
            md_item.effective_drive_id(),
            &md_item.id,
            "# Launch Plan\n\nCheck **bold** and [Docs](https://example.com/docs).\n".into(),
        );

        assert!(ui.render_markup);

        // 1. Rendered mode: pill `[m: Rendered]`, HitMap button registered, Markdown rendered
        let mut hitmap = HitMap::new();
        let rendered_screen = render_inspector_to_string(&app, &mut ui, &mut hitmap, 80, 24);
        assert!(
            rendered_screen.contains("[m: Rendered]"),
            "{rendered_screen}"
        );
        assert!(
            rendered_screen.contains("Markdown Preview (Rendered"),
            "{rendered_screen}"
        );
        assert!(
            rendered_screen.contains("▌ Launch Plan"),
            "{rendered_screen}"
        );
        assert!(
            !rendered_screen.contains("# Launch Plan"),
            "rendered view should not show raw markdown heading hashes:\n{rendered_screen}"
        );

        let pill_rect = hitmap
            .region_of(HitTarget::Button(ButtonId::PreviewRenderToggle))
            .expect("PreviewRenderToggle hitmap region must be registered on .md item");
        ui.hitmap = hitmap;

        // 2. Clicking the header pill switches to Raw mode
        let quit = dispatch(
            Action::Click {
                column: pill_rect.x + 1,
                row: pill_rect.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(!quit);
        assert!(!ui.render_markup);

        let mut hitmap_raw = HitMap::new();
        let raw_screen = render_inspector_to_string(&app, &mut ui, &mut hitmap_raw, 80, 24);
        assert!(raw_screen.contains("[m: Raw]"), "{raw_screen}");
        assert!(raw_screen.contains("Markdown Source (Raw"), "{raw_screen}");
        assert!(raw_screen.contains("# Launch Plan"), "{raw_screen}");
        assert!(hitmap_raw
            .region_of(HitTarget::Button(ButtonId::PreviewRenderToggle))
            .is_some());

        // 3. Pressing `m` (`TogglePreviewRenderMode`) toggles back to Rendered
        dispatch(Action::TogglePreviewRenderMode, &mut app, &mut ui);
        assert!(ui.render_markup);

        // 4. ContextMenu, CommandPalette, and Settings all wire TogglePreviewRenderMode
        let menu = ContextMenu::build(
            ContextTarget::DriveItem(0),
            (0, 0),
            app.active_item().as_ref(),
        );
        assert!(menu
            .items
            .iter()
            .any(|item| item.action == Action::TogglePreviewRenderMode));

        let palette = CommandPalette {
            query: ">markdown".into(),
            selected: 0,
        };
        assert!(palette
            .filtered(&app, &ui)
            .iter()
            .any(|item| item.action == Action::TogglePreviewRenderMode));

        let mut settings = SettingsState { selected: 3 };
        assert_eq!(
            settings.handle(&Action::Activate, &app),
            OverlayOutcome::Dispatch(Action::TogglePreviewRenderMode)
        );
    }

    #[tokio::test]
    async fn inspector_renders_html_and_omits_toggle_pill_for_plain_code_files() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let cfg_dir = tempdir().unwrap();
        let _env = EnvVarGuard::set(&[(
            "SHAREPOINT_CONFIG_DIR",
            Some(cfg_dir.path().to_str().unwrap()),
        )]);

        let (mut app, mut ui, _rx) = build_test_app_and_ui();
        let html_item = DriveItem {
            id: "html-1".into(),
            drive_id: "d1".into(),
            name: "report.html".into(),
            size: 160,
            ..Default::default()
        };
        app.current_items = vec![html_item.clone()];
        app.active_selected_id = Some(html_item.id.clone());
        app.set_text_preview(
            html_item.effective_drive_id(),
            &html_item.id,
            "<html><head><script>evil()</script></head><body><h1>Q4 &amp; Review</h1><p>All good.</p></body></html>"
                .into(),
        );

        let mut hitmap = HitMap::new();
        let html_screen = render_inspector_to_string(&app, &mut ui, &mut hitmap, 80, 24);
        assert!(html_screen.contains("[m: Rendered]"), "{html_screen}");
        assert!(
            html_screen.contains("HTML Preview (Rendered"),
            "{html_screen}"
        );
        assert!(html_screen.contains("Q4 & Review"), "{html_screen}");
        assert!(!html_screen.contains("evil()"), "{html_screen}");
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::PreviewRenderToggle))
            .is_some());

        // Plain code file (.rs) must not show the markup toggle pill
        let rs_item = DriveItem {
            id: "rs-1".into(),
            drive_id: "d1".into(),
            name: "main.rs".into(),
            size: 40,
            ..Default::default()
        };
        app.current_items = vec![rs_item.clone()];
        app.active_selected_id = Some(rs_item.id.clone());
        app.set_text_preview(
            rs_item.effective_drive_id(),
            &rs_item.id,
            "fn main() {}\n".into(),
        );

        let mut rs_hitmap = HitMap::new();
        let rs_screen = render_inspector_to_string(&app, &mut ui, &mut rs_hitmap, 80, 24);
        assert!(!rs_screen.contains("[m: Rendered]"), "{rs_screen}");
        assert!(rs_screen.contains("fn main() {}"), "{rs_screen}");
        assert!(rs_hitmap
            .region_of(HitTarget::Button(ButtonId::PreviewRenderToggle))
            .is_none());
    }

    #[tokio::test]
    async fn html_item_header_pills_open_interactive_overlay_and_v_opens_html_preview() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let cfg_dir = tempdir().unwrap();
        let _env = EnvVarGuard::set(&[(
            "SHAREPOINT_CONFIG_DIR",
            Some(cfg_dir.path().to_str().unwrap()),
        )]);

        let (mut app, mut ui, mut rx) = build_test_app_and_ui();
        let html_item = DriveItem {
            id: "html-v-1".into(),
            drive_id: "d1".into(),
            name: "demo.html".into(),
            size: 180,
            ..Default::default()
        };
        app.current_items = vec![html_item.clone()];
        app.active_selected_id = Some(html_item.id.clone());
        app.set_text_preview(
            html_item.effective_drive_id(),
            &html_item.id,
            "<html><body><p id=\"out\">Ready</p><button onclick=\"document.getElementById('out').textContent='Done'\">Go</button></body></html>"
                .into(),
        );

        let mut hitmap = HitMap::new();
        let screen = render_inspector_to_string(&app, &mut ui, &mut hitmap, 100, 24);
        assert!(
            screen.contains("⚡") && screen.contains("Interactive (v)]"),
            "{screen}"
        );
        assert!(
            screen.contains("🌐") && screen.contains("Serve (o)]"),
            "{screen}"
        );
        assert!(screen.contains("[m: Rendered]"), "{screen}");
        let interactive_rect = hitmap
            .region_of(HitTarget::Button(ButtonId::HtmlPreview))
            .expect("HtmlPreview pill must be registered");
        let serve_rect = hitmap
            .region_of(HitTarget::Button(ButtonId::ServeHtml))
            .expect("ServeHtml pill must be registered");
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::PreviewRenderToggle))
            .is_some());

        // Clicking [⚡ Interactive (v)] opens Overlay::HtmlPreview
        ui.hitmap = hitmap;
        dispatch(
            Action::Click {
                column: interactive_rect.x + 1,
                row: interactive_rect.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::HtmlPreview(_))
        ));

        // Close overlay, then pressing `v` (`Action::OpenImagePreview`) on HTML item opens HtmlPreview (not "No images")
        dispatch(Action::CloseOverlay, &mut app, &mut ui);
        assert!(ui.overlays.is_empty());
        dispatch(Action::OpenImagePreview, &mut app, &mut ui);
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::HtmlPreview(_))
        ));
        dispatch(Action::CloseOverlay, &mut app, &mut ui);

        // Clicking [🌐 Serve (o)] serves HTML via lazy NativeHtmlServer and emits UiMsg::HtmlServed
        dispatch(
            Action::Click {
                column: serve_rect.x + 1,
                row: serve_rect.y,
            },
            &mut app,
            &mut ui,
        );
        let served_msg = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("expected UiMsg::HtmlServed")
            .expect("channel open");
        let url = match served_msg {
            UiMsg::HtmlServed { url } => url,
            _ => panic!("expected UiMsg::HtmlServed"),
        };
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        app.html_server.shutdown();
    }

    #[tokio::test]
    async fn html_and_svg_sniff_routing_from_image_decode_path() {
        let (mut app, mut ui, mut rx) = build_test_app_and_ui();

        // 1. HTML bytes masquerading as .png -> routed cleanly to Overlay::HtmlPreview, never raster-decoded
        let fake_png = DriveItem {
            id: "fake-png-1".into(),
            drive_id: "d1".into(),
            name: "avatar.png".into(),
            mime_type: Some("image/png".into()),
            ..Default::default()
        };
        app.current_items = vec![fake_png.clone()];
        app.active_selected_id = Some(fake_png.id.clone());
        app.cache_raw_image(
            AppState::item_revision_key(&fake_png),
            std::sync::Arc::from(
                b"<!DOCTYPE html><html><body><h1>Sign In</h1></body></html>".as_slice(),
            ),
        );
        let key = app.modal_image_cache_key(&fake_png, 40, 20, 100, ui.graphics_caps);
        app.request_image_decode(
            &fake_png,
            key,
            crate::img_preview::FitBox::fixed(40, 20),
            (18, 20, 26),
            ui.graphics_caps,
        );

        let msg = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("expected UiMsg from request_image_decode")
            .expect("channel open");
        assert!(matches!(msg, UiMsg::HtmlContentSniffed { .. }));
        app.apply_ui_msg(msg, &mut ui);
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::HtmlPreview(_))
        ));
        assert!(app.rendered_images.is_empty());

        // 2. Standalone .svg (image/svg+xml) -> natively rasterized with format_label == "SVG"
        let svg_item = DriveItem {
            id: "svg-item-1".into(),
            drive_id: "d1".into(),
            name: "logo.svg".into(),
            mime_type: Some("image/svg+xml".into()),
            ..Default::default()
        };
        assert!(svg_item.is_image());
        assert!(!svg_item.is_text_previewable());
        app.cache_raw_image(
            AppState::item_revision_key(&svg_item),
            std::sync::Arc::from(
                br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="24" height="24" fill="#2563eb"/></svg>"##
                    .as_slice(),
            ),
        );
        let svg_key = app.modal_image_cache_key(&svg_item, 40, 20, 100, ui.graphics_caps);
        app.request_image_decode(
            &svg_item,
            svg_key.clone(),
            crate::img_preview::FitBox::fixed(40, 20),
            (18, 20, 26),
            ui.graphics_caps,
        );

        let svg_msg = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("expected SVG ImageDecoded")
            .expect("channel open");
        assert!(matches!(svg_msg, UiMsg::ImageDecoded { .. }));
        app.apply_ui_msg(svg_msg, &mut ui);
        assert!(app.image_preview_error_for(&svg_item).is_none());
        let rendered_svg = app
            .rendered_images
            .get(&svg_key)
            .expect("expected rendered SVG cached");
        assert_eq!(rendered_svg.format_label, "SVG");
    }

    #[tokio::test]
    async fn wired_button_ids_register_in_full_ui_and_dispatch_on_click() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let cfg_dir = tempdir().unwrap();
        let _env = EnvVarGuard::set(&[(
            "SHAREPOINT_CONFIG_DIR",
            Some(cfg_dir.path().to_str().unwrap()),
        )]);

        let (mut app, mut ui, _rx) = build_test_app_and_ui();
        let img_item = DriveItem {
            id: "btn-img-1".into(),
            drive_id: "d1".into(),
            name: "photo.png".into(),
            mime_type: Some("image/png".into()),
            size: 1024,
            web_url: Some("https://contoso.sharepoint.com/photo.png".into()),
            ..Default::default()
        };
        app.current_items = vec![img_item.clone()];
        app.active_selected_id = Some(img_item.id.clone());

        let mut terminal = Terminal::new(TestBackend::new(140, 32)).unwrap();
        terminal
            .draw(|frame| {
                let _ = crate::ui::draw(frame, &mut app, &mut ui);
            })
            .unwrap();

        let expected_buttons = [
            ButtonId::Search,
            ButtonId::CommandPalette,
            ButtonId::DensityToggle,
            ButtonId::SortToggle,
            ButtonId::Help,
            ButtonId::Settings,
            ButtonId::Refresh,
            ButtonId::UploadFile,
            ButtonId::NewFolder,
            ButtonId::DownloadItem,
            ButtonId::ShareItem,
            ButtonId::RenameItem,
            ButtonId::DeleteItem,
            ButtonId::ImagePreview,
            ButtonId::LinksModal,
            ButtonId::OpenInBrowser,
        ];
        for btn in expected_buttons {
            assert!(
                ui.hitmap.region_of(HitTarget::Button(btn)).is_some(),
                "expected ButtonId::{btn:?} to be registered in full UI hitmap"
            );
        }

        // Click Search -> opens Search overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::Search))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::Search(_))
        ));
        ui.pop_overlay();

        // Click CommandPalette -> opens CommandPalette overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::CommandPalette))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::CommandPalette(_))
        ));
        ui.pop_overlay();

        // Click NewFolder -> opens QuickInput overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::NewFolder))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::QuickInput(_))
        ));
        ui.pop_overlay();

        // Click RenameItem -> opens QuickInput overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::RenameItem))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::QuickInput(_))
        ));
        ui.pop_overlay();

        // Click DeleteItem -> opens Confirm overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::DeleteItem))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::Confirm(_))
        ));
        ui.pop_overlay();

        // Click UploadFile -> opens FilePicker overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::UploadFile))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::FilePicker(_))
        ));
        ui.pop_overlay();

        // Click LinksModal -> opens Links overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::LinksModal))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::Links(_))
        ));
        ui.pop_overlay();

        // Click ImagePreview -> opens ImagePreview overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::ImagePreview))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::ImagePreview(_))
        ));
        ui.pop_overlay();

        // Click DensityToggle -> toggles density mode
        let prev_density = ui.density;
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::DensityToggle))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert_ne!(ui.density, prev_density);

        // Click Settings -> opens Settings overlay
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::Settings))
            .unwrap();
        dispatch(
            Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(
            ui.overlays.last(),
            Some(crate::ui::overlays::Overlay::Settings(_))
        ));
        ui.pop_overlay();
    }

    #[tokio::test]
    async fn inspector_markdown_frontmatter_math_footnotes_table_br() {
        let md = "\
---
title: Quarterly Spec
tags: [track-c, markdown]
---

# Overview

See <a href=\"https://contoso.sharepoint.com/spec\">SharePoint Spec</a> and note[^1].

$$
a
+b
$$

| Feature | Notes |
| :--- | :--- |
| **Bold** `code`<br>Line2 | Multi-line cell |

[^1]: Footnote explanation body.
";

        // 1. Direct `markup::render_markdown` checks for multiline math, multiline table cell,
        //    style retention, footnotes, and zero raw markup leakage.
        let theme = crate::ui::theme::Theme::midnight_dark();
        let rendered_lines = markup::render_markdown(md, 80, &theme, false);
        let plain: String = rendered_lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(plain.contains("title: Quarterly Spec"), "{plain}");
        assert!(plain.contains("tags: [track-c, markdown]"), "{plain}");
        assert!(plain.contains("SharePoint Spec"), "{plain}");
        assert!(plain.contains("[^1]"), "{plain}");
        assert!(plain.contains("Footnote explanation body."), "{plain}");
        assert!(plain.contains("┌─ math"), "{plain}");
        assert!(plain.contains("Bold"), "{plain}");
        assert!(plain.contains("code"), "{plain}");
        assert!(plain.contains("Line2"), "{plain}");

        assert!(
            !plain.contains("---"),
            "raw frontmatter --- leaked:\n{plain}"
        );
        assert!(!plain.contains("<br"), "raw <br> leaked:\n{plain}");
        assert!(!plain.contains("<a href"), "raw <a href> leaked:\n{plain}");
        assert!(!plain.contains("$$"), "raw $$ leaked:\n{plain}");

        let math_a_line = rendered_lines
            .iter()
            .position(|l| l.to_string().contains("│ a"))
            .expect("expected math line `a`");
        let math_b_line = rendered_lines
            .iter()
            .position(|l| l.to_string().contains("│ +b"))
            .expect("expected math line `+b`");
        assert!(
            math_b_line > math_a_line,
            "multiline DisplayMath must render on separate lines:\n{plain}"
        );

        let cell_bold_line = rendered_lines
            .iter()
            .position(|l| l.to_string().contains("Bold"))
            .expect("expected table cell Bold line");
        let cell_line2_line = rendered_lines
            .iter()
            .position(|l| l.to_string().contains("Line2"))
            .expect("expected table cell Line2 line");
        assert!(
            cell_line2_line > cell_bold_line,
            "table cell <br> must split onto a second row:\n{plain}"
        );
        let has_bold_in_cell = rendered_lines[cell_bold_line].spans.iter().any(|s| {
            s.content.contains("Bold")
                && s.style
                    .add_modifier
                    .contains(ratatui::style::Modifier::BOLD)
        });
        assert!(has_bold_in_cell, "table cell must preserve BOLD style");

        // 2. Full end-to-end Inspector rendering via `CachedMarkupPreview`.
        let (mut app, mut ui, _rx) = build_test_app_and_ui();
        let md_item = DriveItem {
            id: "md-ssot-1".into(),
            drive_id: "d1".into(),
            name: "SPEC.md".into(),
            size: md.len() as u64,
            ..Default::default()
        };
        app.current_items = vec![md_item.clone()];
        app.active_selected_id = Some(md_item.id.clone());
        app.set_text_preview(md_item.effective_drive_id(), &md_item.id, md.to_string());

        let mut hitmap = HitMap::new();
        let screen = render_inspector_to_string(&app, &mut ui, &mut hitmap, 90, 48);
        assert!(screen.contains("title: Quarterly Spec"), "{screen}");
        assert!(screen.contains("SharePoint Spec"), "{screen}");
        assert!(screen.contains("┌─ math"), "{screen}");
        assert!(screen.contains("│ a"), "{screen}");
        assert!(screen.contains("│ +b"), "{screen}");
        assert!(screen.contains("Line2"), "{screen}");
        assert!(screen.contains("Footnote explanation body."), "{screen}");
        assert!(
            !screen.contains("---"),
            "inspector leaked raw ---:\n{screen}"
        );
        assert!(
            !screen.contains("<br"),
            "inspector leaked raw <br>:\n{screen}"
        );
        assert!(
            !screen.contains("<a href"),
            "inspector leaked raw <a href>:\n{screen}"
        );
    }

    fn render_list_to_string(app: &AppState, ui: &mut UiState, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw_list(frame, area, app, ui, &mut hitmap);
            })
            .expect("draw");
        let buf = terminal.backend().buffer();
        let mut lines = Vec::with_capacity(height as usize);
        for y in 0..height {
            let mut row = String::new();
            for x in 0..width {
                row.push_str(buf[(x, y)].symbol());
            }
            lines.push(row);
        }
        lines.join("\n")
    }

    fn collapse_ws(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[tokio::test]
    async fn drive_view_32_col_empty_folder_and_unselected_notices_wrap_without_clipping() {
        let (mut app, mut ui, _rx) = build_test_app_and_ui();
        app.active_source = crate::ui::app::ActiveViewSource::Drive {
            drive_id: "d1".into(),
            label: "Docs".into(),
        };
        app.current_items.clear();
        app.loading_folder = false;

        // 1. Empty folder notice at 32 cols must wrap across multiple rows without clipping.
        let list_screen = render_list_to_string(&app, &mut ui, 32, 12);
        let list_norm = collapse_ws(&list_screen);
        assert!(
            list_norm.contains("(Empty folder — press Ctrl+F to upload or n to create a folder)"),
            "empty folder notice clipped at 32 cols:\n{list_screen}"
        );

        // 2. Unselected inspector notice at 32 cols must wrap without clipping.
        app.active_selected_id = None;
        let mut hitmap = HitMap::new();
        let insp_screen = render_inspector_to_string(&app, &mut ui, &mut hitmap, 32, 12);
        let insp_norm = collapse_ws(&insp_screen);
        assert!(
            insp_norm.contains(
                "Select a file or folder to inspect metadata, preview images, or read text"
            ),
            "unselected inspector notice clipped at 32 cols:\n{insp_screen}"
        );
    }

    #[tokio::test]
    async fn drive_view_32_col_file_rows_never_exceed_area_width() {
        let (mut app, mut ui, _rx) = build_test_app_and_ui();
        app.active_source = crate::ui::app::ActiveViewSource::Drive {
            drive_id: "d1".into(),
            label: "Docs".into(),
        };

        let items = vec![
            DriveItem {
                id: "f-ascii".into(),
                drive_id: "d1".into(),
                name: "Quarterly_Financial_Review_2026_Final.pdf".into(),
                size: 1_572_864,
                last_modified_at: Some("2026-11-25T10:30:00Z".into()),
                ..Default::default()
            },
            DriveItem {
                id: "f-cjk".into(),
                drive_id: "d1".into(),
                name: "2026년_분기별_매출_보고서_최종본.xlsx".into(),
                size: 48_128,
                last_modified_at: Some("2026-11-25T10:30:00Z".into()),
                ..Default::default()
            },
            DriveItem {
                id: "d-folder".into(),
                drive_id: "d1".into(),
                name: "프로젝트_설계_문서함".into(),
                is_folder: true,
                child_count: Some(128),
                last_modified_at: Some("2026-11-25T10:30:00Z".into()),
                ..Default::default()
            },
            DriveItem {
                id: "f-short".into(),
                drive_id: "d1".into(),
                name: "a.txt".into(),
                size: 42,
                last_modified_at: None,
                ..Default::default()
            },
        ];

        // Width invariant across narrow, boundary, and wide widths
        for item in &items {
            for width in [8usize, 12, 20, 32, 39, 40, 54, 100] {
                let line = build_file_row_line(
                    item,
                    width,
                    Style::default(),
                    Style::default(),
                    Style::default(),
                );
                assert!(
                    line.width() <= width,
                    "item `{}` exceeded width {width}: got {} (`{}`)",
                    item.name,
                    line.width(),
                    line
                );
            }
        }

        // At 32 cols: date_str is omitted, size_str remains cleanly visible inside 32 cols
        app.current_items = items;
        ui.density = DensityMode::Compact;
        let narrow_screen = render_list_to_string(&app, &mut ui, 32, 12);
        assert!(narrow_screen.contains("1.5 MiB"), "{narrow_screen}");
        assert!(narrow_screen.contains("47.0 KiB"), "{narrow_screen}");
        assert!(narrow_screen.contains("128 items"), "{narrow_screen}");
        assert!(narrow_screen.contains("42 B"), "{narrow_screen}");
        assert!(
            !narrow_screen.contains("2026-11-25"),
            "date should be omitted at width < 40:\n{narrow_screen}"
        );

        // At 54 cols: both size and date render without clipping
        let wide_screen = render_list_to_string(&app, &mut ui, 54, 12);
        assert!(wide_screen.contains("1.5 MiB"), "{wide_screen}");
        assert!(wide_screen.contains("2026-11-25"), "{wide_screen}");
    }

    #[tokio::test]
    async fn drive_view_raw_preview_600_lines_appends_explicit_omission_banner() {
        let content_600: String = (1..=600)
            .map(|i| format!("line-{i:03}"))
            .collect::<Vec<_>>()
            .join("\n");

        // 1. Plain text file at 32 cols scrolled to bottom: line-500 visible, line-501 absent,
        //    explicit omission banner with remaining count (100) present and unwrapped-lossless.
        let (mut app, mut ui, _rx) = build_test_app_and_ui();
        let txt_item = DriveItem {
            id: "txt-600".into(),
            drive_id: "d1".into(),
            name: "server.log".into(),
            size: content_600.len() as u64,
            ..Default::default()
        };
        app.current_items = vec![txt_item.clone()];
        app.active_selected_id = Some(txt_item.id.clone());
        app.set_text_preview(
            txt_item.effective_drive_id(),
            &txt_item.id,
            content_600.clone(),
        );

        ui.inspector_scroll.offset = usize::MAX;
        let mut hitmap = HitMap::new();
        let txt_screen = render_inspector_to_string(&app, &mut ui, &mut hitmap, 32, 20);
        let txt_norm = collapse_ws(&txt_screen);
        assert!(txt_norm.contains("line-500"), "{txt_screen}");
        assert!(!txt_norm.contains("line-501"), "{txt_screen}");
        assert!(
            txt_norm.contains("… (100 more lines omitted — press 'o' or download for full file)"),
            "expected explicit omission banner for 600-line plain text:\n{txt_screen}"
        );

        // 2. Markdown file in Raw mode (`render_markup = false`) at 32 cols also shows banner.
        let md_item = DriveItem {
            id: "md-600".into(),
            drive_id: "d1".into(),
            name: "SPEC.md".into(),
            size: content_600.len() as u64,
            ..Default::default()
        };
        app.current_items = vec![md_item.clone()];
        app.active_selected_id = Some(md_item.id.clone());
        app.set_text_preview(md_item.effective_drive_id(), &md_item.id, content_600);
        ui.render_markup = false;
        ui.inspector_scroll.offset = usize::MAX;

        let mut md_hitmap = HitMap::new();
        let md_screen = render_inspector_to_string(&app, &mut ui, &mut md_hitmap, 32, 20);
        let md_norm = collapse_ws(&md_screen);
        assert!(md_norm.contains("line-500"), "{md_screen}");
        assert!(!md_norm.contains("line-501"), "{md_screen}");
        assert!(
            md_norm.contains("… (100 more lines omitted — press 'o' or download for full file)"),
            "expected explicit omission banner for 600-line raw markdown:\n{md_screen}"
        );

        // 3. Exactly 500 lines must NOT append an omission banner.
        let content_500: String = (1..=500)
            .map(|i| format!("line-{i:03}"))
            .collect::<Vec<_>>()
            .join("\n");
        let exact_item = DriveItem {
            id: "txt-500".into(),
            drive_id: "d1".into(),
            name: "exact.txt".into(),
            size: content_500.len() as u64,
            ..Default::default()
        };
        app.current_items = vec![exact_item.clone()];
        app.active_selected_id = Some(exact_item.id.clone());
        app.set_text_preview(exact_item.effective_drive_id(), &exact_item.id, content_500);
        ui.inspector_scroll.offset = usize::MAX;

        let mut exact_hitmap = HitMap::new();
        let exact_screen = render_inspector_to_string(&app, &mut ui, &mut exact_hitmap, 32, 20);
        let exact_norm = collapse_ws(&exact_screen);
        assert!(exact_norm.contains("line-500"), "{exact_screen}");
        assert!(
            !exact_norm.contains("more lines omitted"),
            "500-line file must not show omission banner:\n{exact_screen}"
        );
    }
}
