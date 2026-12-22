use std::collections::HashSet;

use super::site_row_activation;

#[test]
fn site_row_first_activation_loads_libraries_and_stays_expanded() {
    // Libraries not loaded yet: one activation requests them and never collapses.
    let mut collapsed: HashSet<String> = HashSet::new();
    assert!(site_row_activation(&mut collapsed, "site-a", false));
    assert!(
        !collapsed.contains("site-a"),
        "first activation must not collapse the row"
    );

    // Still not loaded (request in flight or failed): asks again, still expanded.
    assert!(site_row_activation(&mut collapsed, "site-a", false));
    assert!(!collapsed.contains("site-a"));

    // A site collapsed earlier without libraries expands on activation.
    collapsed.insert("site-b".to_string());
    assert!(site_row_activation(&mut collapsed, "site-b", false));
    assert!(!collapsed.contains("site-b"));
}

#[test]
fn site_row_with_loaded_libraries_toggles_collapse() {
    let mut collapsed: HashSet<String> = HashSet::new();
    assert!(!site_row_activation(&mut collapsed, "site-a", true));
    assert!(collapsed.contains("site-a"));
    assert!(!site_row_activation(&mut collapsed, "site-a", true));
    assert!(!collapsed.contains("site-a"));
    // Other sites are untouched.
    collapsed.insert("site-b".to_string());
    assert!(!site_row_activation(&mut collapsed, "site-a", true));
    assert!(collapsed.contains("site-a") && collapsed.contains("site-b"));
}

