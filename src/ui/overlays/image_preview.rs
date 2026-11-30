//! Full-screen HD inline terminal image preview modal (`v` / `Alt+v`),
//! backed by `bitefoundry_tui_preview::image_preview`.

use bitefoundry_tui_preview::{
    clamp_zoom_pct, compute_image_viewport, draw_image_preview_modal, ImagePreviewState,
    ImageRenderContext, DEFAULT_ZOOM_PCT, ZOOM_STEP_PCT,
};
use ratatui::{layout::Rect, Frame};

use crate::{
    img_preview::{FitBox, TerminalImageProtocol},
    models::DriveItem,
    ui::{
        action::Action,
        app::{AppState, PendingPixelGraphic, UiState},
        hitmap::{ButtonId, HitMap, HitTarget, ScrollId},
        overlays::OverlayOutcome,
    },
};

#[derive(Debug, Clone)]
pub struct ImagePreviewOverlay {
    pub items: Vec<DriveItem>,
    pub index: usize,
    /// Zoom percentage (`25..=300`, default `100`).
    pub zoom_pct: u16,
    pub scroll_y: u16,
    pub scroll_x: u16,
    pub error: Option<String>,
}

impl ImagePreviewOverlay {
    pub fn from_folder_items(
        all_items: &[DriveItem],
        active_item_id: Option<&str>,
    ) -> Option<Self> {
        let images: Vec<DriveItem> = all_items.iter().filter(|i| i.is_image()).cloned().collect();
        if images.is_empty() {
            return None;
        }
        let start = active_item_id
            .and_then(|id| images.iter().position(|i| i.id == id))
            .unwrap_or(0);
        Some(Self {
            items: images,
            index: start,
            zoom_pct: DEFAULT_ZOOM_PCT,
            scroll_y: 0,
            scroll_x: 0,
            error: None,
        })
    }

    pub fn current(&self) -> Option<&DriveItem> {
        self.items.get(self.index)
    }

    pub fn modal_rect(area: Rect) -> Rect {
        ImagePreviewState::modal_rect(area)
    }

    pub fn viewport_dimensions(term_width: u16, term_height: u16) -> (u16, u16) {
        let (cols, rows) =
            ImagePreviewState::viewport_dimensions(Rect::new(0, 0, term_width, term_height));
        // Reserve 1 column for the vertical scrollbar so tall images at 100% zoom don't trigger
        // a 1-column horizontal scrollbar.
        (cols.saturating_sub(1).max(12), rows)
    }

