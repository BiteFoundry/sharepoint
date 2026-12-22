use super::{list::build_file_row_line, *};
use crate::ui::{
    app::{AppState, UiState},
    hitmap::{ButtonId, HitMap, HitTarget},
    markup,
};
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
        web_url: Some("file:///blocked.html".into()),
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
        screen.contains("🌐") && screen.contains("Serve (H)]"),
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

    // Use a blocked URL to observe the browser action without launching an OS browser.
    dispatch(Action::OpenActiveWebUrl, &mut app, &mut ui);
    assert_eq!(ui.toasts.latest().unwrap().message, "Blocked unsafe URL");

    // Clicking [🌐 Serve (H)] serves HTML via lazy NativeHtmlServer and emits UiMsg::HtmlServed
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
    app.active_source = crate::ui::app::ActiveViewSource::Drive {
        drive_id: "d1".into(),
        label: "Library".into(),
    };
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
        insp_norm
            .contains("Select a file or folder to inspect metadata, preview images, or read text"),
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
