use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use super::render_hover_scrollbar;
use crate::{
    models::DriveItem,
    ui::{
        app::{AppState, PendingPixelGraphic, UiState},
        chrome::{wrap_lines_to_width, wrapped_line_count},
        hitmap::{HitMap, HitTarget, ScrollId},
        markup::{self, CachedMarkupPreview, MarkupCacheKey, MarkupKind},
    },
};

/// Maximum number of raw preview lines rendered before appending an explicit truncation banner.
pub(super) const RAW_PREVIEW_LINE_CAP: usize = 500;

pub(super) struct PreviewRenderPlan<'a> {
    pub(super) inline_image_chip: Option<(usize, u16, usize)>,
    pub(super) deferred_pixel_graphic: Option<(
        String,
        usize,
        u16,
        u16,
        crate::img_preview::TerminalImageProtocol,
    )>,
    pub(super) halfblock_lines: Option<&'a [Line<'static>]>,
    pub(super) use_markup_cache: bool,
}

pub(super) fn prepare_inspector_preview<'a>(
    item: &DriveItem,
    markup_kind: Option<MarkupKind>,
    body_area: Rect,
    app: &'a AppState,
    ui: &mut UiState,
    lines: &mut Vec<Line<'static>>,
) -> PreviewRenderPlan<'a> {
    let active_preview_key = AppState::text_preview_key(item.effective_drive_id(), &item.id);
    if !item.is_text_previewable()
        || ui
            .markup_cache
            .as_ref()
            .is_some_and(|cached| cached.key.item_id != active_preview_key)
    {
        ui.markup_cache = None;
    }

    let mut plan = PreviewRenderPlan {
        inline_image_chip: None,
        deferred_pixel_graphic: None,
        halfblock_lines: None,
        use_markup_cache: false,
    };

    if item.is_image() && ui.inline_images {
        prepare_inline_image_preview(item, body_area, app, ui, lines, &mut plan);
    } else if item.is_text_previewable() {
        prepare_text_preview(
            item,
            &active_preview_key,
            markup_kind,
            body_area,
            app,
            ui,
            lines,
            &mut plan,
        );
    } else if item.is_folder {
        lines.push(Line::from(Span::styled(
            " Press Enter to open folder, n to create subfolder, Ctrl+F to upload file, Ctrl+V to paste PNG.",
            ui.theme.muted_style(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            " Binary file — press d to download, s to create share link, o to open in browser.",
            ui.theme.muted_style(),
        )));
    }

    plan
}

fn prepare_inline_image_preview<'a>(
    item: &DriveItem,
    body_area: Rect,
    app: &'a AppState,
    ui: &UiState,
    lines: &mut Vec<Line<'static>>,
    plan: &mut PreviewRenderPlan<'a>,
) {
    let theme = &ui.theme;
    let preview_key = app.inline_image_cache_key(item);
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
        let img_doc_row = wrapped_line_count(lines, body_area.width);
        if rendered.protocol.is_pixel()
            && rendered.pixel_payload.is_some()
            && ui.overlays.is_empty()
        {
            let chip_w = body_area.width.saturating_sub(2).min(rendered.cols);
            if chip_w > 0 && rendered.rows > 0 {
                plan.deferred_pixel_graphic = Some((
                    preview_key,
                    img_doc_row,
                    chip_w,
                    rendered.rows,
                    rendered.protocol,
                ));
                plan.inline_image_chip = Some((img_doc_row, chip_w, rendered.rows as usize));
            }
        } else {
            let chip_h = rendered.lines.len();
            let chip_w = body_area.width.saturating_sub(2).min(rendered.cols.max(1));
            plan.halfblock_lines = Some(rendered.lines.as_slice());
            if chip_w > 0 && chip_h > 0 {
                plan.inline_image_chip = Some((img_doc_row, chip_w, chip_h));
            }
        }
    } else if let Some(err) = app.image_preview_error_for(item) {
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
}

#[allow(clippy::too_many_arguments)]
fn prepare_text_preview(
    item: &DriveItem,
    active_preview_key: &str,
    markup_kind: Option<MarkupKind>,
    body_area: Rect,
    app: &AppState,
    ui: &mut UiState,
    lines: &mut Vec<Line<'static>>,
    plan: &mut PreviewRenderPlan<'_>,
) {
    let theme = &ui.theme;
    if let Some(content) = app.text_preview_for(item) {
        let rendered_mode = markup_kind.is_some() && ui.render_markup;
        let cache_key = MarkupCacheKey::new(
            active_preview_key,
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
        plan.use_markup_cache = true;
    } else if let Some(err) = app.text_preview_error_for(item) {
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
}

pub(super) fn render_inspector_body(
    frame: &mut Frame,
    body_area: Rect,
    prefix_lines: Vec<Line<'static>>,
    plan: PreviewRenderPlan<'_>,
    ui: &mut UiState,
    hitmap: &mut HitMap,
) {
    let wrapped_prefix = wrap_lines_to_width(prefix_lines, body_area.width);
    let body_slice: &[Line<'static>] = if plan.use_markup_cache {
        ui.markup_cache
            .as_ref()
            .map_or(&[], |c| c.wrapped_lines.as_slice())
    } else if let Some(hb) = plan.halfblock_lines {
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

    if let Some((preview_key, img_doc_row, chip_w, img_rows, protocol)) =
        plan.deferred_pixel_graphic
    {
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

    if let Some((img_doc_row, chip_w, chip_h)) = plan.inline_image_chip {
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