    pub fn fit_box(&self, term_width: u16, term_height: u16) -> FitBox {
        let (view_cols, view_rows) = Self::viewport_dimensions(term_width, term_height);
        FitBox::scrollable(view_cols, view_rows, self.zoom_pct)
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        match action {
            Action::CloseOverlay
            | Action::OpenImagePreview
            | Action::Input('q')
            | Action::Input('v') => OverlayOutcome::Close,
            Action::Quit | Action::QuitConfirm | Action::LoadPreviewImage => {
                OverlayOutcome::NotHandled
            }
            Action::MoveUp | Action::Input('k') => {
                self.scroll_y = self.scroll_y.saturating_sub(2);
                OverlayOutcome::Handled
            }
            Action::MoveDown | Action::Input('j') => {
                self.scroll_y = self.scroll_y.saturating_add(2);
                OverlayOutcome::Handled
            }
            Action::ScrollPageUp => {
                self.scroll_y = self.scroll_y.saturating_sub(10);
                OverlayOutcome::Handled
            }
            Action::ScrollPageDown => {
                self.scroll_y = self.scroll_y.saturating_add(10);
                OverlayOutcome::Handled
            }
            Action::CursorHome | Action::ScrollTop | Action::Input('g') => {
                self.scroll_y = 0;
                self.scroll_x = 0;
                OverlayOutcome::Handled
            }
            Action::CursorEnd | Action::ScrollBottom | Action::Input('G') => {
                self.scroll_y = u16::MAX;
                OverlayOutcome::Handled
            }
            Action::Input('h') => {
                self.scroll_x = self.scroll_x.saturating_sub(4);
                OverlayOutcome::Handled
            }
            Action::Input('l') => {
                self.scroll_x = self.scroll_x.saturating_add(4);
                OverlayOutcome::Handled
            }
            Action::MouseScroll { delta, .. } => {
                if *delta < 0 {
                    self.scroll_y = self.scroll_y.saturating_sub((-*delta) as u16);
                } else {
                    self.scroll_y = self.scroll_y.saturating_add(*delta as u16);
                }
                OverlayOutcome::Handled
            }
            Action::CursorRight | Action::Input(']') => {
                if !self.items.is_empty() {
                    self.index = (self.index + 1) % self.items.len();
                    self.scroll_y = 0;
                    self.scroll_x = 0;
                    self.error = None;
                }
                OverlayOutcome::Dispatch(Action::LoadPreviewImage)
            }
            Action::CursorLeft | Action::Input('[') => {
                if !self.items.is_empty() {
                    self.index = (self.index + self.items.len() - 1) % self.items.len();
                    self.scroll_y = 0;
                    self.scroll_x = 0;
                    self.error = None;
                }
                OverlayOutcome::Dispatch(Action::LoadPreviewImage)
            }
            Action::Input('+') | Action::Input('=') => {
                self.zoom_pct = clamp_zoom_pct(self.zoom_pct.saturating_add(ZOOM_STEP_PCT));
                OverlayOutcome::Dispatch(Action::LoadPreviewImage)
            }
            Action::Input('-') => {
                self.zoom_pct = clamp_zoom_pct(self.zoom_pct.saturating_sub(ZOOM_STEP_PCT));
                self.scroll_y = 0;
                self.scroll_x = 0;
                OverlayOutcome::Dispatch(Action::LoadPreviewImage)
            }
            Action::Input('0') => {
                self.zoom_pct = DEFAULT_ZOOM_PCT;
                self.scroll_y = 0;
                self.scroll_x = 0;
                OverlayOutcome::Dispatch(Action::LoadPreviewImage)
            }
            Action::MouseZoom { delta } => {
                if *delta > 0 {
                    self.zoom_pct = clamp_zoom_pct(self.zoom_pct.saturating_add(ZOOM_STEP_PCT));
                } else if *delta < 0 {
                    self.zoom_pct = clamp_zoom_pct(self.zoom_pct.saturating_sub(ZOOM_STEP_PCT));
                    self.scroll_y = 0;
                    self.scroll_x = 0;
                }
                OverlayOutcome::Dispatch(Action::LoadPreviewImage)
            }
            Action::Input('p') => OverlayOutcome::Dispatch(Action::CycleImageProtocol),
            Action::Input('d') | Action::DownloadSelected => {
                OverlayOutcome::Dispatch(Action::DownloadPreviewImage)
            }
            _ => OverlayOutcome::Handled,
        }
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        app: &AppState,
        ui: &mut UiState,
        hitmap: &mut HitMap,
    ) {
        let name = self.current().map(|i| i.name.as_str()).unwrap_or("Image");
        let mut preview = ImagePreviewState::new(name, self.index, self.items.len())
            .with_protocol(ui.graphics_caps.protocol);
        preview.zoom_pct = self.zoom_pct;
        preview.pan_x = self.scroll_x;
        preview.pan_y = self.scroll_y;

        let (cols, rows) = Self::viewport_dimensions(area.width, area.height);
        let (key, rendered_opt, err_opt) = if let Some(cur) = self.current() {
            let rev_key = crate::ui::chrome::item_revision_key(cur);
            let k = crate::ui::chrome::modal_image_cache_key(
                cur,
                cols,
                rows,
                self.zoom_pct,
                ui.graphics_caps,
            );
            let err = self.error.clone().or_else(|| {
                app.preview_errors
                    .get(&rev_key)
                    .or_else(|| app.preview_errors.get(&cur.id))
                    .cloned()
            });
            let candidate = app.rendered_images.get(&k);
            // Suppress oversized pixel images that lack scroll backing so they never overflow modal borders.
            let safe_rendered = candidate.filter(|img| {
                let is_pixel = img.protocol.is_pixel() && img.pixel_payload.is_some();
                if !is_pixel || img.has_scroll_backing() {
                    return true;
                }
                let modal = Self::modal_rect(area);
                let img_area = Rect::new(
                    modal.x + 1,
                    modal.y + 1,
                    modal.width.saturating_sub(2),
                    modal.height.saturating_sub(3),
                );
                let reserve =
                    !ui.graphics_caps.cell_px_exact && img.protocol == TerminalImageProtocol::Sixel;
                let vp = compute_image_viewport(img_area, img.cols, img.rows, 0, 0, reserve);
                img.cols <= vp.avail_w && img.rows <= vp.avail_h
            });
            (k, safe_rendered, err)
        } else {
            (String::new(), None, self.error.clone())
        };
        preview.set_error(err_opt);

        let ctx = ImageRenderContext::new(&ui.theme.styles, &key, rendered_opt)
            .with_graphics_caps(ui.graphics_caps)
            .with_hovered_pos(ui.hover.pos.map(|p| (p.x, p.y)));
        let mut placements = Vec::new();
        let layout = draw_image_preview_modal(frame, area, &mut preview, &ctx, &mut placements);
        self.scroll_x = preview.pan_x;
        self.scroll_y = preview.pan_y;

        if layout.is_empty() {
            return;
        }
        hitmap.add(layout.modal, HitTarget::OverlayBody);
        for (rect, btn) in [
            (layout.close_button, ButtonId::ConfirmCancel),
            (layout.prev_button, ButtonId::ImagePrev),
            (layout.next_button, ButtonId::ImageNext),
            (layout.zoom_out_button, ButtonId::ImageZoomOut),
            (layout.zoom_in_button, ButtonId::ImageZoomIn),
            (layout.fit_button, ButtonId::ImageZoomFit),
            (layout.protocol_button, ButtonId::ImageProtocol),
        ] {
            if !rect.is_empty() {
                hitmap.add(rect, HitTarget::Button(btn));
            }
        }
        if let Some(geom) = layout.v_scrollbar_geom {
            hitmap.add(
                layout.v_scrollbar,
                HitTarget::Scrollbar {
                    id: ScrollId::ImagePreview,
                    geom,
                },
            );
        }

        let max_safe_bottom = area.bottom().saturating_sub(1);
        for p in placements {
            if p.rect.bottom() <= max_safe_bottom && p.rect.width > 0 && p.rect.height > 0 {
                ui.pending_pixel_graphics.push(PendingPixelGraphic {
                    cache_key: p.cache_key,
                    rect: p.rect,
                    protocol: p.protocol,
                    payload: p.payload,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba, RgbaImage};
    use ratatui::{backend::TestBackend, Terminal};
    use tokio::sync::{mpsc, watch};

    use super::*;
    use crate::{
        auth::AuthManager,
        config::{AppConfig, Persona},
        graph::GraphClient,
        img_preview::{
            decode_and_render_for_protocol, TerminalGraphicsCaps, TerminalImageProtocol,
        },
        storage::Storage,
        sync::{FocusTarget, SyncCommand, SyncController},
        ui::app::UiMsg,
    };

    fn test_app_and_ui() -> (AppState, UiState) {
        let cfg = AppConfig::default();
        let auth = AuthManager::empty_for_test(cfg.clone());
        let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
        let (nudge_tx, _nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
        let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
        let (ui_tx, _ui_rx) = mpsc::unbounded_channel::<UiMsg>();
        let app = AppState::new(
            cfg.clone(),
            Persona::SharePoint,
            auth,
            graph,
            storage,
            sync_ctrl,
            ui_tx,
        );
        let ui = UiState::from_config(&cfg);
        (app, ui)
    }

    fn sample_image_item(id: &str, name: &str) -> DriveItem {
        DriveItem {
            id: id.to_string(),
            drive_id: "d1".to_string(),
            name: name.to_string(),
            mime_type: Some("image/png".to_string()),
            ..Default::default()
        }
    }

    fn make_tall_png(w: u32, h: u32) -> Vec<u8> {
        let img: RgbaImage = ImageBuffer::from_fn(w, h, |x, y| {
            Rgba([
                ((x * 255) / w.max(1)) as u8,
                ((y * 255) / h.max(1)) as u8,
                160,
                255,
            ])
        });
        let mut buf = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn test_modal_surfaces_app_preview_error_instead_of_loading_forever() {
        let (mut app, mut ui) = test_app_and_ui();
        let item = sample_image_item("img-err-1", "broken.png");
        app.preview_errors
            .insert(item.id.clone(), "403 Forbidden".to_string());

        let mut overlay =
            ImagePreviewOverlay::from_folder_items(&[item], Some("img-err-1")).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let mut hitmap = HitMap::default();
        terminal
            .draw(|frame| {
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();

        let rendered_text = buffer_text(&terminal);
        assert!(rendered_text.contains("403 Forbidden"), "{rendered_text}");
        assert!(!rendered_text.contains("Loading image"));
    }

    #[test]
    fn test_modal_pixel_rect_clamps_within_inner_and_above_bottom_row() {
        let (mut app, mut ui) = test_app_and_ui();
        ui.graphics_caps = TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        };
        let item = sample_image_item("img-ok-1", "chart.png");
        let mut overlay =
            ImagePreviewOverlay::from_folder_items(std::slice::from_ref(&item), Some("img-ok-1"))
                .unwrap();
        let area = Rect::new(0, 0, 80, 24);
        let (cols, rows) = ImagePreviewOverlay::viewport_dimensions(area.width, area.height);
        let key = crate::ui::chrome::modal_image_cache_key(
            &item,
            cols,
            rows,
            overlay.zoom_pct,
            ui.graphics_caps,
        );
        let tiny_png = make_tall_png(1, 1);

        let mut fitting =
            crate::img_preview::decode_and_render_halfblocks(&tiny_png, 1, 1, (0, 0, 0)).unwrap();
        fitting.width_px = 400;
        fitting.height_px = 200;
        fitting.cols = cols.min(40);
        fitting.rows = rows.min(12);
        fitting.format_label = "PNG".into();
        fitting.protocol = TerminalImageProtocol::Sixel;
        fitting.lines = Vec::new();
        fitting.pixel_payload = Some("\x1bP0;1;q\"1;1;400;200#0;2;0;0;0\x1b\\".into());
        app.rendered_images.insert(key.clone(), fitting);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut hitmap = HitMap::default();
        terminal
            .draw(|frame| {
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        assert_eq!(ui.pending_pixel_graphics.len(), 1);
        assert!(ui.pending_pixel_graphics[0].rect.bottom() <= area.bottom().saturating_sub(1));

        ui.pending_pixel_graphics.clear();
        let mut oversized =
            crate::img_preview::decode_and_render_halfblocks(&tiny_png, 1, 1, (0, 0, 0)).unwrap();
        oversized.cols = area.width + 10;
        oversized.rows = area.height + 5;
        oversized.protocol = TerminalImageProtocol::Sixel;
        oversized.lines = Vec::new();
        oversized.pixel_payload = Some("\x1bP0;1;q\"1;1;800;600#0;2;0;0;0\x1b\\".into());
        app.rendered_images.insert(key, oversized);
        terminal
            .draw(|frame| {
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        assert!(ui.pending_pixel_graphics.is_empty());
    }

    #[test]
    fn test_modal_tall_image_scroll_clamps_and_emits_crop_for_halfblock_and_sixel() {
        let png = make_tall_png(400, 2000);
        let area = Rect::new(0, 0, 100, 30);

        for proto in [
            TerminalImageProtocol::Halfblock,
            TerminalImageProtocol::Sixel,
        ] {
            let (mut app, mut ui) = test_app_and_ui();
            ui.graphics_caps = TerminalGraphicsCaps {
                protocol: proto,
                cell_px: (8, 16),
                cell_px_exact: true,
            };
            let item = sample_image_item("tall-1", "tall.png");
            let mut overlay =
                ImagePreviewOverlay::from_folder_items(std::slice::from_ref(&item), Some("tall-1"))
                    .unwrap();
            let fit = overlay.fit_box(area.width, area.height);
            let rendered =
                decode_and_render_for_protocol(&png, fit, (25, 25, 25), ui.graphics_caps).unwrap();
            let total_rows = if proto == TerminalImageProtocol::Halfblock {
                rendered.lines.len() as u16
            } else {
                rendered.rows
            };
            let (_, view_rows) = ImagePreviewOverlay::viewport_dimensions(area.width, area.height);
            let expected_max_scroll = total_rows.saturating_sub(view_rows);
            assert!(expected_max_scroll > 0);

            let base_key = crate::ui::chrome::modal_image_cache_key(
                &item,
                fit.view_cols,
                fit.view_rows,
                fit.zoom_pct,
                ui.graphics_caps,
            );
            app.rendered_images.insert(base_key.clone(), rendered);

            let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
            let mut hitmap = HitMap::new();
            terminal
                .draw(|frame| {
                    ui.pending_pixel_graphics.clear();
                    hitmap.clear();
                    overlay.draw(frame, area, &app, &mut ui, &mut hitmap);
                })
                .unwrap();
            assert!(hitmap
                .region_of(HitTarget::Button(ButtonId::ConfirmCancel))
                .is_some());

            if proto == TerminalImageProtocol::Sixel {
                let pg0 = ui
                    .pending_pixel_graphics
                    .first()
                    .expect("expected cropped pixel graphic");
                assert!(pg0.cache_key.starts_with(&format!("{base_key}#crop:0,0,")));
            }

            overlay.handle(&Action::ScrollBottom);
            terminal
                .draw(|frame| {
                    ui.pending_pixel_graphics.clear();
                    hitmap.clear();
                    overlay.draw(frame, area, &app, &mut ui, &mut hitmap);
                })
                .unwrap();
            assert_eq!(overlay.scroll_y, expected_max_scroll);

            overlay.handle(&Action::MouseScroll {
                delta: -3,
                column: 50,
                row: 15,
            });
            assert_eq!(overlay.scroll_y, expected_max_scroll.saturating_sub(3));
        }
    }

    #[test]
    fn test_modal_cycling_and_zoom_dimension_scaling() {
        let items = vec![
            sample_image_item("a", "a.png"),
            sample_image_item("b", "b.jpg"),
            sample_image_item("c", "c.webp"),
        ];
        let mut overlay = ImagePreviewOverlay::from_folder_items(&items, Some("a")).unwrap();
        overlay.error = Some("stale".into());

        assert_eq!(
            overlay.handle(&Action::Input(']')),
            OverlayOutcome::Dispatch(Action::LoadPreviewImage)
        );
        assert_eq!(overlay.index, 1);
        assert!(overlay.error.is_none());

        overlay.handle(&Action::Input('['));
        assert_eq!(overlay.index, 0);
        overlay.handle(&Action::Input('['));
        assert_eq!(overlay.index, 2);

        let base_fit = overlay.fit_box(120, 40);
        assert_eq!(base_fit.zoom_pct, 100);
        overlay.handle(&Action::Input('-'));
        assert_eq!(overlay.zoom_pct, 75);
        overlay.handle(&Action::Input('+'));
        assert_eq!(overlay.zoom_pct, 100);
        overlay.handle(&Action::Input('+'));
        assert_eq!(overlay.zoom_pct, 125);
        overlay.handle(&Action::Input('0'));
        assert_eq!(overlay.zoom_pct, 100);
        assert_eq!(overlay.fit_box(120, 40), base_fit);
    }
}