fn build_action_test_env() -> (
    super::AppState,
    super::UiState,
    tokio::sync::mpsc::UnboundedReceiver<super::UiMsg>,
) {
    use crate::{
        auth::AuthManager,
        config::{AppConfig, Persona},
        graph::GraphClient,
        storage::Storage,
        sync::{FocusTarget, SyncCommand, SyncController},
    };
    let cfg = AppConfig::default();
    let auth = AuthManager::empty_for_test(cfg.clone());
    let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (focus_tx, _focus_rx) = tokio::sync::watch::channel(FocusTarget::default());
    let (nudge_tx, _nudge_rx) = tokio::sync::mpsc::unbounded_channel::<SyncCommand>();
    let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
    let (ui_tx, ui_rx) = tokio::sync::mpsc::unbounded_channel::<super::UiMsg>();
    let ui = super::UiState::from_config(&cfg);
    let app = super::AppState::new(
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

#[tokio::test]
async fn overlay_outcome_dispatch_executes_for_search_settings_links_and_image_preview() {
    let _env_lock = crate::config::TEST_ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let dir_str = dir.path().to_string_lossy().into_owned();
    let _env =
        crate::config::EnvVarGuard::set(&[("SHAREPOINT_CONFIG_DIR", Some(dir_str.as_str()))]);

    let (mut app, mut ui, mut rx) = build_action_test_env();
    let report = crate::models::DriveItem {
        id: "rep-1".into(),
        drive_id: "d1".into(),
        name: "quarterly-report.md".into(),
        size: 128,
        web_url: Some("https://contoso.sharepoint.com/quarterly-report.md".into()),
        ..Default::default()
    };
    let img = crate::models::DriveItem {
        id: "img-1".into(),
        drive_id: "d1".into(),
        name: "chart.png".into(),
        size: 256,
        mime_type: Some("image/png".into()),
        ..Default::default()
    };
    app.storage
        .upsert_drive_items(&[report.clone(), img.clone()])
        .unwrap();
    app.current_items = vec![report.clone(), img.clone()];
    app.active_selected_id = Some("rep-1".into());

    // 1. SearchOverlay: typing dispatches SearchLocalFiles without being swallowed!
    super::dispatch(super::Action::OpenSearch, &mut app, &mut ui);
    super::dispatch(super::Action::Input('q'), &mut app, &mut ui);
    let msg = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("SearchLocalFiles must not be swallowed by SearchOverlay")
        .unwrap();
    app.apply_ui_msg(msg, &mut ui);
    assert_eq!(app.search_results.len(), 1);
    assert_eq!(app.search_results[0].id, "rep-1");
    super::dispatch(super::Action::CloseOverlay, &mut app, &mut ui);

    // 2. OpenSearchWithQuery dispatches SearchLocalFiles immediately without being swallowed!
    super::dispatch(
        super::Action::OpenSearchWithQuery("quarterly".into()),
        &mut app,
        &mut ui,
    );
    let msg = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("OpenSearchWithQuery must execute SearchLocalFiles")
        .unwrap();
    app.apply_ui_msg(msg, &mut ui);
    assert_eq!(app.search_results.len(), 1);
    super::dispatch(super::Action::CloseOverlay, &mut app, &mut ui);

    // 3. SettingsState rows dispatch mutations while Settings remains open!
    super::dispatch(
        super::Action::OpenOverlay(super::OverlayKind::Settings),
        &mut app,
        &mut ui,
    );
    let notify0 = ui.notify;
    super::dispatch(super::Action::Activate, &mut app, &mut ui); // Row 0: Notify
    assert_ne!(ui.notify, notify0);
    assert!(matches!(
        ui.overlays.last(),
        Some(super::Overlay::Settings(_))
    ));

    let rail0 = ui.show_nav_rail;
    super::dispatch(super::Action::MoveDown, &mut app, &mut ui);
    super::dispatch(super::Action::Activate, &mut app, &mut ui); // Row 1: NavRail
    assert_ne!(ui.show_nav_rail, rail0);

    let proto0 = ui.graphics_caps.protocol;
    for _ in 0..3 {
        super::dispatch(super::Action::MoveDown, &mut app, &mut ui);
    }
    super::dispatch(super::Action::Activate, &mut app, &mut ui); // Row 4: ImageProtocol
    assert_ne!(ui.graphics_caps.protocol, proto0);
    super::dispatch(super::Action::CloseOverlay, &mut app, &mut ui);

    // 4. LinkExtractorOverlay `y` dispatches CopyUrlToClipboard (toast emitted) while staying open!
    super::dispatch(super::Action::OpenLinkExtractor, &mut app, &mut ui);
    ui.toasts = crate::ui::toast::ToastQueue::default();
    super::dispatch(super::Action::Input('y'), &mut app, &mut ui);
    assert!(matches!(ui.overlays.last(), Some(super::Overlay::Links(_))));
    assert!(
        ui.toasts.latest().is_some(),
        "y in LinkExtractorOverlay must dispatch CopyUrlToClipboard"
    );
    super::dispatch(super::Action::CloseOverlay, &mut app, &mut ui);

    // 5. ImagePreviewOverlay `p` cycles image protocol while staying open!
    super::dispatch(super::Action::OpenImagePreview, &mut app, &mut ui);
    assert!(matches!(
        ui.overlays.last(),
        Some(super::Overlay::ImagePreview(_))
    ));
    let p_before = ui.graphics_caps.protocol;
    super::dispatch(super::Action::Input('p'), &mut app, &mut ui);
    assert_ne!(ui.graphics_caps.protocol, p_before);
    assert!(matches!(
        ui.overlays.last(),
        Some(super::Overlay::ImagePreview(_))
    ));
}

#[tokio::test]
async fn backdrop_click_closes_without_click_through_and_zoxide_returns_to_browse() {
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui, _rx) = build_action_test_env();
    let html_item = crate::models::DriveItem {
        id: "h1".into(),
        drive_id: "d1".into(),
        name: "page.html".into(),
        size: 100,
        ..Default::default()
    };
    app.current_items = vec![html_item.clone()];
    app.active_selected_id = Some("h1".into());
    app.set_text_preview("d1", "h1", "<html><body>Hi</body></html>".into());

    // Draw workspace to locate underlying PreviewRenderToggle button coords
    let mut terminal = Terminal::new(TestBackend::new(140, 32)).unwrap();
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    let toggle_rect = ui
        .hitmap
        .region_of(super::HitTarget::Button(
            super::ButtonId::PreviewRenderToggle,
        ))
        .expect("PreviewRenderToggle button in Inspector");

    // Open Settings modal and redraw -> clicking underlying button coords MUST NOT toggle render_markup, and MUST close modal!
    let render_before = ui.render_markup;
    super::dispatch(
        super::Action::OpenOverlay(super::OverlayKind::Settings),
        &mut app,
        &mut ui,
    );
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(
        ui.hitmap.hit(toggle_rect.y, toggle_rect.x + 1),
        Some(super::HitTarget::OverlayBackdrop)
    );
    super::dispatch(
        super::Action::Click {
            column: toggle_rect.x + 1,
            row: toggle_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(
        ui.overlays.is_empty(),
        "backdrop click must close Settings modal"
    );
    assert_eq!(
        ui.render_markup, render_before,
        "backdrop click must not click through to Inspector"
    );

    // FilePicker in ZoxideJump mode: backdrop click routes through CloseOverlay -> returns to Browse, second click closes!
    let root = tempfile::tempdir().unwrap();
    let mut picker =
        crate::ui::overlays::file_picker::FilePickerOverlay::new_in_dir(root.path().to_path_buf());
    picker.enter_zoxide_with_dirs(vec![root.path().to_path_buf()]);
    ui.push_overlay(super::Overlay::FilePicker(Box::new(picker)));
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert!(ui
        .hitmap
        .region_of(super::HitTarget::Button(super::ButtonId::OverlayClose))
        .is_some());

    // Click top-left corner (outside centered modal) -> returns to Browse
    super::dispatch(
        super::Action::Click { column: 0, row: 0 },
        &mut app,
        &mut ui,
    );
    match ui.overlays.last() {
        Some(super::Overlay::FilePicker(p)) => {
            assert_eq!(
                p.mode,
                crate::ui::overlays::file_picker::FilePickerMode::Browse
            );
        }
        other => panic!("expected FilePicker in Browse mode, got {other:?}"),
    }
    // Second backdrop click closes FilePicker
    super::dispatch(
        super::Action::Click { column: 0, row: 0 },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());
}

#[tokio::test]
async fn cycle_sort_mode_keeps_selected_idx_and_active_id_synchronized() {
    let (mut app, mut ui, _rx) = build_action_test_env();
    app.current_items = vec![
        crate::models::DriveItem {
            id: "small-new".into(),
            drive_id: "d1".into(),
            name: "alpha.txt".into(),
            size: 10,
            last_modified_at: Some("2026-11-25T10:00:00Z".into()),
            ..Default::default()
        },
        crate::models::DriveItem {
            id: "big-old".into(),
            drive_id: "d1".into(),
            name: "zeta.md".into(),
            size: 9000,
            last_modified_at: Some("2025-01-01T00:00:00Z".into()),
            ..Default::default()
        },
    ];
    app.active_selected_id = Some("big-old".into());
    ui.list_selected = Some(1);

    for _ in 0..4 {
        super::dispatch(super::Action::CycleSortMode, &mut app, &mut ui);
        let sorted = app.sorted_visible_items();
        let idx = ui.list_selected.expect("selected_idx");
        assert_eq!(
            Some(sorted[idx].id.as_str()),
            app.active_selected_id.as_deref(),
            "selected_idx must match active_selected_id for sort mode {:?}",
            app.sort_mode
        );
    }
}

#[tokio::test]
async fn right_click_sets_list_focus_prevents_stacking_and_targets_inspector() {
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui, _rx) = build_action_test_env();
    app.active_source = super::ActiveViewSource::Drive {
        drive_id: "d1".into(),
        label: "Docs".into(),
    };
    let fld = crate::models::DriveItem {
        id: "fld-1".into(),
        drive_id: "d1".into(),
        name: "Projects".into(),
        is_folder: true,
        ..Default::default()
    };
    app.current_items = vec![fld];
    app.active_selected_id = Some("fld-1".into());
    ui.focus = super::Focus::Nav;

    let mut terminal = Terminal::new(TestBackend::new(140, 30)).unwrap();
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();

    let item_rect = ui.hitmap.region_of(super::HitTarget::ListItem(0)).unwrap();
    super::dispatch(
        super::Action::OpenContextMenuAt {
            column: item_rect.x + 2,
            row: item_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.focus,
        super::Focus::List,
        "right-clicking ListItem must focus List"
    );
    assert_eq!(ui.overlays.len(), 1);

    // Activating "Open Folder" opens the folder!
    super::dispatch(super::Action::Activate, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    assert_eq!(app.folder_stack.len(), 1);
    assert_eq!(app.folder_stack[0].0, "fld-1");

    // ContextMenu must NOT stack on top of Settings!
    super::dispatch(
        super::Action::OpenOverlay(super::OverlayKind::Settings),
        &mut app,
        &mut ui,
    );
    super::dispatch(
        super::Action::OpenContextMenuAt { column: 5, row: 5 },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.overlays.len(), 1);
    assert!(matches!(
        ui.overlays.last(),
        Some(super::Overlay::Settings(_))
    ));
    super::dispatch(super::Action::CloseOverlay, &mut app, &mut ui);

    // Right-clicking Inspector opens DriveItem menu (not Global), and second right-click replaces (not stacks).
    app.folder_stack.clear();
    app.current_items = vec![crate::models::DriveItem {
        id: "f1".into(),
        drive_id: "d1".into(),
        name: "spec.txt".into(),
        ..Default::default()
    }];
    app.active_selected_id = Some("f1".into());
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    let insp = ui.inspector_scroll.area;
    super::dispatch(
        super::Action::OpenContextMenuAt {
            column: insp.x + 2,
            row: insp.y + 4,
        },
        &mut app,
        &mut ui,
    );
    match ui.overlays.last() {
        Some(super::Overlay::ContextMenu(m)) => {
            assert!(matches!(m.context, super::ContextTarget::DriveItem(_)));
        }
        other => panic!("expected DriveItem context menu, got {other:?}"),
    }
    super::dispatch(
        super::Action::OpenContextMenuAt { column: 2, row: 2 },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.overlays.len(),
        1,
        "re-opening context menu must replace, not stack"
    );
}

#[tokio::test]
async fn narrow_mode_clears_hidden_pane_rects_for_mouse_scroll() {
    use crate::ui::hitmap::HitTarget;
    use ratatui::{backend::TestBackend, layout::Rect, Terminal};

    let (mut app, mut ui, mut rx) = build_action_test_env();
    app.current_items = (0..40)
        .map(|idx| crate::models::DriveItem {
            id: idx.to_string(),
            drive_id: "d1".into(),
            name: format!("file-{idx:02}.txt"),
            ..Default::default()
        })
        .collect();
    app.active_selected_id = Some("0".into());
    ui.list_selected = Some(0);

    // Render Wide first so inspector_scroll.area is populated
    let mut wide = Terminal::new(TestBackend::new(140, 30)).unwrap();
    wide.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert_ne!(ui.inspector_scroll.area, Rect::default());

    // Switch to Narrow (width 60) on Files pane -> inspector_scroll.area MUST be reset to default
    ui.narrow_pane = super::NarrowPane::Files;
    let mut narrow = Terminal::new(TestBackend::new(60, 24)).unwrap();
    narrow
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(ui.inspector_scroll.area, Rect::default());
    assert_ne!(ui.list_area, Rect::default());

    // Wheel scroll moves the viewport without selecting a different file.
    let lr = ui.list_area;
    super::dispatch(
        super::Action::MouseScroll {
            delta: 3,
            column: lr.x + 2,
            row: lr.y + 3,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.list_scroll, 3);
    assert!(!ui.list_follow_selected);
    assert_eq!(ui.list_selected, Some(0));
    assert_eq!(app.active_selected_id.as_deref(), Some("0"));
    assert!(rx.try_recv().is_err());

    narrow
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(ui.list_scroll, 3);
    assert_eq!(
        ui.hitmap.hit(ui.list_body_area.y, lr.x + 2),
        Some(HitTarget::ListItem(3))
    );
    super::dispatch(super::Action::MoveDown, &mut app, &mut ui);
    narrow
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert!(ui.list_follow_selected);
    assert_eq!(ui.list_selected, Some(1));
    assert_eq!(ui.list_scroll, 1);
}

#[tokio::test]
async fn unfocused_sidebar_wheel_scrolls_on_first_tick_and_stays_scrolled() {
    use super::{Action, Focus};
    use crate::ui::hitmap::HitTarget;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui, _rx) = build_action_test_env();
    ui.show_nav_rail = true;
    app.sites = (0..40)
        .map(|idx| crate::models::SharePointSite {
            id: idx.to_string(),
            name: format!("Site {idx}"),
            ..Default::default()
        })
        .collect();

    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    for (focus, offset) in [(Focus::List, 3), (Focus::Inspector, 6)] {
        ui.focus = focus;
        term.draw(|frame| {
            crate::ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
        let (column, row) = (ui.nav_area.x + 2, ui.nav_area.y + 1);
        super::dispatch(
            Action::MouseScroll {
                delta: 3,
                column,
                row,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.nav_scroll, offset);
        assert!(!ui.nav_follow_selected);
        assert_eq!(ui.focus, focus);
        assert_eq!(ui.nav_selected, 0);
        term.draw(|frame| {
            crate::ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
        assert_eq!(ui.nav_scroll, offset);
        assert_eq!(ui.hitmap.hit(row, column), Some(HitTarget::NavRow(offset)));
    }

    ui.focus = Focus::Nav;
    super::dispatch(Action::MoveDown, &mut app, &mut ui);
    term.draw(|frame| {
        crate::ui::draw(frame, &mut app, &mut ui);
    })
    .unwrap();
    assert!(ui.nav_follow_selected);
    assert_eq!(ui.nav_scroll, 1);
}

#[tokio::test]
async fn narrow_keys_switch_rendered_panes_and_open_preferences() {
    use super::{Focus, NarrowPane};
    use crate::ui::{event::resolve_key_with_leader, overlays::Overlay};
    use ratatui::{
        backend::TestBackend,
        crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
        Terminal,
    };

    let _env_lock = crate::config::TEST_ENV_LOCK.lock().await;
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().to_string_lossy();
    let _env = crate::config::EnvVarGuard::set(&[("SHAREPOINT_CONFIG_DIR", Some(path.as_ref()))]);
    let (mut app, mut ui, _rx) = build_action_test_env();
    ui.show_nav_rail = true;
    let mut term = Terminal::new(TestBackend::new(60, 24)).unwrap();
    term.draw(|frame| {
        crate::ui::draw(frame, &mut app, &mut ui);
    })
    .unwrap();
    let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);

    for (key, pane, focus) in [
        (plain(KeyCode::Char('1')), NarrowPane::Sidebar, Focus::Nav),
        (plain(KeyCode::Char('2')), NarrowPane::Files, Focus::List),
        (
            plain(KeyCode::Char('3')),
            NarrowPane::Inspector,
            Focus::Inspector,
        ),
        (plain(KeyCode::Tab), NarrowPane::Sidebar, Focus::Nav),
        (
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
            NarrowPane::Inspector,
            Focus::Inspector,
        ),
        (plain(KeyCode::Char('1')), NarrowPane::Sidebar, Focus::Nav),
        (
            KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
            NarrowPane::Files,
            Focus::List,
        ),
    ] {
        let action = resolve_key_with_leader(key, &mut ui).unwrap();
        super::dispatch(action, &mut app, &mut ui);
        term.draw(|frame| {
            crate::ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
        assert_eq!(ui.narrow_pane, pane);
        assert_eq!(ui.focus, focus);
        assert_eq!(ui.nav_area.width > 0, pane == NarrowPane::Sidebar);
        assert_eq!(ui.list_area.width > 0, pane == NarrowPane::Files);
        assert_eq!(
            ui.inspector_scroll.area.width > 0,
            pane == NarrowPane::Inspector
        );
    }
    assert!(!ui.show_nav_rail);

    let comma = resolve_key_with_leader(plain(KeyCode::Char(',')), &mut ui).unwrap();
    super::dispatch(comma, &mut app, &mut ui);
    assert!(matches!(ui.overlays.last(), Some(Overlay::Settings(_))));
    ui.pop_overlay();
    let theme = resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('T'), KeyModifiers::SHIFT),
        &mut ui,
    )
    .unwrap();
    super::dispatch(theme, &mut app, &mut ui);
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));
}

#[tokio::test]
async fn narrow_focus_jumps_show_the_focused_pane() {
    use super::{Focus, NarrowPane};
    use crate::ui::event::resolve_key_with_leader;
    use ratatui::{
        backend::TestBackend,
        crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
        Terminal,
    };

    fn assert_shows(
        term: &mut Terminal<TestBackend>,
        app: &mut super::AppState,
        ui: &mut super::UiState,
        pane: NarrowPane,
        focus: Focus,
    ) {
        term.draw(|frame| {
            crate::ui::draw(frame, app, ui);
        })
        .unwrap();
        assert_eq!((ui.narrow_pane, ui.focus), (pane, focus));
        assert_eq!(ui.nav_area.width > 0, pane == NarrowPane::Sidebar);
        assert_eq!(ui.list_area.width > 0, pane == NarrowPane::Files);
        assert_eq!(
            ui.inspector_scroll.area.width > 0,
            pane == NarrowPane::Inspector
        );
    }

    let _env_lock = crate::config::TEST_ENV_LOCK.lock().await;
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().to_string_lossy();
    let _env = crate::config::EnvVarGuard::set(&[("SHAREPOINT_CONFIG_DIR", Some(path.as_ref()))]);
    let (mut app, mut ui, _rx) = build_action_test_env();
    ui.show_nav_rail = true;
    app.pins = vec![crate::models::PinnedTarget {
        key: "folder:drv-me:proj".into(),
        kind: "folder".into(),
        drive_id: Some("drv-me".into()),
        item_id: Some("proj".into()),
        site_id: None,
        label: "Projects".into(),
    }];
    app.search_results = vec![crate::models::DriveItem {
        id: "hit-1".into(),
        drive_id: "d1".into(),
        name: "found.md".into(),
        ..Default::default()
    }];
    let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

    // Enter on a nav row (My Files), then on a pinned folder: both open the Files pane.
    for is_row in [
        (|r: &super::NavRow| matches!(r, super::NavRow::OneDriveMyFiles))
            as fn(&super::NavRow) -> bool,
        |r| matches!(r, super::NavRow::PinnedItem { .. }),
    ] {
        super::dispatch(
            super::Action::SelectNarrowPane(NarrowPane::Sidebar),
            &mut app,
            &mut ui,
        );
        ui.nav_selected = super::build_nav_rows(&app, &ui)
            .iter()
            .position(is_row)
            .unwrap();
        let enter = resolve_key_with_leader(key(KeyCode::Enter), &mut ui).unwrap();
        super::dispatch(enter, &mut app, &mut ui);
        assert_shows(&mut term, &mut app, &mut ui, NarrowPane::Files, Focus::List);
    }

    // A search hit opens in the Inspector, and Esc from there returns to Files.
    super::dispatch(
        super::Action::SelectNarrowPane(NarrowPane::Sidebar),
        &mut app,
        &mut ui,
    );
    super::dispatch(super::Action::JumpToSearchHit(0), &mut app, &mut ui);
    assert_shows(
        &mut term,
        &mut app,
        &mut ui,
        NarrowPane::Inspector,
        Focus::Inspector,
    );
    let esc = resolve_key_with_leader(key(KeyCode::Esc), &mut ui).unwrap();
    super::dispatch(esc, &mut app, &mut ui);
    assert_shows(&mut term, &mut app, &mut ui, NarrowPane::Files, Focus::List);
}

#[tokio::test]
async fn toggle_pin_current_handles_subfolders_and_remote_effective_drive_id() {
    let (mut app, mut ui, _rx) = build_action_test_env();
    app.active_source = super::ActiveViewSource::Drive {
        drive_id: "d1".into(),
        label: "Docs".into(),
    };
    app.folder_stack = vec![("sub-1".into(), "Sub1".into())];
    app.current_items = vec![crate::models::DriveItem {
        id: "file-1".into(),
        drive_id: "d1".into(),
        name: "doc.txt".into(),
        ..Default::default()
    }];
    app.active_selected_id = Some("file-1".into());

    super::dispatch(super::Action::TogglePinCurrent, &mut app, &mut ui);
    assert_eq!(app.pins.len(), 1);
    assert_eq!(app.pins[0].key, "folder:d1:sub-1");
    assert_eq!(app.pins[0].item_id.as_deref(), Some("sub-1"));

    // Different subfolder produces a distinct pin key instead of colliding on :root
    app.folder_stack = vec![("sub-2".into(), "Sub2".into())];
    super::dispatch(super::Action::TogglePinCurrent, &mut app, &mut ui);
    assert_eq!(app.pins.len(), 2);
    assert_eq!(app.pins[1].key, "folder:d1:sub-2");

    // Remote shortcut folder in SharedWithMe pins with effective_drive_id and effective_item_id
    app.active_source = super::ActiveViewSource::SharedWithMe;
    app.folder_stack.clear();
    app.current_items = vec![crate::models::DriveItem {
        id: "local-shortcut".into(),
        drive_id: "local-drv".into(),
        remote_drive_id: Some("remote-drv".into()),
        remote_item_id: Some("remote-fld".into()),
        name: "SharedFolder".into(),
        is_folder: true,
        ..Default::default()
    }];
    app.active_selected_id = Some("local-shortcut".into());
    super::dispatch(super::Action::TogglePinCurrent, &mut app, &mut ui);
    assert_eq!(app.pins.len(), 3);
    assert_eq!(app.pins[2].key, "folder:remote-drv:remote-fld");
    assert_eq!(app.pins[2].drive_id.as_deref(), Some("remote-drv"));
    assert_eq!(app.pins[2].item_id.as_deref(), Some("remote-fld"));
}

#[tokio::test]
async fn jump_to_search_hit_resets_truncation_and_blocks_drive_root_clobber() {
    let (mut app, mut ui, _rx) = build_action_test_env();
    app.active_source = super::ActiveViewSource::Drive {
        drive_id: "d1".into(),
        label: "Docs".into(),
    };
    app.current_items_truncated = true;
    app.folder_item_limit = 400;

    let hit = crate::models::DriveItem {
        id: "hit-1".into(),
        drive_id: "d1".into(),
        name: "found.md".into(),
        ..Default::default()
    };
    app.search_results = vec![hit.clone()];

    super::dispatch(super::Action::JumpToSearchHit(0), &mut app, &mut ui);
    assert!(!app.current_items_truncated);
    assert_eq!(app.folder_item_limit, crate::sync::FOLDER_PAGE_SIZE);
    assert!(matches!(
        app.active_source,
        super::ActiveViewSource::SearchResult { .. }
    ));
    assert_eq!(app.current_items.len(), 1);
    assert_eq!(app.current_items[0].id, "hit-1");

    // Background drive-root delta must NOT overwrite the single search hit!
    app.apply_core_event(
        crate::models::CoreEvent::FolderItemsUpdated {
            drive_id: "d1".into(),
            parent_id: None,
            items: vec![crate::models::DriveItem {
                id: "root-file".into(),
                drive_id: "d1".into(),
                name: "root.txt".into(),
                ..Default::default()
            }],
            truncated: false,
        },
        &mut ui,
    );
    assert_eq!(app.current_items.len(), 1);
    assert_eq!(app.current_items[0].id, "hit-1");
}

#[tokio::test]
async fn inspector_focus_click_wrapped_lines_scroll_and_overlay_windowing() {
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui, _rx) = build_action_test_env();
    let minified = crate::models::DriveItem {
        id: "min-1".into(),
        drive_id: "d1".into(),
        name: "data.json".into(),
        size: 1000,
        mime_type: Some("application/json".into()),
        ..Default::default()
    };
    app.current_items = vec![minified.clone()];
    app.active_selected_id = Some("min-1".into());
    app.set_text_preview(
        "d1",
        "min-1",
        format!("{{\"data\":\"{}\"}}", "x".repeat(900)),
    );
    ui.focus = super::Focus::Nav;

    let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();

    // Clicking empty Inspector body focuses Inspector!
    let insp = ui.inspector_scroll.area;
    super::dispatch(
        super::Action::Click {
            column: insp.x + 2,
            row: insp.y + 4,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.focus, super::Focus::Inspector);

    // Wrapped visual lines exceed viewport height, enabling full scroll to bottom.
    let body_h = super::inspector_body_height(insp);
    assert!(
        ui.inspector_scroll.total_lines > body_h,
        "minified 1-line JSON must count wrapped visual lines (got {})",
        ui.inspector_scroll.total_lines
    );
    super::dispatch(super::Action::ScrollBottom, &mut app, &mut ui);
    assert_eq!(
        ui.inspector_scroll.offset,
        ui.inspector_scroll.total_lines.saturating_sub(body_h)
    );

    // Halfblock inline image registers PreviewImageChip and adjusts its Y by inspector_scroll.offset!
    let img = crate::models::DriveItem {
        id: "hb-1".into(),
        drive_id: "d1".into(),
        name: "hb.png".into(),
        mime_type: Some("image/png".into()),
        ..Default::default()
    };
    app.current_items = vec![img.clone()];
    app.active_selected_id = Some("hb-1".into());
    ui.inspector_scroll.offset = 0;
    let key = app.inline_image_cache_key(&img);
    let mut png_bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::new(1, 1))
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let mut rendered =
        crate::img_preview::decode_and_render_halfblocks(&png_bytes, 1, 1, (0, 0, 0)).unwrap();
    rendered.width_px = 100;
    rendered.height_px = 100;
    rendered.cols = 20;
    rendered.rows = 10;
    rendered.format_label = "PNG".into();
    rendered.protocol = crate::img_preview::TerminalImageProtocol::Halfblock;
    rendered.lines = (0..18)
        .map(|i| ratatui::text::Line::raw(format!("img-row-{i}")))
        .collect();
    rendered.pixel_payload = None;
    app.rendered_images.insert(key, rendered);
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    let chip_y0 = ui
        .hitmap
        .region_of(super::HitTarget::PreviewImageChip)
        .expect("Halfblock inline image must register PreviewImageChip")
        .y;
    ui.inspector_scroll.offset = 2;
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    let chip_y2 = ui
        .hitmap
        .region_of(super::HitTarget::PreviewImageChip)
        .expect("PreviewImageChip after scroll")
        .y;
    assert_eq!(chip_y2, chip_y0.saturating_sub(2));

    // Scroll windowing for SettingsState, ContextMenu, and HelpOverlay on short terminal (height=8)
    let mut short_term = Terminal::new(TestBackend::new(70, 8)).unwrap();
    ui.push_overlay(super::Overlay::Settings(
        crate::ui::overlays::settings::SettingsState { selected: 10 },
    ));
    short_term
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert!(
        ui.hitmap
            .region_of(super::HitTarget::OverlayItem { index: 10 })
            .is_some(),
        "Settings row 10 must be windowed into view on short terminal"
    );
    ui.pop_overlay();

    let mut menu = super::ContextMenu::build(
        super::ContextTarget::DriveItem(0),
        (0, 0),
        app.active_item().as_ref(),
    );
    let last_idx = menu.items.len() - 1;
    menu.select(last_idx);
    ui.push_overlay(super::Overlay::context_menu(menu));
    short_term
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert!(
        ui.hitmap
            .region_of(super::HitTarget::OverlayItem { index: last_idx })
            .is_some(),
        "ContextMenu last item must be windowed into view on short terminal"
    );
    ui.pop_overlay();

    ui.push_overlay(super::Overlay::help());
    short_term
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    super::dispatch(super::Action::MoveDown, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(super::Overlay::Help(h)) => {
            assert!(h.max_scroll_y > 0);
            assert_eq!(h.scroll_y, 1);
        }
        other => panic!("expected Help overlay, got {other:?}"),
    }
}

type NudgeRx = tokio::sync::mpsc::UnboundedReceiver<crate::sync::SyncCommand>;

/// Like `build_action_test_env`, but keeps the sync request channel (to check which
/// folders were asked for) and can point Graph at a local mock.
fn build_nav_test_env(
    base_url: Option<&str>,
) -> (
    super::AppState,
    super::UiState,
    tokio::sync::mpsc::UnboundedReceiver<super::UiMsg>,
    NudgeRx,
) {
    use crate::{
        auth::{AuthManager, StoredTokens},
        config::{AppConfig, Persona},
        graph::GraphClient,
        storage::Storage,
        sync::{FocusTarget, SyncCommand, SyncController},
    };
    let mut cfg = AppConfig::default();
    let auth = match base_url {
        Some(url) => {
            cfg.graph_base_url = url.to_string();
            AuthManager::from_tokens(
                cfg.clone(),
                StoredTokens {
                    access_token: "test-token".into(),
                    refresh_token: None,
                    expires_at: chrono::Utc::now().timestamp() + 3600,
                    client_id: "cid".into(),
                    tenant_id: "tid".into(),
                    user_id: Some("u1".into()),
                    user_display_name: None,
                    user_email: None,
                    auth_mode: "test".into(),
                },
            )
        }
        None => AuthManager::empty_for_test(cfg.clone()),
    };
    let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (focus_tx, _focus_rx) = tokio::sync::watch::channel(FocusTarget::default());
    let (nudge_tx, nudge_rx) = tokio::sync::mpsc::unbounded_channel::<SyncCommand>();
    let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
    let (ui_tx, ui_rx) = tokio::sync::mpsc::unbounded_channel::<super::UiMsg>();
    let ui = super::UiState::from_config(&cfg);
    let app = super::AppState::new(
        cfg,
        Persona::SharePoint,
        auth,
        graph,
        storage,
        sync_ctrl,
        ui_tx,
    );
    (app, ui, ui_rx, nudge_rx)
}

/// Folder listings requested from the sync engine since the last call.
fn drain_folder_requests(nudge_rx: &mut NudgeRx) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    while let Ok(cmd) = nudge_rx.try_recv() {
        if let crate::sync::SyncCommand::SyncFolder {
            drive_id,
            parent_id,
            ..
        } = cmd
        {
            out.push((drive_id, parent_id));
        }
    }
    out
}

fn folder(drive_id: &str, id: &str, name: &str) -> crate::models::DriveItem {
    crate::models::DriveItem {
        id: id.into(),
        drive_id: drive_id.into(),
        name: name.into(),
        is_folder: true,
        child_count: Some(1),
        ..Default::default()
    }
}

fn select_only(app: &mut super::AppState, ui: &mut super::UiState, item: crate::models::DriveItem) {
    app.active_selected_id = Some(item.id.clone());
    app.current_items = vec![item];
    ui.list_selected = Some(0);
}

#[tokio::test]
async fn search_views_reject_folder_mutations() {
    use super::{Action, ActiveViewSource};
    let (mut app, mut ui, _) = build_action_test_env();
    for source in [
        ActiveViewSource::SearchResult {
            drive_id: "d1".into(),
            item_id: "hit".into(),
            label: "Search Result".into(),
        },
        ActiveViewSource::Drive {
            drive_id: "search".into(),
            label: "Search".into(),
        },
    ] {
        app.active_source = source;
        assert!(app.active_folder_target().is_none());
        for action in [
            Action::OpenFilePicker,
            Action::UploadLocalFile("x".into()),
            Action::ExecuteUploadLocalFile("x".into()),
            Action::UploadClipboardImage,
            Action::OpenNewFolder,
            Action::CreateFolder {
                name: "folder".into(),
            },
        ] {
            ui.toast("Starting action", super::ToastKind::Info);
            super::dispatch(action, &mut app, &mut ui);
            assert!(ui.overlays.is_empty());
            assert!(ui
                .toasts
                .latest()
                .is_some_and(|t| t.level == super::ToastKind::Warning
                    && t.message.contains("Search results")));
        }
    }
}

#[test]
fn cycling_focus_exits_zoom_in_medium_and_wide_layouts() {
    let (mut app, mut ui, _) = build_action_test_env();
    for width in [100, 140] {
        ui.term_width = width;
        for action in [super::Action::NextFocus, super::Action::PrevFocus] {
            ui.focus = super::Focus::List;
            ui.zoomed_pane = Some(ui.focus);
            super::dispatch(action, &mut app, &mut ui);
            assert_ne!(ui.focus, super::Focus::List);
            assert_eq!(ui.zoomed_pane, None);
        }
    }
}

#[test]
fn unsafe_open_targets_report_an_error() {
    let (mut app, mut ui, _) = build_action_test_env();
    for url in [
        "file:///blocked.txt",
        r"\\server\share",
        "javascript:void(0)",
    ] {
        super::dispatch(super::Action::OpenUrl(url.into()), &mut app, &mut ui);
        assert!(ui.toasts.latest().is_some_and(
            |t| t.level == super::ToastKind::Error && t.message == "Blocked unsafe URL"
        ));
    }
}

fn my_drive() -> crate::models::DriveInfo {
    crate::models::DriveInfo {
        id: "drv-me".into(),
        name: "OneDrive".into(),
        drive_type: "business".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn shared_with_me_folder_navigate_up_returns_to_shared_with_me() {
    use super::{ActiveViewSource, Focus};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, mut ui, _ui_rx, mut nudge_rx) = build_nav_test_env(None);
    app.my_drive = Some(my_drive());
    let keymap = crate::ui::keymap::Keymap::default_sharepoint();
    let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);

    super::dispatch(super::Action::OpenSharedWithMe, &mut app, &mut ui);
    // A folder shared out of someone else's drive (`remoteItem`).
    let mut shared = folder("drv-foreign", "local-shortcut", "Budget");
    shared.remote_drive_id = Some("drv-foreign".into());
    shared.remote_item_id = Some("remote-fld".into());
    select_only(&mut app, &mut ui, shared);
    ui.focus = Focus::List;
    super::dispatch(super::Action::Activate, &mut app, &mut ui);

    assert_eq!(
        app.active_source,
        ActiveViewSource::Drive {
            drive_id: "drv-foreign".into(),
            label: "Budget".into()
        }
    );
    assert_eq!(app.origin_source, Some(ActiveViewSource::SharedWithMe));
    assert_eq!(
        app.folder_stack,
        vec![("remote-fld".to_string(), "Budget".to_string())]
    );
    assert_eq!(app.breadcrumb_label(), "OneDrive > Shared with Me > Budget");

    // One level deeper, then back up twice with Backspace.
    select_only(&mut app, &mut ui, folder("drv-foreign", "q4", "Q4"));
    super::dispatch(super::Action::Activate, &mut app, &mut ui);
    assert_eq!(
        app.breadcrumb_label(),
        "OneDrive > Shared with Me > Budget > Q4"
    );
    assert_eq!(app.origin_source, Some(ActiveViewSource::SharedWithMe));

    let up = keymap
        .resolve(Focus::List, backspace)
        .expect("Backspace is bound in the list");
    assert_eq!(up, super::Action::NavigateUp);
    super::dispatch(up.clone(), &mut app, &mut ui);
    assert_eq!(
        app.active_folder_target(),
        Some(("drv-foreign".into(), Some("remote-fld".into())))
    );

    super::dispatch(up, &mut app, &mut ui);
    assert_eq!(app.active_source, ActiveViewSource::SharedWithMe);
    assert!(app.folder_stack.is_empty());
    assert_eq!(app.origin_source, None);
    assert_eq!(app.breadcrumb_label(), "OneDrive > Shared with Me");

    let requested = drain_folder_requests(&mut nudge_rx);
    assert!(
        requested
            .iter()
            .all(|(d, p)| !(d == "drv-foreign" && p.is_none())),
        "the foreign drive's /root/children (403) must never be requested: {requested:?}"
    );
    assert!(requested.contains(&("drv-foreign".to_string(), Some("remote-fld".to_string()))));

    // Recent works the same way, and a folder in the user's own drive reads as OneDrive.
    super::dispatch(super::Action::OpenRecent, &mut app, &mut ui);
    select_only(&mut app, &mut ui, folder("drv-me", "notes", "Notes"));
    super::dispatch(super::Action::Activate, &mut app, &mut ui);
    assert_eq!(app.origin_source, Some(ActiveViewSource::Recent));
    assert_eq!(app.breadcrumb_label(), "OneDrive > Recent > Notes");
    super::dispatch(super::Action::NavigateUp, &mut app, &mut ui);
    assert_eq!(app.active_source, ActiveViewSource::Recent);

    // A pinned folder of the user's own drive: "OneDrive", no repeated name, and up goes
    // to the drive root as before.
    app.pins = vec![crate::models::PinnedTarget {
        key: "folder:drv-me:proj".into(),
        kind: "folder".into(),
        drive_id: Some("drv-me".into()),
        item_id: Some("proj".into()),
        site_id: None,
        label: "Projects".into(),
    }];
    let rows = super::build_nav_rows(&app, &ui);
    let pin_row = rows
        .iter()
        .position(|r| matches!(r, super::NavRow::PinnedItem { .. }))
        .unwrap();
    ui.focus = Focus::Nav;
    ui.nav_selected = pin_row;
    super::dispatch(super::Action::Activate, &mut app, &mut ui);
    assert_eq!(app.origin_source, None);
    assert_eq!(app.breadcrumb_label(), "OneDrive > My Files > Projects");

    // A pinned folder of a foreign drive goes back to the view it was opened from.
    app.pins.push(crate::models::PinnedTarget {
        key: "folder:drv-foreign:remote-fld".into(),
        kind: "folder".into(),
        drive_id: Some("drv-foreign".into()),
        item_id: Some("remote-fld".into()),
        site_id: None,
        label: "Budget".into(),
    });
    super::dispatch(super::Action::OpenSharedWithMe, &mut app, &mut ui);
    let rows = super::build_nav_rows(&app, &ui);
    ui.nav_selected = rows
        .iter()
        .position(|r| matches!(r, super::NavRow::PinnedItem { item_id: Some(i), .. } if i == "remote-fld"))
        .unwrap();
    ui.focus = Focus::Nav;
    super::dispatch(super::Action::Activate, &mut app, &mut ui);
    assert_eq!(app.origin_source, Some(ActiveViewSource::SharedWithMe));
    assert_eq!(app.breadcrumb_label(), "OneDrive > Shared with Me > Budget");
    ui.focus = Focus::List;
    super::dispatch(super::Action::NavigateUp, &mut app, &mut ui);
    assert_eq!(app.active_source, ActiveViewSource::SharedWithMe);
    assert!(drain_folder_requests(&mut nudge_rx)
        .iter()
        .all(|(d, p)| !(d == "drv-foreign" && p.is_none())));
}

fn buffer_lines(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> Vec<String> {
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

#[tokio::test]
async fn unloaded_site_past_prefetch_renders_collapsed_and_reports_load_errors() {
    use axum::{http::StatusCode as AxumStatus, routing::get, Json, Router};
    use ratatui::{backend::TestBackend, Terminal};
    use serde_json::json;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1.0", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/v1.0/sites/site-13/drives",
        get(|| async {
            (
                AxumStatus::FORBIDDEN,
                Json(json!({ "error": { "code": "accessDenied", "message": "No access" } })),
            )
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let (mut app, mut ui, mut ui_rx, _nudge_rx) = build_nav_test_env(Some(&base));
    // 13 sites; the sidebar prefetch loaded libraries for the first 12 only.
    app.sites = (1..=13)
        .map(|i| crate::models::SharePointSite {
            id: format!("site-{i}"),
            name: format!("site{i}"),
            display_name: format!("Site {i:02}"),
            ..Default::default()
        })
        .collect();
    for i in 1..=crate::sync::SIDEBAR_DRIVE_PREFETCH_SITES {
        app.site_drives.insert(
            format!("site-{i}"),
            vec![crate::models::DriveInfo {
                id: format!("drv-{i}"),
                name: "Documents".into(),
                drive_type: "documentLibrary".into(),
                site_id: Some(format!("site-{i}")),
                ..Default::default()
            }],
        );
    }

    let rows = super::build_nav_rows(&app, &ui);
    let site_row = |id: &str| {
        rows.iter()
            .position(
                |r| matches!(r, super::NavRow::SharePointSite { site_id, .. } if site_id == id),
            )
            .unwrap()
    };
    let s12 = site_row("site-12");
    let s13 = site_row("site-13");
    assert!(matches!(
        rows[s12],
        super::NavRow::SharePointSite {
            collapsed: false,
            ..
        }
    ));
    assert!(matches!(
        rows[s13],
        super::NavRow::SharePointSite {
            collapsed: true,
            ..
        }
    ));
    assert!(
        !matches!(
            rows.get(s13 + 1),
            Some(super::NavRow::SharePointLibrary { .. })
        ),
        "an unloaded site shows no library rows"
    );

    let mut terminal = Terminal::new(TestBackend::new(140, 60)).unwrap();
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    let lines = buffer_lines(&terminal);
    let line_of = |label: &str| {
        lines
            .iter()
            .find(|l| l.contains(label))
            .unwrap_or_else(|| panic!("{label} not drawn:\n{}", lines.join("\n")))
            .clone()
    };
    assert!(
        line_of("Site 13").contains("▸ Site 13"),
        "{}",
        line_of("Site 13")
    );
    assert!(
        line_of("Site 12").contains("▾ Site 12"),
        "{}",
        line_of("Site 12")
    );

    // Expanding site #13 asks for its libraries; a failure is reported, not swallowed,
    // and the row stays collapsed.
    ui.focus = super::Focus::Nav;
    ui.nav_selected = s13;
    super::dispatch(super::Action::NavExpand, &mut app, &mut ui);
    let msg = tokio::time::timeout(std::time::Duration::from_secs(5), ui_rx.recv())
        .await
        .expect("the failed library load must be reported")
        .unwrap();
    match &msg {
        super::UiMsg::Toast { message, kind } => {
            assert_eq!(*kind, super::ToastKind::Error);
            assert!(message.contains("Libraries for Site 13"), "{message}");
            assert!(message.contains("403"), "{message}");
        }
        _ => panic!("expected an error toast"),
    }
    app.apply_ui_msg(msg, &mut ui);
    let rows = super::build_nav_rows(&app, &ui);
    assert!(matches!(
        rows[s13],
        super::NavRow::SharePointSite {
            collapsed: true,
            ..
        }
    ));

    // Once the libraries arrive, the row opens on its own.
    app.apply_ui_msg(
        super::UiMsg::SiteDrivesLoaded {
            site_id: "site-13".into(),
            drives: vec![crate::models::DriveInfo {
                id: "drv-13".into(),
                name: "Documents".into(),
                drive_type: "documentLibrary".into(),
                site_id: Some("site-13".into()),
                ..Default::default()
            }],
        },
        &mut ui,
    );
    let rows = super::build_nav_rows(&app, &ui);
    assert!(matches!(
        rows[s13],
        super::NavRow::SharePointSite {
            collapsed: false,
            ..
        }
    ));
    assert!(
        matches!(rows.get(s13 + 1), Some(super::NavRow::SharePointLibrary { drive_id, .. }) if drive_id == "drv-13")
    );

    server.abort();
}

#[tokio::test]
async fn right_opens_list_folder_and_left_collapses_or_climbs_in_nav() {
    use super::{Action, ActiveViewSource, Focus, NavRow};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let keymap = crate::ui::keymap::Keymap::default_sharepoint();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert_eq!(
        keymap.resolve(Focus::List, key(KeyCode::Right)),
        Some(Action::Activate)
    );
    assert_eq!(
        keymap.resolve(Focus::List, key(KeyCode::Char('l'))),
        Some(Action::Activate)
    );
    assert_eq!(
        keymap.resolve(Focus::List, key(KeyCode::Left)),
        Some(Action::NavigateUp)
    );
    assert_eq!(
        keymap.resolve(Focus::Nav, key(KeyCode::Left)),
        Some(Action::NavCollapse)
    );
    assert_eq!(
        keymap.resolve(Focus::Nav, key(KeyCode::Char('h'))),
        Some(Action::NavCollapse)
    );
    assert_eq!(
        keymap.resolve(Focus::Nav, key(KeyCode::Right)),
        Some(Action::NavExpand)
    );
    assert_eq!(
        keymap.resolve(Focus::Nav, key(KeyCode::Char('l'))),
        Some(Action::NavExpand)
    );
    assert_eq!(
        keymap.resolve(Focus::Nav, key(KeyCode::Char(' '))),
        Some(Action::Activate)
    );
    // `h` keeps toggling href URLs in the list.
    assert_eq!(
        keymap.resolve(Focus::List, key(KeyCode::Char('h'))),
        Some(Action::ToggleShowLinkUrls)
    );

    let (mut app, mut ui, _ui_rx, _nudge_rx) = build_nav_test_env(None);

    // --- List: Right opens the selected folder, Left goes back up.
    app.active_source = super::ActiveViewSource::Drive {
        drive_id: "d1".into(),
        label: "Docs".into(),
    };
    select_only(&mut app, &mut ui, folder("d1", "fld-1", "Projects"));
    ui.focus = Focus::List;
    let right = keymap.resolve(Focus::List, key(KeyCode::Right)).unwrap();
    super::dispatch(right, &mut app, &mut ui);
    assert_eq!(
        app.folder_stack,
        vec![("fld-1".to_string(), "Projects".to_string())]
    );
    let left = keymap.resolve(Focus::List, key(KeyCode::Left)).unwrap();
    super::dispatch(left, &mut app, &mut ui);
    assert!(app.folder_stack.is_empty());

    // --- Space pages the focused pane: the list selection in the list ...
    app.current_items = (0..40)
        .map(|i| crate::models::DriveItem {
            id: format!("f-{i:02}"),
            drive_id: "d1".into(),
            name: format!("f-{i:02}.txt"),
            ..Default::default()
        })
        .collect();
    app.active_selected_id = Some("f-00".into());
    ui.list_selected = Some(0);
    ui.list_area = ratatui::layout::Rect::new(0, 0, 60, 12);
    ui.inspector_scroll.area = ratatui::layout::Rect::new(60, 0, 40, 12);
    ui.inspector_scroll.total_lines = 200;
    ui.inspector_scroll.offset = 0;
    let page = super::list_visible_items(ui.list_area, ui.density);
    let space = keymap
        .resolve(Focus::List, key(KeyCode::Char(' ')))
        .unwrap();
    assert_eq!(space, Action::ScrollPageDown);
    super::dispatch(space.clone(), &mut app, &mut ui);
    assert_eq!(ui.list_selected, Some(page));
    assert_eq!(
        ui.inspector_scroll.offset, 0,
        "Space in the list must not scroll the inspector"
    );
    super::dispatch(Action::ScrollPageUp, &mut app, &mut ui);
    assert_eq!(ui.list_selected, Some(0));

    // ... and the preview in the inspector.
    ui.focus = Focus::Inspector;
    super::dispatch(space, &mut app, &mut ui);
    assert!(ui.inspector_scroll.offset > 0);
    assert_eq!(ui.list_selected, Some(0));

    // --- Nav: Left steps out / collapses, Right expands and never collapses.
    app.sites = vec![crate::models::SharePointSite {
        id: "site-1".into(),
        name: "eng".into(),
        display_name: "Engineering".into(),
        ..Default::default()
    }];
    app.site_drives.insert(
        "site-1".into(),
        vec![crate::models::DriveInfo {
            id: "drv-1".into(),
            name: "Documents".into(),
            drive_type: "documentLibrary".into(),
            site_id: Some("site-1".into()),
            ..Default::default()
        }],
    );
    ui.focus = Focus::Nav;
    let rows = super::build_nav_rows(&app, &ui);
    let header = rows
        .iter()
        .position(|r| {
            matches!(
                r,
                NavRow::SectionHeader {
                    section_id: "sharepoint",
                    ..
                }
            )
        })
        .unwrap();
    let site = rows
        .iter()
        .position(|r| matches!(r, NavRow::SharePointSite { .. }))
        .unwrap();
    assert!(matches!(rows[site + 1], NavRow::SharePointLibrary { .. }));
    let nav_left = keymap.resolve(Focus::Nav, key(KeyCode::Left)).unwrap();
    let nav_right = keymap.resolve(Focus::Nav, key(KeyCode::Right)).unwrap();

    ui.nav_selected = site + 1;
    super::dispatch(nav_left.clone(), &mut app, &mut ui);
    assert_eq!(ui.nav_selected, site, "Left on a library jumps to its site");
    super::dispatch(nav_left.clone(), &mut app, &mut ui);
    assert!(
        ui.collapsed_sites.contains("site-1"),
        "Left collapses an expanded site"
    );
    super::dispatch(nav_left.clone(), &mut app, &mut ui);
    assert_eq!(
        ui.nav_selected, header,
        "Left on a collapsed site goes to its section"
    );
    super::dispatch(nav_left, &mut app, &mut ui);
    assert!(
        ui.collapsed_sections.contains("sharepoint"),
        "Left collapses the section"
    );

    super::dispatch(nav_right.clone(), &mut app, &mut ui);
    assert!(!ui.collapsed_sections.contains("sharepoint"));
    ui.nav_selected = site;
    super::dispatch(nav_right.clone(), &mut app, &mut ui);
    assert!(
        !ui.collapsed_sites.contains("site-1"),
        "Right expands a collapsed site"
    );
    super::dispatch(nav_right.clone(), &mut app, &mut ui);
    assert!(
        !ui.collapsed_sites.contains("site-1"),
        "Right never collapses an expanded site"
    );
    assert_eq!(
        ui.nav_selected,
        site + 1,
        "Right on an expanded site steps into it"
    );
    super::dispatch(nav_right, &mut app, &mut ui);
    assert_eq!(
        app.active_source,
        ActiveViewSource::Drive {
            drive_id: "drv-1".into(),
            label: "Documents".into()
        },
        "Right on a library opens it"
    );
}

#[tokio::test]
async fn theme_picker_live_preview_filter_revert_and_confirm() {
    use crate::config::{AppConfig, ThemePreset};
    use crate::ui::overlays::command_palette::CommandPalette;
    use crate::ui::overlays::settings::SettingsState;
    use crate::ui::overlays::{Overlay, OverlayKind};
    use crate::ui::theme::Theme;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let _lock = crate::config::TEST_ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = crate::config::EnvVarGuard::set(&[
        ("NO_COLOR", None),
        ("SHAREPOINT_CONFIG_DIR", Some(tmp.path().to_str().unwrap())),
    ]);

    let (mut app, mut ui, _rx) = build_action_test_env();
    ui.theme_preset = ThemePreset::Dark;
    ui.theme_name = None;
    ui.theme = Theme::midnight_dark();
    let original_accent = ui.theme.accent;
    let original_bg_sidebar = ui.theme.bg_sidebar;

    // 1. Entrypoints: Ctrl+T global shortcut, Command Palette, and Settings row 6
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    assert_eq!(
        ui.keymap.resolve(super::Focus::List, ctrl_t),
        Some(super::Action::OpenOverlay(OverlayKind::ThemePicker))
    );
    let palette = CommandPalette {
        query: ">Theme: Switch".to_string(),
        selected: 0,
    };
    let items = palette.filtered(&app, &ui);
    assert!(
        items
            .iter()
            .any(|it| it.action == super::Action::OpenOverlay(OverlayKind::ThemePicker)),
        "Command Palette must expose Theme: Switch Theme"
    );
    ui.push_overlay(Overlay::Settings(SettingsState { selected: 6 }));
    super::dispatch(super::Action::Activate, &mut app, &mut ui);
    assert!(
        matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))),
        "Settings Theme row must open ThemePicker"
    );

    // 2. Live preview on MoveDown without saving to config
    super::dispatch(super::Action::MoveDown, &mut app, &mut ui);
    assert_ne!(
        ui.theme.bg_sidebar, original_bg_sidebar,
        "moving selection in ThemePicker must live-preview the highlighted theme"
    );
    assert_eq!(app.config.theme_name, None);

    // 3. Live filter (`/` then typing `drac`) previews Dracula
    super::dispatch(super::Action::OpenSearch, &mut app, &mut ui);
    assert!(ui.accepts_text_input());
    for ch in "drac".chars() {
        super::dispatch(super::Action::Input(ch), &mut app, &mut ui);
    }
    let expected_dracula = Theme::from_tokens(&bitefoundry_theme::dracula());
    assert_eq!(ui.theme.accent, expected_dracula.accent);

    // 4. First Esc clears filter while keeping picker open; second Esc reverts theme without saving
    super::dispatch(super::Action::CloseOverlay, &mut app, &mut ui);
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));
    assert!(!ui.accepts_text_input());

    super::dispatch(super::Action::CloseOverlay, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    assert_eq!(ui.theme.accent, original_accent);
    assert_eq!(ui.theme.bg_sidebar, original_bg_sidebar);
    assert_eq!(app.config.theme_name, None);
    assert!(!tmp.path().join("config.toml").exists());

    // 5. Re-open, filter to `dracula`, confirm with Enter -> saves `theme_name` + shows toast
    super::dispatch(
        super::Action::OpenOverlay(OverlayKind::ThemePicker),
        &mut app,
        &mut ui,
    );
    super::dispatch(super::Action::OpenSearch, &mut app, &mut ui);
    for ch in "dracula".chars() {
        super::dispatch(super::Action::Input(ch), &mut app, &mut ui);
    }
    super::dispatch(super::Action::Activate, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    assert_eq!(ui.theme.accent, expected_dracula.accent);
    assert_eq!(ui.theme_name.as_deref(), Some("dracula"));
    assert_eq!(app.config.theme_name.as_deref(), Some("dracula"));
    assert!(ui
        .toasts
        .latest()
        .is_some_and(|t| t.message.contains("Theme saved: Dracula")));

    let saved_raw = std::fs::read_to_string(tmp.path().join("config.toml")).unwrap();
    let saved_cfg: AppConfig = toml::from_str(&saved_raw).unwrap();
    assert_eq!(saved_cfg.theme_name.as_deref(), Some("dracula"));

    // 6. Session `--theme` override applies theme without mutating `AppConfig`
    let cfg = AppConfig {
        theme: ThemePreset::Dark,
        theme_name: Some("nord".to_string()),
        ..AppConfig::default()
    };
    let session_ui = super::UiState::from_config_with_theme(&cfg, Some("dracula"));
    assert_eq!(session_ui.theme.accent, expected_dracula.accent);
    assert_eq!(session_ui.theme_name.as_deref(), Some("dracula"));
    assert_eq!(cfg.theme_name.as_deref(), Some("nord"));
}

#[tokio::test]
async fn timed_double_click_enters_folder_while_slow_reclick_only_focuses() {
    use std::time::{Duration, Instant};

    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui, _rx) = build_action_test_env();
    app.active_source = super::ActiveViewSource::Drive {
        drive_id: "d1".into(),
        label: "Docs".into(),
    };
    let folder = crate::models::DriveItem {
        id: "fld-projects".into(),
        drive_id: "d1".into(),
        name: "Projects".into(),
        is_folder: true,
        ..Default::default()
    };
    app.current_items = vec![folder];
    app.active_selected_id = Some("fld-projects".into());
    ui.list_selected = Some(0);
    ui.focus = super::Focus::Nav;

    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();

    let row_rect = ui
        .hitmap
        .region_of(super::HitTarget::ListItem(0))
        .expect("ListItem(0) hit rect");
    let col = row_rect.x + 2;
    let row = row_rect.y;

    let t0 = Instant::now();

    // 1. First click on already-selected folder row -> focuses List, MUST NOT enter folder.
    super::handle_click_at(col, row, t0, &mut app, &mut ui);
    assert_eq!(ui.focus, super::Focus::List);
    assert!(
        app.folder_stack.is_empty(),
        "single click on already-selected row must not enter folder"
    );

    // 2. Slow re-click (800ms > 450ms window) -> still MUST NOT enter folder.
    ui.focus = super::Focus::Inspector;
    let t_slow = t0 + Duration::from_millis(800);
    super::handle_click_at(col, row, t_slow, &mut app, &mut ui);
    assert_eq!(ui.focus, super::Focus::List);
    assert!(
        app.folder_stack.is_empty(),
        "slow re-click (>450ms) on already-selected row must only focus pane, not enter folder"
    );

    // 3. Fast double-click (150ms <= 450ms window) -> MUST enter folder!
    let t_fast = t_slow + Duration::from_millis(150);
    super::handle_click_at(col, row, t_fast, &mut app, &mut ui);
    assert_eq!(app.folder_stack.len(), 1);
    assert_eq!(app.folder_stack[0].0, "fld-projects");
}

#[tokio::test]
async fn theme_picker_mouse_hover_filter_preview_cancel_and_confirm() {
    use ratatui::{backend::TestBackend, Terminal};

    use crate::config::EnvVarGuard;
    use crate::ui::overlays::{Overlay, OverlayKind};

    let _guard = crate::config::TEST_ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().to_string_lossy().to_string();
    let _env = EnvVarGuard::set(&[("SHAREPOINT_CONFIG_DIR", Some(cfg_dir.as_str()))]);

    let (mut app, mut ui, _rx) = build_action_test_env();
    let original_accent = ui.theme.accent;

    super::dispatch(
        super::Action::OpenOverlay(OverlayKind::ThemePicker),
        &mut app,
        &mut ui,
    );
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();

    // Pick a visible unselected row from ThemePickerLayout
    let initial_selected = match ui.overlays.last() {
        Some(Overlay::ThemePicker(p)) => p.selected,
        other => panic!("expected ThemePicker, got {other:?}"),
    };
    let (target_idx, target_rect) = ui
        .theme_picker_layout
        .row_rects
        .iter()
        .copied()
        .find(|(idx, _)| *idx != initial_selected)
        .expect("at least one unselected theme row");

    // 1. Hover sets theme_picker_hover
    super::dispatch(
        super::Action::MouseMove {
            column: target_rect.x + 2,
            row: target_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.theme_picker_hover, Some(target_idx));

    // 2. Clicking filter bar activates typing
    let filter_rect = ui.theme_picker_layout.filter_area;
    super::dispatch(
        super::Action::Click {
            column: filter_rect.x + 2,
            row: filter_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.accepts_text_input());

    // 3. Single-click on unselected row live-previews without closing
    super::dispatch(
        super::Action::Click {
            column: target_rect.x + 2,
            row: target_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));
    match ui.overlays.last() {
        Some(Overlay::ThemePicker(p)) => assert_eq!(p.selected, target_idx),
        _ => unreachable!(),
    }

    // 4. Clicking outside modal reverts theme and closes modal (clearing hover)
    super::dispatch(
        super::Action::Click { column: 0, row: 0 },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());
    assert_eq!(ui.theme_picker_hover, None);
    assert_eq!(ui.theme.accent, original_accent);

    // 5. Re-open, single-click a row to preview, then click already-selected row to confirm & save
    super::dispatch(
        super::Action::OpenOverlay(OverlayKind::ThemePicker),
        &mut app,
        &mut ui,
    );
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    let (confirm_idx, confirm_rect) = ui
        .theme_picker_layout
        .row_rects
        .iter()
        .copied()
        .find(|(idx, _)| *idx != initial_selected)
        .expect("target row");
    super::dispatch(
        super::Action::Click {
            column: confirm_rect.x + 2,
            row: confirm_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));
    // Second click on now-selected row confirms & saves
    super::dispatch(
        super::Action::Click {
            column: confirm_rect.x + 2,
            row: confirm_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());
    assert!(ui.theme_name.is_some());
    assert!(confirm_idx < 100);
    assert!(ui
        .toasts
        .latest()
        .is_some_and(|t| t.message.starts_with("Theme saved:")));
}

#[tokio::test]
async fn image_preview_toolbar_pills_navigate_zoom_fit_and_cycle_protocol() {
    use ratatui::{backend::TestBackend, Terminal};

    use crate::config::EnvVarGuard;
    use crate::ui::overlays::Overlay;

    let _guard = crate::config::TEST_ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().to_string_lossy().to_string();
    let _env = EnvVarGuard::set(&[("SHAREPOINT_CONFIG_DIR", Some(cfg_dir.as_str()))]);

    let (mut app, mut ui, _rx) = build_action_test_env();
    app.current_items = vec![
        crate::models::DriveItem {
            id: "img-1".into(),
            drive_id: "d1".into(),
            name: "alpha.png".into(),
            mime_type: Some("image/png".into()),
            ..Default::default()
        },
        crate::models::DriveItem {
            id: "img-2".into(),
            drive_id: "d1".into(),
            name: "beta.png".into(),
            mime_type: Some("image/png".into()),
            ..Default::default()
        },
    ];
    app.active_selected_id = Some("img-1".into());

    super::dispatch(super::Action::OpenImagePreview, &mut app, &mut ui);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();

    for btn in [
        super::ButtonId::ImagePrev,
        super::ButtonId::ImageNext,
        super::ButtonId::ImageZoomOut,
        super::ButtonId::ImageZoomIn,
        super::ButtonId::ImageZoomFit,
        super::ButtonId::ImageProtocol,
    ] {
        assert!(
            ui.hitmap.region_of(super::HitTarget::Button(btn)).is_some(),
            "missing ImagePreview toolbar pill {btn:?}"
        );
    }

    let click_btn = |btn: super::ButtonId, app: &mut super::AppState, ui: &mut super::UiState| {
        let r = ui
            .hitmap
            .region_of(super::HitTarget::Button(btn))
            .expect("button rect");
        super::dispatch(
            super::Action::Click {
                column: r.x + 1,
                row: r.y,
            },
            app,
            ui,
        );
    };

    click_btn(super::ButtonId::ImageNext, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(Overlay::ImagePreview(ov)) => assert_eq!(ov.index, 1),
        other => panic!("expected ImagePreview, got {other:?}"),
    }

    click_btn(super::ButtonId::ImagePrev, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(Overlay::ImagePreview(ov)) => assert_eq!(ov.index, 0),
        other => panic!("expected ImagePreview, got {other:?}"),
    }

    click_btn(super::ButtonId::ImageZoomIn, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(Overlay::ImagePreview(ov)) => assert_eq!(ov.zoom_pct, 125),
        other => panic!("expected ImagePreview, got {other:?}"),
    }

    click_btn(super::ButtonId::ImageZoomOut, &mut app, &mut ui);
    click_btn(super::ButtonId::ImageZoomOut, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(Overlay::ImagePreview(ov)) => assert_eq!(ov.zoom_pct, 75),
        other => panic!("expected ImagePreview, got {other:?}"),
    }

    click_btn(super::ButtonId::ImageZoomFit, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(Overlay::ImagePreview(ov)) => assert_eq!(ov.zoom_pct, 100),
        other => panic!("expected ImagePreview, got {other:?}"),
    }

    let proto_before = ui.graphics_caps.protocol;
    click_btn(super::ButtonId::ImageProtocol, &mut app, &mut ui);
    assert_ne!(ui.graphics_caps.protocol, proto_before);
}

fn redraw(
    terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
    app: &mut super::AppState,
    ui: &mut super::UiState,
) {
    terminal
        .draw(|f| {
            crate::ui::draw(f, app, ui);
        })
        .unwrap();
}

fn press(
    code: ratatui::crossterm::event::KeyCode,
    mods: ratatui::crossterm::event::KeyModifiers,
    app: &mut super::AppState,
    ui: &mut super::UiState,
) -> bool {
    let key = ratatui::crossterm::event::KeyEvent::new(code, mods);
    let action = crate::ui::event::resolve_key_with_leader(key, ui).expect("key maps to an action");
    super::dispatch(action, app, ui)
}

fn text_preview_env(
    text: &str,
) -> (
    super::AppState,
    super::UiState,
    tokio::sync::mpsc::UnboundedReceiver<super::UiMsg>,
) {
    let (mut app, ui, rx) = build_action_test_env();
    let item = crate::models::DriveItem {
        id: "note-1".into(),
        drive_id: "d1".into(),
        name: "notes.txt".into(),
        size: 64,
        mime_type: Some("text/plain".into()),
        ..Default::default()
    };
    app.current_items = vec![item];
    app.active_selected_id = Some("note-1".into());
    app.set_text_preview("d1", "note-1", text.into());
    (app, ui, rx)
}

#[tokio::test]
async fn drag_selection_persists_after_mouse_up_and_copies_only_on_ctrl_c_or_y() {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::{backend::TestBackend, style::Modifier, Terminal};

    let (mut app, mut ui, _rx) = text_preview_env("Hello SharePoint Selection!");
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    redraw(&mut terminal, &mut app, &mut ui);
    let body = ui.inspector_body_area;
    assert!(body.width > 10 && body.height > 2);

    let select = |app: &mut super::AppState, ui: &mut super::UiState| {
        let (x, y) = (body.x + 1, body.y);
        super::dispatch(super::Action::Click { column: x, row: y }, app, ui);
        assert!(ui.drag_selection.is_pending());
        let (column, row) = (body.x + 16, body.y);
        super::dispatch(super::Action::MouseDrag { column, row }, app, ui);
        assert!(ui.drag_selection.is_active());
        super::dispatch(super::Action::MouseUp { column, row }, app, ui);
    };

    // Mouse-up commits a persistent selection without auto-copying.
    select(&mut app, &mut ui);
    assert!(ui.drag_selection.has_selection());
    assert!(ui.pending_osc52.is_none());
    assert!(ui
        .toasts
        .latest()
        .is_none_or(|t| !t.message.starts_with("Copied")));
    redraw(&mut terminal, &mut app, &mut ui);
    assert!(terminal.backend().buffer()[(body.x + 2, body.y)]
        .modifier
        .contains(Modifier::REVERSED));

    // Ctrl+C copies (clipboard + OSC 52 + toast) instead of quitting; selection stays.
    assert!(!press(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        &mut app,
        &mut ui
    ));
    assert!(!ui.force_quit);
    let osc52 = ui.pending_osc52.take().expect("OSC 52 queued on Ctrl+C");
    assert!(osc52.contains("]52;c;"));
    assert!(ui
        .toasts
        .latest()
        .is_some_and(|t| t.message.starts_with("Copied selection (")));
    assert!(ui.drag_selection.has_selection());

    // `y` copies too, without starting the y-leader.
    assert!(!press(
        KeyCode::Char('y'),
        KeyModifiers::NONE,
        &mut app,
        &mut ui
    ));
    assert!(ui.pending_osc52.take().is_some());
    assert!(ui.leader.is_none());

    // Esc clears the selection and is consumed (focus stays in the inspector).
    assert!(!press(KeyCode::Esc, KeyModifiers::NONE, &mut app, &mut ui));
    assert!(!ui.drag_selection.has_selection());
    assert_eq!(ui.focus, super::Focus::Inspector);
    redraw(&mut terminal, &mut app, &mut ui);
    assert!(!terminal.backend().buffer()[(body.x + 2, body.y)]
        .modifier
        .contains(Modifier::REVERSED));

    // A plain click clears a committed selection; opening an overlay does too.
    select(&mut app, &mut ui);
    let (x, y) = (body.x + 3, body.y + 1);
    super::dispatch(
        super::Action::Click { column: x, row: y },
        &mut app,
        &mut ui,
    );
    super::dispatch(
        super::Action::MouseUp { column: x, row: y },
        &mut app,
        &mut ui,
    );
    assert!(!ui.drag_selection.has_selection());
    select(&mut app, &mut ui);
    let help = super::Action::OpenOverlay(crate::ui::overlays::OverlayKind::Help);
    super::dispatch(help, &mut app, &mut ui);
    assert!(!ui.drag_selection.has_selection());

    // Without a selection Ctrl+C still quits.
    ui.overlays.clear();
    assert!(press(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        &mut app,
        &mut ui
    ));
}

#[tokio::test]
async fn drag_selection_edge_scroll_copies_offscreen_inspector_lines() {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::{backend::TestBackend, Terminal};

    let doc: Vec<String> = (0..80)
        .map(|i| format!("Line {i:02} of the note"))
        .collect();
    let (mut app, mut ui, _rx) = text_preview_env(&doc.join("\n"));
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    redraw(&mut terminal, &mut app, &mut ui);
    let body = ui.inspector_body_area;
    assert_eq!(ui.inspector_scroll.offset, 0);

    super::dispatch(
        super::Action::Click {
            column: body.x + 1,
            row: body.y,
        },
        &mut app,
        &mut ui,
    );
    redraw(&mut terminal, &mut app, &mut ui);
    // Dragging below the pane edge auto-scrolls one line per event.
    for _ in 0..30 {
        super::dispatch(
            super::Action::MouseDrag {
                column: body.x + 7,
                row: body.bottom(),
            },
            &mut app,
            &mut ui,
        );
        redraw(&mut terminal, &mut app, &mut ui);
    }
    assert_eq!(ui.inspector_scroll.offset, 30);
    super::dispatch(
        super::Action::MouseUp {
            column: body.x + 7,
            row: body.bottom(),
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.has_selection());

    assert!(!press(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        &mut app,
        &mut ui
    ));
    assert!(ui.pending_osc52.is_some());
    let copied = ui.drag_selection.selected_text().expect("selection text");
    let lines: Vec<&str> = copied.lines().collect();
    assert_eq!(lines.len(), usize::from(body.height) + 30);
    let first_doc = lines
        .iter()
        .position(|l| l.trim() == "Line 00 of the note")
        .expect("offscreen first line kept in the copy");
    // Every doc line between stays in order; the last row is cut at the release column.
    let last_doc = lines.len() - 1 - first_doc;
    assert_eq!(lines[first_doc + 1].trim(), "Line 01 of the note");
    assert_eq!(lines[lines.len() - 1].trim(), format!("Line {last_doc:02}"));

    // Scrolling back to the top re-projects the fixed highlight onto the first rows.
    ui.inspector_scroll.offset = 0;
    redraw(&mut terminal, &mut app, &mut ui);
    assert!(terminal.backend().buffer()[(body.x + 1, body.y + 1)]
        .modifier
        .contains(ratatui::style::Modifier::REVERSED));
}

#[tokio::test]
async fn pane_divider_drag_resizes_and_clamps_sidebar_and_scrollbar_drag_scrolls_inspector() {
    use ratatui::{backend::TestBackend, Terminal};

    use crate::ui::hitmap::{DividerId, ScrollId};

    let (mut app, mut ui, _rx) = build_action_test_env();
    let long_text = (0..80)
        .map(|i| format!("Line {i:02} of long inspector document"))
        .collect::<Vec<_>>()
        .join("\n");
    let item = crate::models::DriveItem {
        id: "long-1".into(),
        drive_id: "d1".into(),
        name: "long.txt".into(),
        size: 2048,
        mime_type: Some("text/plain".into()),
        ..Default::default()
    };
    app.current_items = vec![item];
    app.active_selected_id = Some("long-1".into());
    app.set_text_preview("d1", "long-1", long_text);

    let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(ui.nav_area.width, 26);

    // 1. Grab Nav divider and drag wider (+8 -> 34), clamp high (60), clamp low (16)
    let div_rect = ui
        .hitmap
        .region_of(super::HitTarget::PaneDivider(DividerId::Nav))
        .expect("Nav PaneDivider hit rect");
    let div_x = div_rect.x + 1;
    super::dispatch(
        super::Action::Click {
            column: div_x,
            row: div_rect.y + 3,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.divider_drag.active_id(), Some(DividerId::Nav));

    super::dispatch(
        super::Action::MouseDrag {
            column: div_x + 8,
            row: div_rect.y + 3,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.nav_width_override, Some(34));

    super::dispatch(
        super::Action::MouseDrag {
            column: 118,
            row: div_rect.y + 3,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.nav_width_override, Some(60));

    super::dispatch(
        super::Action::MouseDrag {
            column: 0,
            row: div_rect.y + 3,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.nav_width_override, Some(16));

    super::dispatch(
        super::Action::MouseUp {
            column: 0,
            row: div_rect.y + 3,
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.divider_drag.is_dragging());

    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(ui.nav_area.width, 16);

    // 2. Scrollbar track click (PageDown) & thumb drag on Inspector scrollbar
    let insp_track_x = ui.inspector_body_area.right().saturating_sub(1);
    let insp_track_y = ui.inspector_body_area.y;
    let Some(super::HitTarget::Scrollbar {
        id: ScrollId::Inspector,
        geom,
    }) = ui.hitmap.hit(insp_track_y, insp_track_x)
    else {
        panic!("expected Inspector scrollbar target");
    };
    assert!(geom.is_scrollable());

    // Click below thumb -> PageDown
    let below_thumb = geom
        .thumb_top
        .saturating_add(geom.thumb_len)
        .min(geom.track.bottom() - 1);
    super::dispatch(
        super::Action::Click {
            column: insp_track_x,
            row: below_thumb,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.inspector_scroll.offset > 0);

    // Redraw to refresh geom, grab thumb, drag to bottom
    terminal
        .draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
    let Some(super::HitTarget::Scrollbar {
        id: ScrollId::Inspector,
        geom: geom2,
    }) = ui.hitmap.hit(insp_track_y, insp_track_x)
    else {
        panic!("expected Inspector scrollbar target after page down");
    };
    super::dispatch(
        super::Action::Click {
            column: insp_track_x,
            row: geom2.thumb_top,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.scrollbar_drag.active_id(), Some(ScrollId::Inspector));
    super::dispatch(
        super::Action::MouseDrag {
            column: insp_track_x,
            row: geom2.track.bottom() + 10,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.inspector_scroll.offset, geom2.max_scroll());
    super::dispatch(
        super::Action::MouseUp {
            column: insp_track_x,
            row: geom2.track.bottom(),
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.scrollbar_drag.is_dragging());

    // 3. Alt+M toggles mouse capture cleanly
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let alt_m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT);
    assert_eq!(
        crate::ui::event::key_to_action(alt_m, super::Focus::List, &ui.keymap, false),
        Some(super::Action::ToggleMouseCapture)
    );
    assert!(ui.hover.capture_enabled);
    super::dispatch(super::Action::ToggleMouseCapture, &mut app, &mut ui);
    assert!(!ui.hover.capture_enabled);
    assert!(ui.mouse_capture_dirty);
    super::dispatch(super::Action::ToggleMouseCapture, &mut app, &mut ui);
    assert!(ui.hover.capture_enabled);
}

#[tokio::test]
async fn wave_s2_pane_zoom_korean_ime_esc_and_status_indicator() {
    use ratatui::{
        backend::TestBackend,
        crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
        Terminal,
    };

    let (mut app, mut ui, _rx) = build_action_test_env();
    app.current_items = vec![crate::models::DriveItem {
        id: "f1".into(),
        drive_id: "d1".into(),
        name: "spec.md".into(),
        size: 120,
        mime_type: Some("text/markdown".into()),
        ..Default::default()
    }];
    app.active_selected_id = Some("f1".into());
    ui.list_selected = Some(0);
    ui.focus = super::Focus::Inspector;

    // 'z' zooms the active Inspector pane
    let z_act = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(z_act, Some(super::Action::ToggleZoom));
    super::dispatch(z_act.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, Some(super::Focus::Inspector));

    // Render zoomed frame -> shows ZOOM indicator & [z] Unzoom pill + hitmap target
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        text.contains("ZOOM"),
        "zoomed frame must show ZOOM:\n{text}"
    );
    let unzoom_hint = if ui.theme.supports_tonal_surfaces() {
        "z Unzoom"
    } else {
        "[z] Unzoom"
    };
    assert!(
        text.contains(unzoom_hint),
        "zoomed frame must show {unzoom_hint}:\n{text}"
    );
    assert!(ui
        .hitmap
        .region_of(super::HitTarget::Button(super::ButtonId::ZoomToggle))
        .is_some());

    // Esc exits zoom cleanly without touching overlays
    let esc_act = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(esc_act, Some(super::Action::CloseOverlay));
    super::dispatch(esc_act.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, None);

    // Korean 'ㅋ' toggles zoom on List pane; Korean Shift+'ㅋ' unzooms
    ui.focus = super::Focus::List;
    let ko_z = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅋ'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(ko_z, Some(super::Action::ToggleZoom));
    super::dispatch(ko_z.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, Some(super::Focus::List));

    let ko_shift_z = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅋ'), KeyModifiers::SHIFT),
        &mut ui,
    );
    assert_eq!(ko_shift_z, Some(super::Action::ToggleZoom));
    super::dispatch(ko_shift_z.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, None);

    // While typing in Search overlay, 'z' inserts text instead of zooming!
    super::dispatch(super::Action::OpenSearch, &mut app, &mut ui);
    let in_search = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(in_search, Some(super::Action::Input('z')));
    assert_eq!(ui.zoomed_pane, None);
}

#[tokio::test]
async fn wave_s2_list_focus_preview_scroll_and_korean_ime() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::layout::Rect;

    let (mut app, mut ui, _rx) = build_action_test_env();
    ui.inspector_scroll.area = Rect::new(60, 0, 60, 22); // body_height = 20, half = 10
    ui.inspector_scroll.total_lines = 100;
    ui.inspector_scroll.offset = 0;

    for focus in [super::Focus::Nav, super::Focus::List] {
        ui.focus = focus;
        ui.inspector_scroll.offset = 0;

        // Shift+J -> +3 lines without moving focus
        let j_dn = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT),
            &mut ui,
        );
        assert_eq!(j_dn, Some(super::Action::PreviewScrollDown));
        super::dispatch(j_dn.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.focus, focus);
        assert_eq!(ui.inspector_scroll.offset, 3);

        // Korean Shift+ㅓ -> +3 lines
        let ko_j = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('ㅓ'), KeyModifiers::SHIFT),
            &mut ui,
        );
        assert_eq!(ko_j, Some(super::Action::PreviewScrollDown));
        super::dispatch(ko_j.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.focus, focus);
        assert_eq!(ui.inspector_scroll.offset, 6);

        // Shift+K and Korean Shift+ㅏ -> -3 lines each
        let k_up = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT),
            &mut ui,
        );
        assert_eq!(k_up, Some(super::Action::PreviewScrollUp));
        super::dispatch(k_up.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.inspector_scroll.offset, 3);

        let ko_k = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('ㅏ'), KeyModifiers::SHIFT),
            &mut ui,
        );
        assert_eq!(ko_k, Some(super::Action::PreviewScrollUp));
        super::dispatch(ko_k.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.inspector_scroll.offset, 0);

        // Ctrl+D and Korean Ctrl+ㅇ -> +10 (half page)
        let ctrl_d = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &mut ui,
        );
        assert_eq!(ctrl_d, Some(super::Action::PreviewScrollHalfPageDown));
        super::dispatch(ctrl_d.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.focus, focus);
        assert_eq!(ui.inspector_scroll.offset, 10);

        let ko_ctrl_d = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('ㅇ'), KeyModifiers::CONTROL),
            &mut ui,
        );
        assert_eq!(ko_ctrl_d, Some(super::Action::PreviewScrollHalfPageDown));
        super::dispatch(ko_ctrl_d.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.inspector_scroll.offset, 20);

        // Ctrl+U and Korean Ctrl+ㅕ -> -10 (half page)
        let ctrl_u = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            &mut ui,
        );
        assert_eq!(ctrl_u, Some(super::Action::PreviewScrollHalfPageUp));
        super::dispatch(ctrl_u.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.inspector_scroll.offset, 10);

        let ko_ctrl_u = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('ㅕ'), KeyModifiers::CONTROL),
            &mut ui,
        );
        assert_eq!(ko_ctrl_u, Some(super::Action::PreviewScrollHalfPageUp));
        super::dispatch(ko_ctrl_u.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.focus, focus);
        assert_eq!(ui.inspector_scroll.offset, 0);
    }
}

