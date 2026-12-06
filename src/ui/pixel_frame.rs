//! Frame drawing and terminal pixel-graphics placement reconciliation,
//! backed by `bitefoundry_media::pixel_layer` and `bitefoundry_tui_chrome::guard`.

use std::borrow::Cow;
use std::io::{self, BufWriter, Stdout};
use std::sync::Arc;

use anyhow::Result;
use bitefoundry_media::pixel_layer::{
    mark_always_update_rects, parse_pixel_key, reconcile_and_emit_pixels, PixelLayerTracker,
};
use bitefoundry_tui_chrome::{is_safe_terminal_area, SafeCursorBackend, SyncGuard};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Position, Rect};
use ratatui::Terminal;

use crate::img_preview::{self, ActivePixelGraphic};
use crate::ui::{
    self,
    app::{AppState, UiState},
    overlays::Overlay,
};

pub const TERMINAL_WRITE_BUFFER: usize = 64 * 1024;
pub type TuiBackend = SafeCursorBackend<CrosstermBackend<BufWriter<Stdout>>>;

#[derive(Default)]
pub struct DrawState {
    pub pixel_tracker: PixelLayerTracker,
    last_inspector_area: Rect,
}

enum DeferredPixel {
    Direct(Arc<str>),
    Cached {
        base_key: String,
        crop: Option<(u16, u16, u16, u16)>,
    },
}

/// Overlay Z-order guard: blocks inline pixel graphics whenever any modal overlay is active,
/// allows modal image pixels only when `ImagePreview` is top-most, and allows inline HTML
/// pixels (`html:...`) only when `HtmlPreview` is top-most.
pub(crate) fn pixel_graphics_allowed_for_overlays(overlays: &[Overlay], cache_key: &str) -> bool {
    match overlays.last() {
        None => true,
        Some(Overlay::ImagePreview(_)) => {
            !cache_key.starts_with("inline:") && !cache_key.starts_with("html:")
        }
        Some(Overlay::HtmlPreview(_)) => cache_key.starts_with("html:"),
        Some(_) => false,
    }
}

/// Evaluates whether a pending pixel graphic fits cleanly inside its visible region and above the
/// bottom status row (`term_height - 1`).
pub(crate) fn evaluate_pixel_placement(
    cache_key: &str,
    mut rect: Rect,
    (rendered_cols, rendered_rows): (u16, u16),
    inspector_area: Rect,
    inspector_scroll_y: u16,
    (term_width, term_height): (u16, u16),
) -> std::result::Result<Rect, Option<(u16, u16)>> {
    let is_inline = cache_key.starts_with("inline:");
    let (avail_w, avail_h) = if is_inline {
        let header_rows = crate::ui::drive_view::inspector_header_rows(inspector_area);
        let body_y = inspector_area.y.saturating_add(header_rows);
        let body_bottom = body_y.saturating_add(inspector_area.height.saturating_sub(header_rows));
        if inspector_scroll_y > 0 {
            if rect.y < body_y.saturating_add(inspector_scroll_y) {
                return Err(None);
            }
            rect.y = rect.y.saturating_sub(inspector_scroll_y);
        }
        if rect.y >= body_bottom {
            return Err(None);
        }
        (
            inspector_area.width.saturating_sub(2),
            body_bottom.saturating_sub(rect.y),
        )
    } else {
        (rect.width, rect.height)
    };

    let fit_w = avail_w.min(term_width.saturating_sub(rect.x));
    let fit_h = avail_h.min(term_height.saturating_sub(1).saturating_sub(rect.y));
    let min_h = if cache_key.starts_with("html:") { 1 } else { 2 };
    if fit_w < 4 || fit_h < min_h || rendered_cols == 0 || rendered_rows == 0 {
        return Err(None);
    }
    if rendered_cols > fit_w || rendered_rows > fit_h {
        return Err(is_inline.then_some((fit_w, fit_h)));
    }
    Ok(Rect::new(rect.x, rect.y, rendered_cols, rendered_rows))
}

