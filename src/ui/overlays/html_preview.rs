//! Full-screen interactive HTML & Markdown viewer overlay (`v` on `.html`/`.htm`/`.xhtml`),
//! backed by `bitefoundry_tui_preview::html_preview`.

use std::ops::{Deref, DerefMut};

use bitefoundry_html::{ContentKind, HtmlTheme};
use bitefoundry_tui_preview::{
    draw_html_preview_modal, mask_pixel_cells, HtmlPreviewLayout, HtmlPreviewOutcome,
    HtmlPreviewState, HtmlRenderContext, HtmlThemeExt,
};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::Rect,
    Frame,
};

use crate::ui::{
    action::Action,
    app::{AppState, PendingPixelGraphic, UiState},
    hitmap::{ButtonId, HitMap, HitTarget},
    overlays::OverlayOutcome,
    theme::Theme,
};

#[derive(Debug)]
pub struct HtmlPreviewOverlay {
    pub drive_id: Option<String>,
    pub item_id: Option<String>,
    pub revision: Option<String>,
    pub title: String,
    pub state: HtmlPreviewState,
    pub viewport: Rect,
    pub max_scroll_y: u16,
    last_layout: HtmlPreviewLayout,
}

impl Deref for HtmlPreviewOverlay {
    type Target = HtmlPreviewState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl DerefMut for HtmlPreviewOverlay {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

impl HtmlPreviewOverlay {
    fn from_state(title: String, state: HtmlPreviewState, item_id: Option<String>) -> Self {
        Self {
            drive_id: None,
            item_id,
            revision: None,
            title,
            state,
            viewport: Rect::default(),
            max_scroll_y: 0,
            last_layout: HtmlPreviewLayout::default(),
        }
    }

    pub fn new(title: impl Into<String>, raw_html: String, item_id: Option<String>) -> Self {
        let title_str = title.into();
        let state = HtmlPreviewState::new(Some(title_str.clone()), raw_html);
        Self::from_state(title_str, state, item_id)
    }

    pub fn new_markdown(title: impl Into<String>, raw_md: String, item_id: Option<String>) -> Self {
        let title_str = title.into();
        let state = HtmlPreviewState::new_markdown(Some(title_str.clone()), raw_md);
        Self::from_state(title_str, state, item_id)
    }

    pub fn from_content(
        title: impl Into<String>,
        kind: ContentKind,
        raw: String,
        item_id: Option<String>,
    ) -> Self {
        let title_str = title.into();
        let state = HtmlPreviewState::from_content(Some(title_str.clone()), kind, raw);
        Self::from_state(title_str, state, item_id)
    }

    pub fn with_source(mut self, drive_id: impl Into<String>, revision: impl Into<String>) -> Self {
        self.drive_id = Some(drive_id.into());
        self.revision = Some(revision.into());
        self
    }

    pub fn replace_html(
        &mut self,
        title: impl Into<String>,
        raw_html: String,
        revision: Option<String>,
    ) {
        let mode = self.state.mode();
        let title_str = title.into();
        let mut state = HtmlPreviewState::new(Some(title_str.clone()), raw_html);
        state.set_mode(mode);
        self.title = title_str;
        self.state = state;
        if revision.is_some() {
            self.revision = revision;
        }
    }

    pub fn is_editing_input(&self) -> bool {
        self.state.is_editing_input()
    }

    pub fn modal_rect(area: Rect) -> Rect {
        HtmlPreviewState::modal_rect(area)
    }

    pub fn html_theme(theme: &Theme) -> HtmlTheme {
        HtmlTheme::from_semantic(&theme.styles)
    }

    fn map_outcome(&self, outcome: HtmlPreviewOutcome) -> OverlayOutcome {
        match outcome {
            HtmlPreviewOutcome::Close => OverlayOutcome::Close,
            HtmlPreviewOutcome::OpenInBrowser => {
                OverlayOutcome::Dispatch(Action::ServeHtmlInBrowser {
                    title: self.title.clone(),
                    html: self.state.serve_html(),
                })
            }
            HtmlPreviewOutcome::OpenUrl(url) => OverlayOutcome::Dispatch(Action::OpenUrl(url)),
            HtmlPreviewOutcome::Toast(msg) => OverlayOutcome::Dispatch(Action::ShowToast(msg)),
            HtmlPreviewOutcome::CopyRaw => OverlayOutcome::Dispatch(Action::CopyPreviewSource(
                self.state.raw_html().to_owned(),
            )),
            HtmlPreviewOutcome::Continue
            | HtmlPreviewOutcome::ToggleMode
            | HtmlPreviewOutcome::ScrollChanged
            | HtmlPreviewOutcome::RequestReRender => OverlayOutcome::Handled,
        }
    }

    pub fn handle_click_at(&mut self, column: u16, row: u16, ui: &UiState) -> OverlayOutcome {
        self.state.show_link_urls = ui.show_link_urls;
        let out = self
            .state
            .handle_mouse_click(column, row, &self.last_layout);
        self.map_outcome(out)
    }

    pub fn handle(&mut self, action: &Action, ui: &UiState) -> OverlayOutcome {
        self.state.show_link_urls = ui.show_link_urls;
        if matches!(
            action,
            Action::Quit
                | Action::QuitConfirm
                | Action::ServeHtmlInBrowser { .. }
                | Action::OpenActiveWebUrl
                | Action::OpenUrl(_)
                | Action::ShowToast(_)
        ) {
            return OverlayOutcome::NotHandled;
        }

        if self.state.is_editing_input() {
            let out = match action {
                Action::CloseOverlay => self
                    .state
                    .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                Action::Activate | Action::OverlaySubmit => self
                    .state
                    .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Action::Backspace => self
                    .state
                    .handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
                Action::Input(ch) => self
                    .state
                    .handle_key(KeyEvent::new(KeyCode::Char(*ch), KeyModifiers::NONE)),
                Action::Paste(text) => self.state.handle_paste(text),
                Action::Tab => self
                    .state
                    .handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
                Action::PrevFocus => self
                    .state
                    .handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
                _ => return OverlayOutcome::Handled,
            };
            return self.map_outcome(out);
        }

        let out = match action {
            Action::CloseOverlay => self
                .state
                .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Action::Tab => self
                .state
                .handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            Action::PrevFocus => self
                .state
                .handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
            Action::Activate | Action::OverlaySubmit => self
                .state
                .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::TogglePreviewRenderMode => self
                .state
                .handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)),
            Action::ServeActiveHtml => self
                .state
                .handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE)),
            Action::MoveUp => self.state.handle_scroll(-2),
            Action::MoveDown => self.state.handle_scroll(2),
            Action::ScrollPageUp => self
                .state
                .handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)),
            Action::ScrollPageDown => self
                .state
                .handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
            Action::CursorHome | Action::ScrollTop => self
                .state
                .handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
            Action::CursorEnd | Action::ScrollBottom => self
                .state
                .handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)),
            Action::MouseScroll { delta, .. } => self.state.handle_scroll(*delta),
            Action::Input(ch) => self
                .state
                .handle_key(KeyEvent::new(KeyCode::Char(*ch), KeyModifiers::NONE)),
            _ => return OverlayOutcome::Handled,
        };
        self.map_outcome(out)
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        _app: &AppState,
        ui: &mut UiState,
        hitmap: &mut HitMap,
    ) {
        self.state.show_link_urls = ui.show_link_urls;
        let ctx = HtmlRenderContext::new(&ui.theme.styles)
            .with_graphics_caps(ui.graphics_caps)
            .with_hovered_pos(ui.hover.pos.map(|p| (p.x, p.y)));
        let mut placements = Vec::new();
        let layout = draw_html_preview_modal(frame, area, &mut self.state, &ctx, &mut placements);

        self.viewport = layout.viewport;
        self.max_scroll_y = layout.max_scroll_y;
        self.last_layout = layout;
        if layout.is_empty() {
            return;
        }

        hitmap.add(layout.modal, HitTarget::OverlayBody);
        if !layout.close_button.is_empty() {
            hitmap.add(
                layout.close_button,
                HitTarget::Button(ButtonId::ConfirmCancel),
            );
        }
        if !layout.browser_button.is_empty() {
            hitmap.add(
                layout.browser_button,
                HitTarget::Button(ButtonId::ServeHtml),
            );
        }
        if !layout.mode_button.is_empty() {
            hitmap.add(
                layout.mode_button,
                HitTarget::Button(ButtonId::PreviewRenderToggle),
            );
        }

        for p in placements {
            mask_pixel_cells(frame.buffer_mut(), p.rect);
            ui.pending_pixel_graphics.push(PendingPixelGraphic {
                cache_key: p.cache_key,
                rect: p.rect,
                protocol: p.protocol,
                payload: p.payload,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    use tokio::sync::{mpsc, watch};

    #[cfg(all(feature = "svg-graphics", feature = "html-js"))]
    use crate::img_preview::{TerminalGraphicsCaps, TerminalImageProtocol};
    use crate::{
        auth::AuthManager,
        config::{AppConfig, Persona},
        graph::GraphClient,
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
    #[cfg(feature = "html-js")]
    fn interactive_button_onclick_click_at_raw_toggle_and_serve_action() {
        let html = r#"
            <html><body>
              <h1>Dashboard</h1>
              <p id="status">Initial</p>
              <button onclick="document.getElementById('status').textContent = 'Clicked!'">Run Action</button>
              <details><summary>More Info</summary><p>Hidden Detail</p></details>
              <input type="text" name="note" value="hi" />
            </body></html>
        "#;
        let (app, mut ui) = test_app_and_ui();
        let mut overlay =
            HtmlPreviewOverlay::new("dashboard.html", html.to_string(), Some("h1".into()));
        assert!(
            overlay.session.js_active,
            "inline onclick must activate QuickJS"
        );

        let mut terminal = Terminal::new(TestBackend::new(100, 26)).unwrap();
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| {
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        let screen0 = buffer_text(&terminal);
        assert!(screen0.contains("Initial"), "{screen0}");
        assert!(!screen0.contains("Clicked!"), "{screen0}");
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::ServeHtml))
            .is_some());
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::PreviewRenderToggle))
            .is_some());
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::ConfirmCancel))
            .is_some());

        let html_theme = HtmlPreviewOverlay::html_theme(&ui.theme);
        let vw = overlay.viewport.width;
        let rendered0 = overlay.session.render(vw, &html_theme, ui.show_link_urls);
        let btn = rendered0
            .controls
            .iter()
            .find(|c| c.label == "Run Action")
            .expect("Run Action button must be present")
            .clone();

        overlay.handle_click_at(
            overlay.viewport.x + btn.col_start + 1,
            overlay.viewport.y + btn.line as u16,
            &ui,
        );

        terminal
            .draw(|frame| {
                hitmap.clear();
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        assert!(buffer_text(&terminal).contains("Clicked!"));

        assert_eq!(overlay.handle(&Action::Tab, &ui), OverlayOutcome::Handled);
        overlay.handle(&Action::Input(' '), &ui);
        terminal
            .draw(|frame| {
                hitmap.clear();
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        assert!(buffer_text(&terminal).contains("Hidden Detail"));

        overlay.handle(&Action::Tab, &ui);
        overlay.handle(&Action::Activate, &ui);
        assert!(overlay.is_editing_input());
        overlay.handle(&Action::Input('!'), &ui);
        overlay.handle(&Action::Activate, &ui);
        assert!(!overlay.is_editing_input());

        overlay.handle(&Action::Input('m'), &ui);
        assert!(overlay.session.raw_mode);
        terminal
            .draw(|frame| {
                hitmap.clear();
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        assert!(buffer_text(&terminal).contains("<button"));
        overlay.handle(&Action::Input('m'), &ui);
        assert!(!overlay.session.raw_mode);

        let serve_out = overlay.handle(&Action::Input('o'), &ui);
        assert!(matches!(
            serve_out,
            OverlayOutcome::Dispatch(Action::ServeHtmlInBrowser { ref title, .. })
            if title == "dashboard.html"
        ));
    }

    #[test]
    fn static_html_keeps_zero_mb_js_idle_and_scrolls_with_scrollbar() {
        let mut body = String::from("<html><body><h1>Long Doc</h1>");
        for i in 0..60 {
            body.push_str(&format!("<p>Paragraph line number {i} with content.</p>"));
        }
        body.push_str("</body></html>");

        let (app, mut ui) = test_app_and_ui();
        let mut overlay = HtmlPreviewOverlay::new("long.html", body, None);
        assert!(!overlay.session.js_active);

        let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| {
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        assert!(overlay.max_scroll_y > 0);
        assert_eq!(overlay.session.scroll_y, 0);

        overlay.handle(&Action::MoveDown, &ui);
        assert_eq!(overlay.session.scroll_y, 2);
        overlay.handle(
            &Action::MouseScroll {
                delta: 3,
                column: 20,
                row: 8,
            },
            &ui,
        );
        assert_eq!(overlay.session.scroll_y, 5);
        overlay.handle(&Action::ScrollBottom, &ui);
        assert_eq!(overlay.session.scroll_y, overlay.max_scroll_y);
        assert_eq!(
            overlay.handle(&Action::Input('q'), &ui),
            OverlayOutcome::Close
        );
    }

    #[tokio::test]
    async fn native_html_server_serves_document_over_localhost_and_shuts_down() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        let (app, _ui) = test_app_and_ui();
        let url = app
            .html_server
            .serve_html("SharePoint Page", "<h1>Hello SharePoint</h1>")
            .await
            .expect("serve_html");
        assert!(url.starts_with("http://127.0.0.1:"));

        let rest = url.strip_prefix("http://").unwrap();
        let (host_port, path) = rest.split_once('/').unwrap();
        let mut stream = TcpStream::connect(host_port).await.unwrap();
        let req = format!("GET /{path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        assert!(resp.contains("<h1>Hello SharePoint</h1>"), "{resp}");
        app.html_server.shutdown();
    }

    #[test]
    #[cfg(all(feature = "svg-graphics", feature = "html-js"))]
    fn inline_svg_renders_halfblock_and_kitty_with_skip_mask_and_button_coords() {
        let html = r##"
            <html><body>
              <h1>Inline Graphics</h1>
              <p id="msg">Before click</p>
              <svg width="100" height="50"><rect width="100" height="50" fill="#e11d48"/></svg>
              <button onclick="document.getElementById('msg').textContent = 'After click'">Confirm Graphic</button>
            </body></html>
        "##;
        let (app, mut ui) = test_app_and_ui();
        ui.graphics_caps.protocol = TerminalImageProtocol::Halfblock;
        let mut overlay = HtmlPreviewOverlay::new("graphic.html", html.to_string(), None);

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| {
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();

        let html_theme = HtmlPreviewOverlay::html_theme(&ui.theme);
        let vw = overlay.viewport.width;
        let (graphics_len, btn) = {
            let rendered = overlay.session.render(vw, &html_theme, ui.show_link_urls);
            let btn = rendered
                .controls
                .iter()
                .find(|c| c.label == "Confirm Graphic")
                .unwrap()
                .clone();
            (rendered.graphics.len(), btn)
        };
        assert_eq!(graphics_len, 1);
        assert_eq!(overlay.state.cached_graphic_count(), 1);
        assert!(ui.pending_pixel_graphics.is_empty());
        overlay.handle_click_at(
            overlay.viewport.x + btn.col_start + 1,
            overlay.viewport.y + btn.line as u16,
            &ui,
        );
        terminal
            .draw(|frame| {
                hitmap.clear();
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        assert!(buffer_text(&terminal).contains("After click"));

        // Kitty pixel protocol emits `html:` placement and marks cells `Skip`
        ui.graphics_caps = TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Kitty,
            cell_px: (10, 20),
            cell_px_exact: true,
        };
        let mut all_skipped = false;
        terminal
            .draw(|frame| {
                hitmap.clear();
                ui.pending_pixel_graphics.clear();
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
                if let Some(pg) = ui.pending_pixel_graphics.first() {
                    let buf = frame.buffer_mut();
                    all_skipped = (pg.rect.y..pg.rect.bottom()).all(|y| {
                        (pg.rect.x..pg.rect.right()).all(|x| {
                            matches!(
                                buf[(x, y)].diff_option,
                                ratatui::buffer::CellDiffOption::Skip
                            )
                        })
                    });
                }
            })
            .unwrap();
        assert_eq!(ui.pending_pixel_graphics.len(), 1);
        assert!(ui.pending_pixel_graphics[0].cache_key.starts_with("html:"));
        assert!(all_skipped);
    }

    #[test]
    fn markdown_overlay_renders_toggles_raw_and_serves_html_document() {
        let md = "# Release Notes\n\nCheck **bold** and [Docs](https://example.com/docs).\n";
        let (app, mut ui) = test_app_and_ui();
        let mut overlay = HtmlPreviewOverlay::from_content(
            "README.md",
            ContentKind::Markdown,
            md.to_string(),
            Some("md-1".into()),
        );
        assert_eq!(
            overlay.session.source_kind(),
            bitefoundry_html::SourceKind::Markdown
        );
        assert!(!overlay.session.js_active);
        assert!(matches!(overlay.handle(&Action::Input('y'), &ui),
            OverlayOutcome::Dispatch(Action::CopyPreviewSource(source)) if source == md));

        let mut terminal = Terminal::new(TestBackend::new(90, 20)).unwrap();
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| {
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        let rendered_screen = buffer_text(&terminal);
        assert!(rendered_screen.contains("README.md"), "{rendered_screen}");
        assert!(rendered_screen.contains("[MD]"), "{rendered_screen}");
        assert!(
            rendered_screen.contains("Release Notes"),
            "{rendered_screen}"
        );
        assert!(!rendered_screen.contains("**bold**"), "{rendered_screen}");

        overlay.handle(&Action::Input('m'), &ui);
        assert!(overlay.session.raw_mode);
        terminal
            .draw(|frame| {
                hitmap.clear();
                overlay.draw(frame, frame.area(), &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        let raw_screen = buffer_text(&terminal);
        assert!(raw_screen.contains("# Release Notes"), "{raw_screen}");
        assert!(raw_screen.contains("[RAW]"), "{raw_screen}");

        match overlay.handle(&Action::Input('o'), &ui) {
            OverlayOutcome::Dispatch(Action::ServeHtmlInBrowser { title, html }) => {
                assert_eq!(title, "README.md");
                assert!(html.contains("<!DOCTYPE html>"), "{html}");
                assert!(html.contains("<h1>Release Notes</h1>"), "{html}");
                assert!(html.contains("<strong>bold</strong>"), "{html}");
            }
            other => panic!("expected ServeHtmlInBrowser dispatch, got {other:?}"),
        }
    }
}