#[tokio::test]
async fn wave_s2_which_key_leaders_g_and_y_with_korean_ime_and_popup() {
    use ratatui::{
        backend::TestBackend,
        crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
        Terminal,
    };

    let (mut app, mut ui, _rx) = build_action_test_env();
    app.current_items = vec![
        crate::models::DriveItem {
            id: "item-1".into(),
            drive_id: "drv-1".into(),
            parent_path: "/Docs".into(),
            name: "alpha.md".into(),
            web_url: Some("https://contoso.example/alpha.md".into()),
            ..Default::default()
        },
        crate::models::DriveItem {
            id: "item-2".into(),
            drive_id: "drv-1".into(),
            parent_path: "/Docs".into(),
            name: "beta.md".into(),
            web_url: Some("https://contoso.example/beta.md".into()),
            ..Default::default()
        },
    ];
    app.active_selected_id = Some("item-1".into());
    ui.list_selected = Some(0);
    ui.focus = super::Focus::List;

    // Press 'g' -> opens leader popup and renders which-key card
    let g = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(g, Some(super::Action::BeginLeader('g')));
    super::dispatch(g.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.leader.map(|l| l.leader), Some('g'));

    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let popup_text: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(popup_text.contains("g · Go"), "popup:\n{popup_text}");
    assert!(
        popup_text.contains("Go to Sites / Sidebar"),
        "popup:\n{popup_text}"
    );
    let esc_hint = if ui.theme.supports_tonal_surfaces() {
        "Esc Cancel"
    } else {
        "[Esc] Cancel"
    };
    assert!(popup_text.contains(esc_hint), "popup:\n{popup_text}");

    // Chord 's' -> focuses Nav sidebar and clears leader
    let s = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(s, Some(super::Action::LeaderChord('s')));
    super::dispatch(s.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.focus, super::Focus::Nav);
    assert!(ui.leader.is_none());

    // Korean 'ㅎ' + 'ㅔ' -> gp -> focuses Inspector
    let ko_g = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅎ'), KeyModifiers::NONE),
        &mut ui,
    );
    super::dispatch(ko_g.unwrap(), &mut app, &mut ui);
    let ko_p = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅔ'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(ko_p, Some(super::Action::LeaderChord('p')));
    super::dispatch(ko_p.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.focus, super::Focus::Inspector);

    // gf -> back to Files list, G -> bottom, gg -> top
    for ch in ['g', 'f'] {
        let a = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut ui,
        );
        super::dispatch(a.unwrap(), &mut app, &mut ui);
    }
    assert_eq!(ui.focus, super::Focus::List);

    let shift_g = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
        &mut ui,
    );
    assert_eq!(shift_g, Some(super::Action::ScrollBottom));
    super::dispatch(shift_g.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.list_selected, Some(1));

    for ch in ['g', 'g'] {
        let a = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut ui,
        );
        super::dispatch(a.unwrap(), &mut app, &mut ui);
    }
    assert_eq!(ui.list_selected, Some(0));

    // Yank leader 'y' chords: yl (URL), yp (Path), yi (ID), yy (Quick)
    for (chord, expected_substr) in [
        ('l', "https://contoso.example/alpha.md"),
        ('p', "/Docs/alpha.md"),
        ('i', "item-1"),
        ('y', "https://contoso.example/alpha.md"),
    ] {
        ui.pending_osc52 = None;
        let y_start = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
            &mut ui,
        );
        super::dispatch(y_start.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.leader.map(|l| l.leader), Some('y'));

        let y_chord = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char(chord), KeyModifiers::NONE),
            &mut ui,
        );
        super::dispatch(y_chord.unwrap(), &mut app, &mut ui);
        assert!(ui.leader.is_none());
        assert!(
            ui.pending_osc52.is_some(),
            "y{chord} should emit OSC 52 clipboard sequence"
        );
        let toast_msg = ui.toasts.latest().map(|t| t.message.as_str()).unwrap_or("");
        assert!(
            toast_msg.contains(expected_substr),
            "y{chord} toast '{toast_msg}' should contain '{expected_substr}'"
        );
    }

    // Esc cancels active leader cleanly without unzooming
    ui.zoomed_pane = Some(super::Focus::List);
    super::dispatch(super::Action::BeginLeader('g'), &mut app, &mut ui);
    let cancel = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(cancel, Some(super::Action::CancelLeader));
    super::dispatch(cancel.unwrap(), &mut app, &mut ui);
    assert!(ui.leader.is_none());
    assert_eq!(ui.zoomed_pane, Some(super::Focus::List));
}