pub fn draw_frame(
    terminal: &mut Terminal<TuiBackend>,
    app: &mut AppState,
    ui: &mut UiState,
    draw_state: &mut DrawState,
) -> Result<()> {
    let size = terminal.size()?;
    if !is_safe_terminal_area(Rect::new(0, 0, size.width, size.height)) {
        return Ok(());
    }

    let sync_guard = SyncGuard::begin()?;
    terminal.autoresize()?;
    let cursor_pos = {
        let mut frame = terminal.get_frame();
        ui::draw(&mut frame, app, ui)
    };

    if ui.inspector_scroll.area != draw_state.last_inspector_area {
        draw_state.last_inspector_area = ui.inspector_scroll.area;
        if ui.inspector_scroll.area.width > 0 && ui.inspector_scroll.area.height > 0 {
            app.rendered_images.retain(|k, _| !k.starts_with("inline:"));
            app.ensure_inspector_loaded(ui);
        }
    }

    let mut desired: Vec<ActivePixelGraphic> = Vec::new();
    let mut sources: Vec<DeferredPixel> = Vec::new();
    let mut redecode: Vec<(String, u16, u16)> = Vec::new();
    let body_h = crate::ui::drive_view::inspector_body_height(ui.inspector_scroll.area);
    let insp_scroll_y = ui
        .inspector_scroll
        .offset
        .min(ui.inspector_scroll.total_lines.saturating_sub(body_h)) as u16;

    for pending in std::mem::take(&mut ui.pending_pixel_graphics) {
        if !pixel_graphics_allowed_for_overlays(&ui.overlays, &pending.cache_key) {
            continue;
        }
        let (base_key, crop) = parse_pixel_key(&pending.cache_key).as_tuple();
        let resolved = if let Some(p) = pending.payload {
            let len = p.len();
            Some((
                pending.protocol,
                pending.rect.width,
                pending.rect.height,
                len,
                DeferredPixel::Direct(p),
            ))
        } else if let Some(img) = app.rendered_images.get(base_key) {
            match crop {
                Some((sx, sy, vw, vh)) => img.viewport_pixel_dims(sx, sy, vw, vh).map(|(w, h)| {
                    (
                        img.protocol,
                        w,
                        h,
                        img.pixel_payload.as_deref().map_or(0, str::len),
                        DeferredPixel::Cached {
                            base_key: base_key.to_string(),
                            crop,
                        },
                    )
                }),
                None => img.pixel_payload.as_deref().map(|p| {
                    (
                        img.protocol,
                        img.cols,
                        img.rows,
                        p.len(),
                        DeferredPixel::Cached {
                            base_key: base_key.to_string(),
                            crop: None,
                        },
                    )
                }),
            }
        } else {
            None
        };
        let Some((protocol, cols, rows, payload_len, source)) = resolved else {
            continue;
        };
        match evaluate_pixel_placement(
            &pending.cache_key,
            pending.rect,
            (cols, rows),
            ui.inspector_scroll.area,
            insp_scroll_y,
            (ui.term_width, ui.term_height),
        ) {
            Ok(rect) => {
                desired.push(ActivePixelGraphic {
                    cache_key: pending.cache_key,
                    rect,
                    protocol,
                    cols,
                    rows,
                    payload_len,
                });
                sources.push(source);
            }
            Err(Some((fw, fh))) => redecode.push((base_key.to_string(), fw, fh)),
            Err(None) => {}
        }
    }

    for (cache_key, fw, fh) in redecode {
        app.rendered_images.remove(&cache_key);
        if let Some(item) = app
            .active_item()
            .filter(|i| app.inline_image_cache_key(i) == cache_key)
        {
            let bg = img_preview::color_to_rgb(
                ui.theme.bg_canvas,
                img_preview::color_to_rgb(ui.theme.bg_elevated, (18, 20, 26)),
            );
            app.request_image_decode(
                &item,
                cache_key,
                img_preview::FitBox::fixed(fw, fh),
                bg,
                ui.graphics_caps,
            );
        }
    }

    let term_size = (ui.term_width, ui.term_height);
    let mut pixel_out = BufWriter::with_capacity(TERMINAL_WRITE_BUFFER, io::stdout());
    let outcome = reconcile_and_emit_pixels(
        &mut draw_state.pixel_tracker,
        &mut pixel_out,
        &desired,
        term_size,
        |_out, plan| {
            if plan.erase_and_redraw {
                mark_always_update_rects(terminal.current_buffer_mut(), &plan.erase_rects);
            }
            terminal.apply_buffer_with_cursor(cursor_pos.map(|(x, y)| Position::new(x, y)))?;
            terminal.backend_mut().flush()
        },
        |idx, _| match &sources[idx] {
            DeferredPixel::Direct(p) => Some(Cow::Borrowed(&**p)),
            DeferredPixel::Cached { base_key, crop } => {
                app.rendered_images
                    .get(base_key)
                    .and_then(|img| match *crop {
                        Some((sx, sy, vw, vh)) => img
                            .viewport_pixel_payload_cow(sx, sy, vw, vh)
                            .map(|(p, _, _)| p),
                        None => img.pixel_payload.as_deref().map(Cow::Borrowed),
                    })
            }
        },
    )?;

    if outcome.plan.emit_desired && !outcome.committed.is_empty() {
        if let Some((cx, cy)) = cursor_pos {
            terminal.show_cursor()?;
            terminal.set_cursor_position((cx, cy))?;
            terminal.backend_mut().flush()?;
        }
    }

    sync_guard.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::DriveItem;
    use crate::ui::overlays::image_preview::ImagePreviewOverlay;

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
        assert!(pixel_graphics_allowed_for_overlays(&[], "inline:d1:img1"));
        let only_img = vec![Overlay::ImagePreview(modal.clone())];
        assert!(pixel_graphics_allowed_for_overlays(
            &only_img,
            "modal:d1:img1:80x24:sixel"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &only_img,
            "inline:d1:img1"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &[Overlay::command_palette()],
            "inline:d1:img1"
        ));
        let stacked = vec![
            Overlay::ImagePreview(modal),
            Overlay::confirm("Quit?", None),
        ];
        assert!(!pixel_graphics_allowed_for_overlays(
            &stacked,
            "modal:d1:img1:80x24:sixel"
        ));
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
    }

    #[test]
    fn test_oversized_inline_image_suppressed_and_requests_exact_redecode() {
        let insp = Rect::new(60, 0, 50, 25);
        let rect = Rect::new(61, 18, 40, 7);
        assert_eq!(
            evaluate_pixel_placement("inline:d1:i1", rect, (40, 12), insp, 0, (120, 26)),
            Err(Some((48, 7)))
        );
        assert_eq!(
            evaluate_pixel_placement("inline:d1:i1", rect, (40, 7), insp, 0, (120, 26)),
            Ok(rect)
        );
        assert_eq!(
            evaluate_pixel_placement(
                "inline:d1:i1",
                Rect::new(61, 10, 40, 7),
                (40, 7),
                insp,
                12,
                (120, 26)
            ),
            Err(None)
        );
        assert_eq!(
            evaluate_pixel_placement(
                "inline:d1:i1",
                Rect::new(61, 24, 40, 1),
                (40, 7),
                insp,
                0,
                (120, 26)
            ),
            Err(None)
        );
    }

    #[test]
    fn erase_repaint_covers_the_sixel_erase_extent() {
        use ratatui::buffer::{Buffer, CellDiffOption};
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 6));
        buf[(6, 2)].set_diff_option(CellDiffOption::Skip);
        mark_always_update_rects(&mut buf, &[Rect::new(3, 1, 3, 2)]);
        // The terminal erase blanks +2 columns right and +2 rows below the graphic; the repaint
        // also takes one column left for a wide glyph and keeps the existing `Skip` cell.
        for y in 0..6 {
            for x in 0..10 {
                let expected = if (x, y) == (6, 2) {
                    CellDiffOption::Skip
                } else if (2..8).contains(&x) && (1..5).contains(&y) {
                    CellDiffOption::AlwaysUpdate
                } else {
                    CellDiffOption::None
                };
                assert_eq!(buf[(x, y)].diff_option, expected, "cell ({x}, {y})");
            }
        }
    }
}