#[tokio::test]
async fn wave_s2_destructive_delete_and_overwrite_confirms_require_shift_y() {
    use bitefoundry_tui_chrome::ConfirmFriction;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let router = axum::Router::new().route(
        "/drives/d1/root:/budget.xlsx:/content",
        axum::routing::put(|| async {
            axum::Json(serde_json::json!({"id":"f1","name":"budget.xlsx"}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (mut app, mut ui, mut rx, _) = build_nav_test_env(Some(&base));
    app.active_source = super::ActiveViewSource::Drive {
        drive_id: "d1".into(),
        label: "Docs".into(),
    };
    app.current_items = vec![crate::models::DriveItem {
        id: "f1".into(),
        drive_id: "d1".into(),
        parent_path: "/Docs".into(),
        name: "budget.xlsx".into(),
        size: 4096,
        ..Default::default()
    }];
    app.active_selected_id = Some("f1".into());
    ui.list_selected = Some(0);

    // 1. Delete item opens DestructiveUppercaseY confirm with structured blast_radius
    super::dispatch(super::Action::ConfirmDeleteSelected, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(super::Overlay::Confirm(dlg)) => {
            assert_eq!(dlg.spec.friction, ConfirmFriction::DestructiveUppercaseY);
            assert!(dlg.spec.blast_radius.len() >= 3);
        }
        other => panic!("expected destructive confirm overlay, got {other:?}"),
    }

    // Enter, lowercase 'y', and unshifted Korean 'ㅛ' are IGNORED (modal stays open!)
    for ev in [
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('ㅛ'), KeyModifiers::NONE),
    ] {
        let act = crate::ui::event::resolve_key_with_leader(ev, &mut ui).unwrap();
        super::dispatch(act, &mut app, &mut ui);
        assert!(
            matches!(ui.overlays.last(), Some(super::Overlay::Confirm(_))),
            "key {ev:?} must NOT close/confirm destructive delete"
        );
    }

    // Esc cancels cleanly
    let esc = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut ui,
    )
    .unwrap();
    super::dispatch(esc, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());

    // 2. Overwrite remote file opens DestructiveUppercaseY confirm
    let dir = tempfile::tempdir().unwrap();
    let local_overwrite = dir.path().join("budget.xlsx");
    std::fs::write(&local_overwrite, b"new data").unwrap();
    app.storage
        .upsert_download_baseline(&crate::models::DownloadBaseline {
            local_path: crate::storage::drives::normalize_local_baseline_path(&local_overwrite),
            drive_id: "d1".into(),
            item_id: "f1".into(),
            remote_name: "budget.xlsx".into(),
            e_tag: Some("stale".into()),
            ..Default::default()
        })
        .unwrap();
    super::dispatch(
        super::Action::UploadLocalFile(local_overwrite),
        &mut app,
        &mut ui,
    );
    match ui.overlays.last() {
        Some(super::Overlay::Confirm(dlg)) => {
            assert_eq!(dlg.spec.friction, ConfirmFriction::DestructiveUppercaseY);
            assert_eq!(dlg.spec.title, "Overwrite Remote File");
            assert!(dlg
                .spec
                .blast_radius
                .iter()
                .any(|(k, v)| k == "File" && v == "budget.xlsx"));
        }
        other => panic!("expected overwrite confirm overlay, got {other:?}"),
    }

    // Korean Shift+ㅛ confirms and closes the modal!
    let ko_shift_y = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅛ'), KeyModifiers::SHIFT),
        &mut ui,
    )
    .unwrap();
    assert_eq!(ko_shift_y, super::Action::Input('Y'));
    super::dispatch(ko_shift_y, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap();
    match msg {
        Some(super::UiMsg::ItemUploaded { .. }) => {}
        Some(super::UiMsg::TaskError { error, .. }) => {
            panic!("confirmed overwrite failed: {error}")
        }
        _ => panic!("expected an upload result"),
    }
    server.abort();

    // 3. Safe local QuitConfirm stays Standard friction
    super::dispatch(super::Action::QuitConfirm, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(super::Overlay::Confirm(dlg)) => {
            assert_eq!(dlg.spec.friction, ConfirmFriction::Standard);
        }
        other => panic!("expected standard quit confirm, got {other:?}"),
    }
    let enter = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut ui,
    )
    .unwrap();
    assert!(super::dispatch(enter, &mut app, &mut ui));
}

#[tokio::test]
async fn unconfirmed_upload_of_an_unlisted_name_fails_then_offers_overwrite() {
    use axum::{
        extract::State,
        http::{HeaderMap, Method, StatusCode, Uri},
        Json,
    };
    use bitefoundry_tui_chrome::ConfirmFriction;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<(Method, String, String)>>>;
    async fn graph(
        State(seen): State<Seen>,
        method: Method,
        uri: Uri,
        _headers: HeaderMap,
        body: String,
    ) -> (StatusCode, Json<Value>) {
        let path = uri.path().to_string();
        seen.lock()
            .unwrap()
            .push((method.clone(), path.clone(), body));
        let err = |code: &str| Json(json!({ "error": { "code": code, "message": code } }));
        match (method.as_str(), path.as_str()) {
            ("POST", "/drives/d1/root:/budget.xlsx:/createUploadSession") => {
                (StatusCode::CONFLICT, err("nameAlreadyExists"))
            }
            ("PUT", "/drives/d1/root:/budget.xlsx:/content") => (
                StatusCode::OK,
                Json(json!({ "id": "f1", "name": "budget.xlsx" })),
            ),
            ("GET", "/drives/d1/items/f1") => (
                StatusCode::OK,
                Json(json!({ "id": "f1", "name": "budget.xlsx", "eTag": "remote-etag" })),
            ),
            _ => (StatusCode::NOT_FOUND, err("itemNotFound")),
        }
    }

    let seen = Seen::default();
    let router = axum::Router::new().fallback(graph).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (mut app, mut ui, mut rx, _) = build_nav_test_env(Some(&base));
    app.active_source = super::ActiveViewSource::Drive {
        drive_id: "d1".into(),
        label: "Docs".into(),
    };
    // Only the first page of a long folder is loaded, and budget.xlsx is not on it.
    app.current_items = vec![crate::models::DriveItem {
        id: "a1".into(),
        drive_id: "d1".into(),
        name: "agenda.docx".into(),
        ..Default::default()
    }];
    app.current_items_truncated = true;
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("budget.xlsx");
    std::fs::write(&local, b"new data").unwrap();
    let wait = std::time::Duration::from_secs(5);

    // 1. No confirm and no download baseline: Graph is asked to fail on an existing name.
    super::dispatch(
        super::Action::UploadLocalFile(local.clone()),
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());
    let conflict = tokio::time::timeout(wait, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(conflict, super::UiMsg::UploadNameConflict { .. }));
    {
        let seen = seen.lock().unwrap();
        let session = seen
            .iter()
            .find(|(m, p, _)| m == Method::POST && p.ends_with("/createUploadSession"))
            .expect("upload session request");
        let body: Value = serde_json::from_str(&session.2).unwrap();
        assert_eq!(body["item"]["@microsoft.graph.conflictBehavior"], "fail");
        assert!(seen.iter().all(|(m, ..)| m != Method::PUT), "{seen:?}");
    }

    // 2. The 409 brings up the overwrite confirm; Shift+Y replaces.
    app.apply_ui_msg(conflict, &mut ui);
    match ui.overlays.last() {
        Some(super::Overlay::Confirm(dlg)) => {
            assert_eq!(dlg.spec.friction, ConfirmFriction::DestructiveUppercaseY);
            assert_eq!(dlg.spec.title, "Overwrite Remote File");
        }
        other => panic!("expected overwrite confirm overlay, got {other:?}"),
    }
    let shift_y = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT),
        &mut ui,
    )
    .unwrap();
    super::dispatch(shift_y, &mut app, &mut ui);
    match tokio::time::timeout(wait, rx.recv()).await.unwrap() {
        Some(super::UiMsg::ItemUploaded { .. }) => {}
        Some(super::UiMsg::TaskError { error, .. }) => {
            panic!("confirmed overwrite failed: {error}")
        }
        _ => panic!("expected an upload result"),
    }
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|(m, p, _)| m == Method::PUT && p == "/drives/d1/root:/budget.xlsx:/content"));

    // 3. A download baseline still comes first: its ETag guards the save, no Fail/Replace.
    app.storage
        .upsert_download_baseline(&crate::models::DownloadBaseline {
            local_path: crate::storage::drives::normalize_local_baseline_path(&local),
            drive_id: "d1".into(),
            item_id: "f1".into(),
            remote_name: "budget.xlsx".into(),
            e_tag: Some("local-etag".into()),
            ..Default::default()
        })
        .unwrap();
    seen.lock().unwrap().clear();
    super::dispatch(super::Action::UploadLocalFile(local), &mut app, &mut ui);
    match tokio::time::timeout(wait, rx.recv()).await.unwrap() {
        Some(super::UiMsg::TaskError { error, .. }) => {
            assert!(error.contains("local-etag"), "{error}")
        }
        _ => panic!("a stale ETag must stop the save"),
    }
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(m, ..)| m == Method::GET), "{seen:?}");
    server.abort();
}

#[tokio::test]
async fn wave_s2_color_tiers_and_ascii_icons_render_matrix() {
    use bitefoundry_tui_chrome::{IconSet, ASCII_ICONS};
    use ratatui::{backend::TestBackend, Terminal};

    let tiers = [
        crate::ui::theme::Theme::midnight_dark(),
        crate::ui::theme::Theme::ansi256(),
        crate::ui::theme::Theme::ansi16(),
        crate::ui::theme::Theme::no_color(),
    ];

    for (idx, theme) in tiers.into_iter().enumerate() {
        let (mut app, mut ui, _rx) = build_action_test_env();
        ui.theme = theme;
        ui.icons = IconSet::resolve_with_env(true, None, None);
        assert_eq!(ui.icons, ASCII_ICONS);
        assert!(ui.icons.is_ascii());

        app.sync_busy = true;
        app.current_items = vec![crate::models::DriveItem {
            id: "f1".into(),
            drive_id: "d1".into(),
            name: "README.md".into(),
            size: 512,
            ..Default::default()
        }];
        app.active_selected_id = Some("f1".into());
        ui.list_selected = Some(0);

        let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
        term.draw(|f| {
            crate::ui::draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let rendered: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(
            rendered.is_ascii(),
            "ASCII_ICONS frame for tier {idx} contained non-ASCII chars:\n{rendered}"
        );
    }
}

#[tokio::test]
async fn wave_dd_file_to_folder_and_breadcrumb_root_drop_and_rollback() {
    use std::sync::{Arc, Mutex};

    use axum::{
        extract::Path as AxumPath,
        http::StatusCode,
        routing::{get, patch},
        Json, Router,
    };
    use ratatui::{backend::TestBackend, Terminal};
    use serde_json::{json, Value};
    use tokio::net::TcpListener;

    use crate::{
        auth::{AuthManager, StoredTokens},
        config::{AppConfig, Persona},
        graph::GraphClient,
        models::{DriveInfo, DriveItem},
        storage::Storage,
        sync::{FocusTarget, SyncCommand, SyncController},
    };

    let patch_log: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let log_for_route = Arc::clone(&patch_log);
    let router = Router::new()
        .route(
            "/v1.0/drives/{drive_id}/root",
            get(|AxumPath(drive_id): AxumPath<String>| async move {
                Json(json!({
                    "id": format!("root-id-{drive_id}"),
                    "name": "root",
                    "folder": { "childCount": 0 }
                }))
            }),
        )
        .route(
            "/v1.0/drives/{drive_id}/items/{item_id}",
        patch(
            move |AxumPath((drive_id, item_id)): AxumPath<(String, String)>,
                  Json(body): Json<Value>| {
                let log = Arc::clone(&log_for_route);
                async move {
                    log.lock()
                        .unwrap()
                        .push((drive_id.clone(), item_id.clone(), body.clone()));
                    if item_id == "fail-file" {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({ "error": { "code": "generalException", "message": "boom" } })),
                        );
                    }
                    let new_parent = body["parentReference"]["id"]
                        .as_str()
                        .unwrap_or("root")
                        .to_string();
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": item_id,
                            "name": if item_id == "file-1" { "report.md" } else { "nested.txt" },
                            "size": 42,
                            "file": { "mimeType": "text/plain" },
                            "parentReference": {
                                "driveId": drive_id,
                                "id": new_parent,
                                "path": format!("/drive/root:/{new_parent}")
                            }
                        })),
                    )
                }
            },
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1.0", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let cfg = AppConfig {
        graph_base_url: base_url,
        ..AppConfig::default()
    };
    let auth = AuthManager::from_tokens(
        cfg.clone(),
        StoredTokens {
            access_token: "test-token".into(),
            refresh_token: None,
            expires_at: chrono::Utc::now().timestamp() + 3600,
            client_id: "cid".into(),
            tenant_id: "tid".into(),
            user_id: Some("u1".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "test".into(),
        },
    );
    let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (focus_tx, _focus_rx) = tokio::sync::watch::channel(FocusTarget::default());
    let (nudge_tx, _nudge_rx) = tokio::sync::mpsc::unbounded_channel::<SyncCommand>();
    let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::unbounded_channel::<super::UiMsg>();
    let mut ui = super::UiState::from_config(&cfg);
    let mut app = super::AppState::new(
        cfg,
        Persona::SharePoint,
        auth,
        graph,
        storage,
        sync_ctrl,
        ui_tx,
    );
    app.my_drive = Some(DriveInfo {
        id: "d1".into(),
        name: "OneDrive".into(),
        drive_type: "business".into(),
        ..Default::default()
    });
    app.active_source = super::ActiveViewSource::OneDriveRoot;

    // 1. File -> Folder drop
    let archive_fld = DriveItem {
        id: "fld-dest".into(),
        drive_id: "d1".into(),
        name: "Archive".into(),
        is_folder: true,
        ..Default::default()
    };
    let report = DriveItem {
        id: "file-1".into(),
        drive_id: "d1".into(),
        name: "report.md".into(),
        size: 42,
        ..Default::default()
    };
    app.storage
        .upsert_drive_items(&[archive_fld.clone(), report.clone()])
        .unwrap();
    app.current_items = vec![archive_fld, report];
    app.active_selected_id = Some("file-1".into());

    let mut term = Terminal::new(TestBackend::new(130, 32)).unwrap();
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();

    // Sorted order: folders first -> idx 0 = Archive/, idx 1 = report.md
    let fld_rect = ui.hitmap.region_of(super::HitTarget::ListItem(0)).unwrap();
    let file_rect = ui.hitmap.region_of(super::HitTarget::ListItem(1)).unwrap();

    // Left down on file -> arms item_drag (Pending), NOT drag_selection!
    super::dispatch(
        super::Action::Click {
            column: file_rect.x + 2,
            row: file_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_pending());
    assert!(!ui.drag_selection.is_pending() && !ui.drag_selection.is_active());

    // Drag onto Archive folder -> Active + valid feedback
    super::dispatch(
        super::Action::MouseDrag {
            column: fld_rect.x + 4,
            row: fld_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    let fb = ui.item_drag.active_feedback().expect("valid drop feedback");
    assert!(fb.valid);
    assert_eq!(fb.label, "Archive");
    assert_eq!(fb.position.target().dest_parent_id, "fld-dest");

    // Rendering while active draws ghost and drop indicator without panic
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let frame_text: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        frame_text.contains("report.md"),
        "ghost should render dragged file name"
    );
    assert!(
        frame_text.contains("Drop"),
        "drop indicator badge should render on folder row"
    );

    // Release -> optimistically removes file-1 and sends Graph PATCH
    super::dispatch(
        super::Action::MouseUp {
            column: fld_rect.x + 4,
            row: fld_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(
        !app.current_items.iter().any(|it| it.id == "file-1"),
        "moved item must be optimistically removed from current listing"
    );

    async fn recv_move_msg(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<super::UiMsg>,
    ) -> super::UiMsg {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let msg = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("timed out waiting for ItemMoved / ItemMoveFailed")
                .expect("ui_rx closed");
            if matches!(
                msg,
                super::UiMsg::ItemMoved { .. } | super::UiMsg::ItemMoveFailed { .. }
            ) {
                return msg;
            }
        }
    }

    let msg = recv_move_msg(&mut ui_rx).await;
    assert!(matches!(msg, super::UiMsg::ItemMoved { .. }));
    app.apply_ui_msg(msg, &mut ui);
    assert!(ui
        .toasts
        .latest()
        .is_some_and(|t| t.message.contains("Moved 'report.md' -> 'Archive'")));

    {
        let calls = patch_log.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "d1");
        assert_eq!(calls[0].1, "file-1");
        assert_eq!(calls[0].2["parentReference"]["id"], "fld-dest");
    }

    // 2. File -> Breadcrumb root drop
    app.folder_stack = vec![("fld-sub".into(), "SubFolder".into())];
    let nested = DriveItem {
        id: "file-2".into(),
        drive_id: "d1".into(),
        parent_id: Some("fld-sub".into()),
        name: "nested.txt".into(),
        size: 16,
        ..Default::default()
    };
    app.current_items = vec![nested];
    app.active_selected_id = Some("file-2".into());
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();

    let root_seg = ui
        .hitmap
        .region_of(super::HitTarget::BreadcrumbSegment(0))
        .expect("BreadcrumbSegment(0) must be registered");
    let sub_seg = ui
        .hitmap
        .region_of(super::HitTarget::BreadcrumbSegment(1))
        .expect("BreadcrumbSegment(1) must be registered");
    let nested_rect = ui.hitmap.region_of(super::HitTarget::ListItem(0)).unwrap();

    super::dispatch(
        super::Action::Click {
            column: nested_rect.x + 2,
            row: nested_rect.y,
        },
        &mut app,
        &mut ui,
    );
    // Hovering current folder breadcrumb segment (1) is invalid ("Same folder")
    super::dispatch(
        super::Action::MouseDrag {
            column: sub_seg.x + 1,
            row: sub_seg.y,
        },
        &mut app,
        &mut ui,
    );
    let same_fb = ui
        .item_drag
        .active_feedback()
        .expect("same folder feedback");
    assert!(!same_fb.valid);
    assert_eq!(same_fb.label, "Same folder");

    // Dragging onto root breadcrumb segment (0) is valid ("root")
    super::dispatch(
        super::Action::MouseDrag {
            column: root_seg.x + 2,
            row: root_seg.y,
        },
        &mut app,
        &mut ui,
    );
    let root_fb = ui.item_drag.active_feedback().expect("root drop feedback");
    assert!(root_fb.valid);
    assert_eq!(root_fb.position.target().dest_parent_id, "root");

    super::dispatch(
        super::Action::MouseUp {
            column: root_seg.x + 2,
            row: root_seg.y,
        },
        &mut app,
        &mut ui,
    );
    let msg2 = recv_move_msg(&mut ui_rx).await;
    assert!(matches!(msg2, super::UiMsg::ItemMoved { .. }));
    app.apply_ui_msg(msg2, &mut ui);
    {
        let calls = patch_log.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].1, "file-2");
        assert_eq!(calls[1].2["parentReference"]["id"], "root-id-d1");
    }

    // 3. Move failure rolls back optimistically removed item & shows error toast
    let fail_item = DriveItem {
        id: "fail-file".into(),
        drive_id: "d1".into(),
        parent_id: Some("fld-sub".into()),
        name: "locked.docx".into(),
        size: 100,
        ..Default::default()
    };
    for source in [
        app.active_source.clone(),
        super::ActiveViewSource::SearchResult {
            drive_id: "d1".into(),
            item_id: "fail-file".into(),
            label: "Search Result".into(),
        },
    ] {
        app.active_source = source;
        app.current_items = vec![fail_item.clone()];
        app.active_selected_id = Some("fail-file".into());
        super::dispatch(
            super::Action::MoveItem {
                drive_id: "d1".into(),
                item_id: "fail-file".into(),
                item_name: "locked.docx".into(),
                dest_parent_id: "root".into(),
                dest_label: "My Files".into(),
            },
            &mut app,
            &mut ui,
        );
        assert!(app.current_items.is_empty(), "optimistically removed");
        let fail_msg = recv_move_msg(&mut ui_rx).await;
        assert!(matches!(fail_msg, super::UiMsg::ItemMoveFailed { .. }));
        app.apply_ui_msg(fail_msg, &mut ui);
        assert_eq!(
            app.current_items.len(),
            1,
            "failed move must roll back optimistically removed item"
        );
        assert_eq!(app.current_items[0].id, "fail-file");
        assert!(ui
            .toasts
            .latest()
            .is_some_and(|t| t.level == super::ToastKind::Error && t.message.contains("failed")));
    }

    server.abort();
}

#[tokio::test]
async fn wave_dd_rejects_self_non_folder_cross_drive_and_cancels_on_esc_and_preserves_inspector_selection(
) {
    use ratatui::{backend::TestBackend, Terminal};

    use crate::models::{DriveInfo, DriveItem, SharePointSite};

    let (mut app, mut ui, _rx) = build_action_test_env();
    app.my_drive = Some(DriveInfo {
        id: "d1".into(),
        name: "OneDrive".into(),
        drive_type: "business".into(),
        ..Default::default()
    });
    app.sites = vec![SharePointSite {
        id: "site-2".into(),
        name: "eng".into(),
        display_name: "Engineering".into(),
        is_followed: true,
        ..Default::default()
    }];
    app.site_drives.insert(
        "site-2".into(),
        vec![DriveInfo {
            id: "d2".into(),
            name: "EngDocs".into(),
            drive_type: "documentLibrary".into(),
            site_id: Some("site-2".into()),
            site_name: Some("Engineering".into()),
            ..Default::default()
        }],
    );
    app.active_source = super::ActiveViewSource::OneDriveRoot;
    let own_folder = DriveItem {
        id: "fld-a".into(),
        drive_id: "d1".into(),
        name: "Alpha".into(),
        is_folder: true,
        ..Default::default()
    };
    let remote_folder = DriveItem {
        id: "shortcut-b".into(),
        drive_id: "d1".into(),
        remote_drive_id: Some("d2".into()),
        remote_item_id: Some("remote-fld".into()),
        name: "BetaRemote".into(),
        is_folder: true,
        ..Default::default()
    };
    let file_a = DriveItem {
        id: "file-a".into(),
        drive_id: "d1".into(),
        name: "notes.txt".into(),
        size: 64,
        mime_type: Some("text/plain".into()),
        ..Default::default()
    };
    let file_b = DriveItem {
        id: "file-b".into(),
        drive_id: "d1".into(),
        name: "readme.md".into(),
        size: 64,
        ..Default::default()
    };
    app.current_items = vec![own_folder, remote_folder, file_a, file_b];
    app.active_selected_id = Some("file-a".into());
    app.set_text_preview("d1", "file-a", "Inspector selectable content".into());

    let mut term = Terminal::new(TestBackend::new(130, 32)).unwrap();
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();

    // Sorted order: 0=Alpha/, 1=BetaRemote/, 2=notes.txt, 3=readme.md
    let fld_a_rect = ui.hitmap.region_of(super::HitTarget::ListItem(0)).unwrap();
    let fld_remote_rect = ui.hitmap.region_of(super::HitTarget::ListItem(1)).unwrap();
    let file_a_rect = ui.hitmap.region_of(super::HitTarget::ListItem(2)).unwrap();
    let file_b_rect = ui.hitmap.region_of(super::HitTarget::ListItem(3)).unwrap();

    // Locate EngDocs (d2) sidebar row
    let nav_rows = super::build_nav_rows(&app, &ui);
    let d2_nav_idx = nav_rows
        .iter()
        .position(
            |r| matches!(r, super::NavRow::SharePointLibrary { drive_id, .. } if drive_id == "d2"),
        )
        .expect("d2 library row in nav");
    let d2_nav_rect = ui
        .hitmap
        .region_of(super::HitTarget::NavRow(d2_nav_idx))
        .expect("d2 NavRow rect");

    // 1. Self-drop on folder Alpha -> invalid "Same folder"
    super::dispatch(
        super::Action::Click {
            column: fld_a_rect.x + 2,
            row: fld_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    super::dispatch(
        super::Action::MouseDrag {
            column: fld_a_rect.x + 6,
            row: fld_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    let self_fb = ui.item_drag.active_feedback().expect("self feedback");
    assert!(!self_fb.valid);
    assert_eq!(self_fb.label, "Same folder");

    // 2. Non-folder drop (Alpha -> notes.txt) -> invalid "Not a folder"
    super::dispatch(
        super::Action::MouseDrag {
            column: file_a_rect.x + 2,
            row: file_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    let non_fld_fb = ui.item_drag.active_feedback().expect("non-folder feedback");
    assert!(!non_fld_fb.valid);
    assert_eq!(non_fld_fb.label, "Not a folder");

    // 3. Cross-drive folder drop (Alpha in d1 -> BetaRemote in d2) -> invalid "Different drive"
    super::dispatch(
        super::Action::MouseDrag {
            column: fld_remote_rect.x + 2,
            row: fld_remote_rect.y,
        },
        &mut app,
        &mut ui,
    );
    let remote_fb = ui
        .item_drag
        .active_feedback()
        .expect("cross-drive feedback");
    assert!(!remote_fb.valid);
    assert_eq!(remote_fb.label, "Different drive");

    // 4. Cross-drive sidebar library drop (Alpha in d1 -> EngDocs in d2) -> invalid "Different drive"
    super::dispatch(
        super::Action::MouseDrag {
            column: d2_nav_rect.x + 2,
            row: d2_nav_rect.y,
        },
        &mut app,
        &mut ui,
    );
    let nav_fb = ui
        .item_drag
        .active_feedback()
        .expect("cross-drive nav feedback");
    assert!(!nav_fb.valid);
    assert_eq!(nav_fb.label, "Different drive");

    // Release over invalid target -> cancels cleanly without mutating items
    let before_count = app.current_items.len();
    super::dispatch(
        super::Action::MouseUp {
            column: d2_nav_rect.x + 2,
            row: d2_nav_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert_eq!(app.current_items.len(), before_count);

    // 5. Esc cancels active drag cleanly without unzooming or moving item
    ui.zoomed_pane = Some(super::Focus::List);
    super::dispatch(
        super::Action::Click {
            column: file_a_rect.x + 2,
            row: file_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    super::dispatch(
        super::Action::MouseDrag {
            column: fld_a_rect.x + 2,
            row: fld_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    super::dispatch(super::Action::CloseOverlay, &mut app, &mut ui);
    assert!(ui.item_drag.is_idle());
    assert_eq!(
        ui.zoomed_pane,
        Some(super::Focus::List),
        "Esc cancelling drag must not unzoom"
    );
    // Releasing after Esc cancel is a no-op
    super::dispatch(
        super::Action::MouseUp {
            column: fld_a_rect.x + 2,
            row: fld_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(app.current_items.len(), before_count);
    ui.zoomed_pane = None;

    // 6. Right-click cancels active drag without opening context menu
    super::dispatch(
        super::Action::Click {
            column: file_a_rect.x + 2,
            row: file_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    super::dispatch(
        super::Action::MouseDrag {
            column: fld_a_rect.x + 2,
            row: fld_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    super::dispatch(
        super::Action::OpenContextMenuAt {
            column: fld_a_rect.x + 2,
            row: fld_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.overlays.is_empty());

    // 6b. Opening an overlay cancels active drag
    super::dispatch(
        super::Action::Click {
            column: file_a_rect.x + 2,
            row: file_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    super::dispatch(
        super::Action::MouseDrag {
            column: fld_a_rect.x + 2,
            row: fld_a_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    ui.push_overlay(super::Overlay::help());
    assert!(ui.item_drag.is_idle());
    ui.pop_overlay();

    // 6c. Same-drive sidebar OneDriveMyFiles drop when inside a subfolder is VALID
    app.folder_stack = vec![("fld-a".into(), "Alpha".into())];
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let my_files_idx = super::build_nav_rows(&app, &ui)
        .iter()
        .position(|r| matches!(r, super::NavRow::OneDriveMyFiles))
        .expect("OneDriveMyFiles row");
    let my_files_rect = ui
        .hitmap
        .region_of(super::HitTarget::NavRow(my_files_idx))
        .expect("OneDriveMyFiles rect");
    let file_a_rect2 = ui.hitmap.region_of(super::HitTarget::ListItem(2)).unwrap();
    super::dispatch(
        super::Action::Click {
            column: file_a_rect2.x + 2,
            row: file_a_rect2.y,
        },
        &mut app,
        &mut ui,
    );
    super::dispatch(
        super::Action::MouseDrag {
            column: my_files_rect.x + 2,
            row: my_files_rect.y,
        },
        &mut app,
        &mut ui,
    );
    let my_files_fb = ui
        .item_drag
        .active_feedback()
        .expect("same-drive sidebar feedback");
    assert!(my_files_fb.valid);
    assert_eq!(my_files_fb.position.target().dest_parent_id, "root");
    assert_eq!(my_files_fb.position.target().drive_id, "d1");
    ui.item_drag.cancel();
    app.folder_stack.clear();

    // 7. Alt+Drag on ListItem still uses DragSelectionState (NOT item_drag)
    super::dispatch(
        super::Action::AltClick {
            column: file_b_rect.x + 1,
            row: file_b_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.drag_selection.is_pending());
    super::dispatch(
        super::Action::MouseDrag {
            column: file_b_rect.x + 10,
            row: file_b_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());
    super::dispatch(
        super::Action::MouseUp {
            column: file_b_rect.x + 10,
            row: file_b_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.drag_selection.is_active());

    // 8. Inspector pane text selection remains completely unaffected
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let insp = ui.inspector_body_area;
    assert!(insp.width > 10 && insp.height > 2);
    super::dispatch(
        super::Action::Click {
            column: insp.x + 1,
            row: insp.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.drag_selection.is_pending());
    super::dispatch(
        super::Action::MouseDrag {
            column: insp.x + 12,
            row: insp.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());
    term.draw(|f| {
        crate::ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();
    ui.pending_osc52 = None;
    super::dispatch(
        super::Action::MouseUp {
            column: insp.x + 12,
            row: insp.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.has_selection());
    assert!(ui.pending_osc52.is_none());
}

#[tokio::test]
async fn mouse_move_redraws_only_when_the_hit_target_changes() {
    use crate::ui::hitmap::DividerId;
    use ratatui::layout::{Position, Rect};

    let (_app, mut ui, _rx) = build_action_test_env();
    ui.hitmap
        .add(Rect::new(0, 0, 10, 2), super::HitTarget::ListItem(0));
    ui.hitmap.add(
        Rect::new(10, 0, 1, 5),
        super::HitTarget::PaneDivider(DividerId::List),
    );

    assert!(super::handle_mouse_move(1, 0, &mut ui), "entering a row");
    assert!(!super::handle_mouse_move(5, 1, &mut ui), "within the row");
    assert!(super::handle_mouse_move(10, 1, &mut ui), "onto the divider");
    assert!(
        !super::handle_mouse_move(10, 4, &mut ui),
        "along the divider"
    );
    assert!(super::handle_mouse_move(20, 4, &mut ui), "off every target");
    assert!(!super::handle_mouse_move(30, 6, &mut ui), "empty to empty");
    assert_eq!(ui.hover.pos, Some(Position::new(30, 6)));
}

#[tokio::test]
async fn quick_input_failures_restore_only_the_original_target() {
    use super::{Action, ActiveViewSource, Overlay, UiMsg};
    use crate::ui::app::QuickInputTarget;
    let (mut app, mut ui, _) = build_action_test_env();
    for view in [ActiveViewSource::Recent, ActiveViewSource::SharedWithMe] {
        app.active_source = view;
        super::dispatch(Action::OpenNewFolder, &mut app, &mut ui);
        assert!(ui.overlays.is_empty());
        assert!(ui
            .toasts
            .latest()
            .unwrap()
            .message
            .contains("Switch to a drive"));
    }
    let failed = |target| UiMsg::QuickInputFailed {
        target,
        value: "Draft".into(),
        error: "Denied".into(),
    };
    app.apply_ui_msg(
        failed(QuickInputTarget::RenameItem {
            drive_id: "old".into(),
            item_id: "original".into(),
        }),
        &mut ui,
    );
    let Some(Overlay::QuickInput(input)) = ui.overlays.pop() else {
        panic!()
    };
    assert_eq!(input.target_drive_id.as_deref(), Some("old"));
    assert_eq!(input.target_item_id.as_deref(), Some("original"));
    assert_eq!(input.value, "Draft");
    assert_eq!(input.error.as_deref(), Some("Denied"));
    app.active_source = ActiveViewSource::Drive {
        drive_id: "d".into(),
        label: "Library".into(),
    };
    let folder_failed = || {
        failed(QuickInputTarget::CreateFolder {
            drive_id: "d".into(),
            parent_id: Some("old".into()),
        })
    };
    app.apply_ui_msg(folder_failed(), &mut ui);
    assert!(ui.overlays.is_empty());
    let toast = ui.toasts.latest().unwrap();
    assert_eq!(toast.level, super::ToastKind::Warning);
    assert!(toast.message.contains("d/old: Denied"));
    app.folder_stack.push(("old".into(), "Original".into()));
    app.apply_ui_msg(folder_failed(), &mut ui);
    let Some(Overlay::QuickInput(input)) = ui.overlays.pop() else {
        panic!()
    };
    assert_eq!(input.value, "Draft");
    assert_eq!(input.error.as_deref(), Some("Denied"));
}

#[tokio::test]
async fn quit_counts_all_remote_writes_and_prunes_completed_handles() {
    use super::{Action, ActiveViewSource, Overlay};
    let (mut app, mut ui, _) = build_action_test_env();
    app.active_source = ActiveViewSource::Drive {
        drive_id: "d".into(),
        label: "Library".into(),
    };
    select_only(&mut app, &mut ui, folder("d", "i", "Folder"));
    // On the current-thread runtime no spawned tasks run before we yield.
    for action in [
        Action::UploadClipboardImage,
        Action::CreateAndCopyShareLink,
        Action::ExecuteUploadLocalFile("local.txt".into()),
        Action::CreateFolder {
            name: "Draft".into(),
        },
        Action::RenameItem {
            drive_id: "d".into(),
            item_id: "i".into(),
            new_name: "New".into(),
        },
        Action::ExecuteDelete {
            drive_id: "d".into(),
            item_id: "i".into(),
            name: "Folder".into(),
        },
        Action::MoveItem {
            drive_id: "d".into(),
            item_id: "i".into(),
            item_name: "Folder".into(),
            dest_parent_id: "p".into(),
            dest_label: "Parent".into(),
        },
    ] {
        super::dispatch(action, &mut app, &mut ui);
    }
    assert_eq!(app.in_flight_writes.len(), 7);
    super::dispatch(Action::QuitConfirm, &mut app, &mut ui);
    let Some(Overlay::Confirm(dialog)) = ui.overlays.pop() else {
        panic!()
    };
    assert!(dialog
        .spec
        .summary
        .starts_with("7 upload/file operation(s) still running. Wait and quit?"));
    for handle in &app.in_flight_writes {
        handle.abort();
    }
    for handle in &mut app.in_flight_writes {
        assert!(handle.await.unwrap_err().is_cancelled());
    }
    super::dispatch(Action::QuitConfirm, &mut app, &mut ui);
    assert!(app.in_flight_writes.is_empty());
    let Some(Overlay::Confirm(dialog)) = ui.overlays.last() else {
        panic!()
    };
    assert_eq!(dialog.spec.summary, "Quit SharePoint / OneDrive TUI?");
    assert!(super::dispatch(Action::Activate, &mut app, &mut ui));
    assert!(!ui.force_quit);
}

#[tokio::test]
async fn ctrl_c_force_quits_with_or_without_a_leader() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for leader in [false, true] {
        let (mut app, mut ui, _) = build_action_test_env();
        if leader {
            super::dispatch(super::Action::BeginLeader('g'), &mut app, &mut ui);
            assert!(ui.leader.is_some());
        }
        let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let action = crate::ui::event::resolve_key_with_leader(key, &mut ui).unwrap();
        assert!(super::dispatch(action, &mut app, &mut ui));
        assert!(ui.force_quit);
    }
}
