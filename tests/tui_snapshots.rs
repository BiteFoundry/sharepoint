//! Deterministic Ratatui `TestBackend` snapshot tests for `sharepoint-cli`.
//!
//! Uses `insta` to lock rendered TUI frames across OneDrive and SharePoint modes,
//! responsive Wide/Medium/Narrow layouts, Inspector previews & version history,
//! and modal overlays. All fixtures use fixed virtual POSIX paths, fixed timestamps,
//! explicit themes, and scrubbed config-file paths so snapshots match byte-for-byte
//! on Windows, macOS, and Linux CI.

use std::path::PathBuf;

use ratatui::{
    backend::TestBackend,
    buffer::{Buffer, CellDiffOption},
    Terminal,
};
use sharepoint_cli::{
    auth::{AuthManager, StoredTokens},
    config::{AppConfig, DensityMode, Persona, ThemePreset},
    graph::GraphClient,
    img_preview::{TerminalGraphicsCaps, TerminalImageProtocol},
    models::{DriveInfo, DriveItem, DriveItemVersion, PinnedTarget, SharePointSite, UserProfile},
    storage::Storage,
    sync::{FocusTarget, SyncCommand, SyncController},
    ui::{
        self,
        action::Action,
        app::{ActiveViewSource, AppState, Focus, NarrowPane, UiMsg, UiState},
        overlays::{
            command_palette::CommandPalette,
            context_menu::{ContextMenu, ContextTarget},
            file_picker::{FilePickerEntry, FilePickerMode, FilePickerOverlay},
            links::LinkExtractorOverlay,
            search::SearchOverlay,
            settings::SettingsState,
            HelpOverlay, Overlay,
        },
        theme::Theme,
    },
};
use tokio::sync::{mpsc, watch};
use unicode_width::UnicodeWidthStr;

/// Converts a Ratatui [`Buffer`] into a deterministic, human-readable UTF-8 string
/// suitable for `insta::assert_snapshot!`.
///
/// Each row is extracted cell-by-cell (skipping continuation cells of double-width
/// glyphs), trailing spaces are trimmed per line, and rows are joined with `\n`.
fn buffer_to_snapshot_string(buf: &Buffer) -> String {
    let area = buf.area;
    let mut lines = Vec::with_capacity(area.height as usize);
    for y in area.top()..area.bottom() {
        let mut row = String::with_capacity(area.width as usize);
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell((x, y)) {
                if matches!(cell.diff_option, CellDiffOption::Skip) {
                    continue;
                }
                let sym = cell.symbol();
                if sym.is_empty() {
                    row.push(' ');
                } else {
                    row.push_str(sym);
                }
            }
        }
        lines.push(row.trim_end_matches(' ').to_string());
    }
    lines.join("\n")
}

/// Renders a single frame of the full TUI into a `TestBackend` of size `width x height`
/// and returns its deterministic text snapshot representation.
fn render_snapshot(app: &mut AppState, ui: &mut UiState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    terminal
        .draw(|frame| {
            let _ = ui::draw(frame, app, ui);
        })
        .expect("draw test frame");
    buffer_to_snapshot_string(terminal.backend().buffer())
}

/// Scrubs the host-dependent `Config file` row inside the borderless Settings modal while
/// preserving exact display column alignment for any background pane to the right.
fn scrub_settings_config_file_row(snapshot: &str) -> String {
    const LABEL_PREFIX: &str = " Config file              ";
    const REPLACEMENT_PATH: &str = "/config/sharepoint-cli/config.toml";
    const VALUE_SLOT_WIDTH: usize = 49;

    snapshot
        .lines()
        .map(|line| {
            let Some(start) = line.find(LABEL_PREFIX) else {
                return line.to_string();
            };
            let value_start = start + LABEL_PREFIX.len();
            let rest = &line[value_start..];
            let mut consumed = 0usize;
            let mut suffix_byte = rest.len();
            for (byte_idx, ch) in rest.char_indices() {
                if consumed >= VALUE_SLOT_WIDTH {
                    suffix_byte = byte_idx;
                    break;
                }
                consumed += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
            }
            let suffix = &rest[suffix_byte..];
            let repl_width = UnicodeWidthStr::width(REPLACEMENT_PATH);
            let scrubbed_value = if repl_width <= VALUE_SLOT_WIDTH {
                format!(
                    "{REPLACEMENT_PATH}{}",
                    " ".repeat(VALUE_SLOT_WIDTH - repl_width)
                )
            } else {
                ui::truncate_width(REPLACEMENT_PATH, VALUE_SLOT_WIDTH)
            };
            format!("{}{}{}", &line[..value_start], scrubbed_value, suffix)
                .trim_end_matches(' ')
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn onedrive_root_items() -> Vec<DriveItem> {
    vec![
        DriveItem {
            id: "od-fld-projects".to_string(),
            drive_id: "drv-me".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "Projects".to_string(),
            size: 0,
            is_folder: true,
            child_count: Some(8),
            mime_type: None,
            web_url: Some("https://acme.example/onedrive/Projects".to_string()),
            last_modified_at: Some("2026-11-19T16:10:00Z".to_string()),
            last_modified_by: Some("Alex Chen".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "od-fld-designs".to_string(),
            drive_id: "drv-me".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "Design Assets".to_string(),
            size: 0,
            is_folder: true,
            child_count: Some(14),
            mime_type: None,
            web_url: Some("https://acme.example/onedrive/Design-Assets".to_string()),
            last_modified_at: Some("2026-11-18T11:30:00Z".to_string()),
            last_modified_by: Some("Maya Patel".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "od-file-roadmap".to_string(),
            drive_id: "drv-me".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "q4-roadmap.md".to_string(),
            size: 4_820,
            is_folder: false,
            mime_type: Some("text/markdown".to_string()),
            web_url: Some("https://acme.example/onedrive/q4-roadmap.md".to_string()),
            last_modified_at: Some("2026-11-19T15:45:00Z".to_string()),
            last_modified_by: Some("Alex Chen".to_string()),
            shared_scope: Some("Organization (view)".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "od-file-budget".to_string(),
            drive_id: "drv-me".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "infra-budget-2026.csv".to_string(),
            size: 28_410,
            is_folder: false,
            mime_type: Some("text/csv".to_string()),
            web_url: Some("https://acme.example/onedrive/infra-budget-2026.csv".to_string()),
            last_modified_at: Some("2026-11-17T09:20:00Z".to_string()),
            last_modified_by: Some("Jordan Lee".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "od-file-arch".to_string(),
            drive_id: "drv-me".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "topology-diagram.png".to_string(),
            size: 412_600,
            is_folder: false,
            mime_type: Some("image/png".to_string()),
            web_url: Some("https://acme.example/onedrive/topology-diagram.png".to_string()),
            last_modified_at: Some("2026-11-16T14:05:00Z".to_string()),
            last_modified_by: Some("Alex Chen".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "od-file-release".to_string(),
            drive_id: "drv-me".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "release-checklist.toml".to_string(),
            size: 2_190,
            is_folder: false,
            mime_type: Some("application/toml".to_string()),
            web_url: Some("https://acme.example/onedrive/release-checklist.toml".to_string()),
            last_modified_at: Some("2026-11-15T18:50:00Z".to_string()),
            last_modified_by: Some("Samira Ortiz".to_string()),
            ..Default::default()
        },
    ]
}

fn sharepoint_eng_docs_items() -> Vec<DriveItem> {
    vec![
        DriveItem {
            id: "sp-fld-rfcs".to_string(),
            drive_id: "drv-eng-docs".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "RFCs".to_string(),
            size: 0,
            is_folder: true,
            child_count: Some(19),
            web_url: Some("https://acme.example/sites/engineering/Docs/RFCs".to_string()),
            last_modified_at: Some("2026-11-19T14:55:00Z".to_string()),
            last_modified_by: Some("Maya Patel".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "sp-fld-runbooks".to_string(),
            drive_id: "drv-eng-docs".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "Runbooks".to_string(),
            size: 0,
            is_folder: true,
            child_count: Some(11),
            web_url: Some("https://acme.example/sites/engineering/Docs/Runbooks".to_string()),
            last_modified_at: Some("2026-11-18T20:10:00Z".to_string()),
            last_modified_by: Some("Jordan Lee".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "sp-file-rfc".to_string(),
            drive_id: "drv-eng-docs".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "api-gateway-rfc.md".to_string(),
            size: 8_640,
            is_folder: false,
            mime_type: Some("text/markdown".to_string()),
            web_url: Some(
                "https://acme.example/sites/engineering/Docs/api-gateway-rfc.md".to_string(),
            ),
            last_modified_at: Some("2026-11-19T16:35:00Z".to_string()),
            last_modified_by: Some("Maya Patel".to_string()),
            shared_scope: Some("Organization (edit)".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "sp-file-audit".to_string(),
            drive_id: "drv-eng-docs".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "security-audit-q4.pdf".to_string(),
            size: 1_840_200,
            is_folder: false,
            mime_type: Some("application/pdf".to_string()),
            web_url: Some(
                "https://acme.example/sites/engineering/Docs/security-audit-q4.pdf".to_string(),
            ),
            last_modified_at: Some("2026-11-17T13:10:00Z".to_string()),
            last_modified_by: Some("Samira Ortiz".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "sp-file-slo".to_string(),
            drive_id: "drv-eng-docs".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "slo-dashboard.png".to_string(),
            size: 326_400,
            is_folder: false,
            mime_type: Some("image/png".to_string()),
            web_url: Some(
                "https://acme.example/sites/engineering/Docs/slo-dashboard.png".to_string(),
            ),
            last_modified_at: Some("2026-11-16T08:40:00Z".to_string()),
            last_modified_by: Some("Jordan Lee".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "sp-file-tf".to_string(),
            drive_id: "drv-eng-docs".to_string(),
            parent_id: None,
            parent_path: String::new(),
            name: "terraform-modules.toml".to_string(),
            size: 4_110,
            is_folder: false,
            mime_type: Some("application/toml".to_string()),
            web_url: Some(
                "https://acme.example/sites/engineering/Docs/terraform-modules.toml".to_string(),
            ),
            last_modified_at: Some("2026-11-14T16:05:00Z".to_string()),
            last_modified_by: Some("Alex Chen".to_string()),
            ..Default::default()
        },
    ]
}

fn select_item_by_id(app: &mut AppState, ui: &mut UiState, id: &str) {
    let items = app.sorted_visible_items();
    let idx = items.iter().position(|i| i.id == id).unwrap_or(0);
    app.active_selected_id = items.get(idx).map(|i| i.id.clone());
    ui.list_selected = Some(idx);
    ui.inspector_scroll.offset = 0;
}

struct SnapshotFixture {
    app: AppState,
    ui: UiState,
}

impl SnapshotFixture {
    fn onedrive() -> Self {
        let cfg = AppConfig {
            theme: ThemePreset::Dark,
            density: DensityMode::Cozy,
            show_nav_rail: true,
            inline_images: false,
            render_markup: true,
            notify: true,
            download_dir: "/downloads/sharepoint".to_string(),
            graph_base_url: "https://graph.microsoft.com/v1.0".to_string(),
            ..AppConfig::default()
        };

        let tokens = StoredTokens {
            access_token: "snapshot-token".to_string(),
            refresh_token: None,
            expires_at: 2_000_000_000,
            client_id: "snapshot-client".to_string(),
            tenant_id: "acme-corp".to_string(),
            user_id: Some("usr-alex-chen".to_string()),
            user_display_name: Some("Alex Chen".to_string()),
            user_email: Some("alex.chen@acme.example".to_string()),
            auth_mode: "snapshot".to_string(),
        };
        let auth = AuthManager::from_tokens(cfg.clone(), tokens);
        let graph = GraphClient::new(cfg.clone(), auth.clone()).expect("graph client");
        let storage = Storage::open_in_memory().expect("in-memory sqlite");
        let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
        let (nudge_tx, _nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
        let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
        let (ui_tx, _ui_rx) = mpsc::unbounded_channel::<UiMsg>();

        let mut app = AppState::new(
            cfg.clone(),
            Persona::OneDrive,
            auth,
            graph,
            storage,
            sync_ctrl,
            ui_tx,
        );
        app.download_dir = PathBuf::from("/downloads/sharepoint");
        app.me = Some(UserProfile {
            id: "usr-alex-chen".to_string(),
            display_name: "Alex Chen".to_string(),
            email: Some("alex.chen@acme.example".to_string()),
            job_title: Some("Staff Systems Engineer".to_string()),
            department: Some("Platform Engineering".to_string()),
        });
        app.my_drive = Some(DriveInfo {
            id: "drv-me".to_string(),
            name: "OneDrive".to_string(),
            drive_type: "business".to_string(),
            owner_name: Some("Alex Chen".to_string()),
            quota_total: Some(1_099_511_627_776),
            quota_used: Some(84_210_000_000),
            ..Default::default()
        });
        app.sync_summary = "Synced · FTS5 ready".to_string();

        app.pins = vec![PinnedTarget {
            key: "pin-eng-docs".to_string(),
            kind: "folder".to_string(),
            drive_id: Some("drv-eng-docs".to_string()),
            item_id: None,
            site_id: Some("site-eng".to_string()),
            label: "Engineering Docs".to_string(),
        }];

        app.sites = vec![
            SharePointSite {
                id: "site-eng".to_string(),
                name: "engineering".to_string(),
                display_name: "Acme Engineering".to_string(),
                description: Some("Core platform docs, RFCs & release artifacts".to_string()),
                web_url: Some("https://acme.example/sites/engineering".to_string()),
                is_followed: true,
                ..Default::default()
            },
            SharePointSite {
                id: "site-prod".to_string(),
                name: "product".to_string(),
                display_name: "Product Hub".to_string(),
                description: Some("Quarterly roadmaps & launch plans".to_string()),
                web_url: Some("https://acme.example/sites/product".to_string()),
                is_followed: true,
                ..Default::default()
            },
        ];

        app.site_drives.insert(
            "site-eng".to_string(),
            vec![
                DriveInfo {
                    id: "drv-eng-docs".to_string(),
                    name: "Engineering Docs".to_string(),
                    drive_type: "documentLibrary".to_string(),
                    site_id: Some("site-eng".to_string()),
                    site_name: Some("Acme Engineering".to_string()),
                    ..Default::default()
                },
                DriveInfo {
                    id: "drv-eng-rel".to_string(),
                    name: "Release Artifacts".to_string(),
                    drive_type: "documentLibrary".to_string(),
                    site_id: Some("site-eng".to_string()),
                    site_name: Some("Acme Engineering".to_string()),
                    ..Default::default()
                },
            ],
        );
        app.site_drives.insert(
            "site-prod".to_string(),
            vec![DriveInfo {
                id: "drv-prod-specs".to_string(),
                name: "Roadmap Specs".to_string(),
                drive_type: "documentLibrary".to_string(),
                site_id: Some("site-prod".to_string()),
                site_name: Some("Product Hub".to_string()),
                ..Default::default()
            }],
        );

        app.active_source = ActiveViewSource::OneDriveRoot;
        app.current_items = onedrive_root_items();

        let mut ui = UiState::from_config(&cfg);
        ui.focus = Focus::List;
        ui.theme_preset = ThemePreset::Dark;
        ui.theme = Theme::midnight_dark();
        ui.spinner_tick = 0;
        ui.toasts.clear();
        ui.graphics_caps = TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Kitty,
            ..TerminalGraphicsCaps::default()
        };

        select_item_by_id(&mut app, &mut ui, "od-file-roadmap");
        if let Some(item) = app.active_item() {
            app.item_versions.insert(
                AppState::item_revision_key(&item),
                vec![
                    DriveItemVersion {
                        id: "3.0".to_string(),
                        last_modified_at: Some("2026-11-19T15:45:00Z".to_string()),
                        last_modified_by: Some("Alex Chen".to_string()),
                        size: 4_820,
                    },
                    DriveItemVersion {
                        id: "2.0".to_string(),
                        last_modified_at: Some("2026-11-14T11:20:00Z".to_string()),
                        last_modified_by: Some("Maya Patel".to_string()),
                        size: 4_310,
                    },
                ],
            );
            app.set_text_preview(
                item.effective_drive_id(),
                &item.id,
                "# Q4 Platform Roadmap\n\n\
                 ## Key Milestones\n\
                 - [x] Ship SQLite WAL 4-reader pool\n\
                 - [x] Enable Kitty / Sixel HD previews\n\
                 - [ ] Roll out zero-downtime edge sync\n\n\
                 ## Links\n\
                 - [Architecture RFC](https://docs.acme.example/rfc-412)\n\
                 - [SLO Dashboard](https://metrics.acme.example/platform)"
                    .to_string(),
            );
        }

        Self { app, ui }
    }

    fn sharepoint_library() -> Self {
        let mut fx = Self::onedrive();
        fx.app.persona = Persona::SharePoint;
        fx.app.active_source = ActiveViewSource::Drive {
            drive_id: "drv-eng-docs".to_string(),
            label: "Acme Engineering / Engineering Docs".to_string(),
        };
        fx.app.folder_stack.clear();
        fx.app.current_items = sharepoint_eng_docs_items();
        fx.app.created_share_links.insert(
            "sp-file-rfc".to_string(),
            "https://acme.example/:w:/s/eng/api-gateway-rfc-v2".to_string(),
        );
        select_item_by_id(&mut fx.app, &mut fx.ui, "sp-file-rfc");
        if let Some(item) = fx.app.active_item() {
            fx.app.item_versions.insert(
                AppState::item_revision_key(&item),
                vec![
                    DriveItemVersion {
                        id: "5.0".to_string(),
                        last_modified_at: Some("2026-11-19T16:35:00Z".to_string()),
                        last_modified_by: Some("Maya Patel".to_string()),
                        size: 8_640,
                    },
                    DriveItemVersion {
                        id: "4.0".to_string(),
                        last_modified_at: Some("2026-11-16T10:00:00Z".to_string()),
                        last_modified_by: Some("Alex Chen".to_string()),
                        size: 7_920,
                    },
                ],
            );
            fx.app.set_text_preview(
                item.effective_drive_id(),
                &item.id,
                "# API Gateway v2 RFC\n\n\
                 Owner: Platform Architecture\n\
                 Spec: [OpenAPI Contract](https://api.acme.example/v2/openapi)\n\
                 Telemetry: [Grafana SLOs](https://metrics.acme.example/gateway)\n\
                 Runbook: https://runbooks.acme.example/gateway-failover\n\n\
                 ## Summary\n\
                 - Streaming chunked uploads (> 4 MiB)\n\
                 - Per-tenant adaptive rate limiting\n\
                 - Sub-10ms local FTS5 metadata lookup"
                    .to_string(),
            );
        }
        fx
    }
}

fn deterministic_file_picker() -> FilePickerOverlay {
    FilePickerOverlay {
        current_dir: PathBuf::from("/workspace/acme-platform"),
        entries: vec![
            FilePickerEntry {
                name: "diagrams".to_string(),
                path: PathBuf::from("/workspace/acme-platform/diagrams"),
                is_dir: true,
                size_bytes: 0,
            },
            FilePickerEntry {
                name: "specs".to_string(),
                path: PathBuf::from("/workspace/acme-platform/specs"),
                is_dir: true,
                size_bytes: 0,
            },
            FilePickerEntry {
                name: "q4-architecture-deck.pdf".to_string(),
                path: PathBuf::from("/workspace/acme-platform/q4-architecture-deck.pdf"),
                is_dir: false,
                size_bytes: 2_384_100,
            },
            FilePickerEntry {
                name: "gateway-benchmarks.csv".to_string(),
                path: PathBuf::from("/workspace/acme-platform/gateway-benchmarks.csv"),
                is_dir: false,
                size_bytes: 24_510,
            },
            FilePickerEntry {
                name: "release-notes-v4.md".to_string(),
                path: PathBuf::from("/workspace/acme-platform/release-notes-v4.md"),
                is_dir: false,
                size_bytes: 7_280,
            },
            FilePickerEntry {
                name: "slo-topology.png".to_string(),
                path: PathBuf::from("/workspace/acme-platform/slo-topology.png"),
                is_dir: false,
                size_bytes: 318_920,
            },
        ],
        filter: String::new(),
        selected: 2,
        mode: FilePickerMode::Browse,
        zoxide_dirs: Vec::new(),
        zoxide_query: String::new(),
        zoxide_selected: 0,
        status: Some("Press z for zoxide jump · Enter to upload into Engineering Docs".to_string()),
        error: None,
    }
}

#[test]
fn snapshot_onedrive_three_pane_120x36() {
    let mut fx = SnapshotFixture::onedrive();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_sharepoint_library_versions_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_medium_stacked_80x24() {
    let mut fx = SnapshotFixture::sharepoint_library();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 80, 24);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_narrow_files_72x24() {
    let mut fx = SnapshotFixture::sharepoint_library();
    fx.ui.narrow_pane = NarrowPane::Files;
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 72, 24);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_context_menu_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    let sel_idx = fx.ui.list_selected.unwrap_or(2);
    let mut menu = ContextMenu::build(
        ContextTarget::DriveItem(sel_idx),
        (44, 7),
        fx.app.active_item().as_ref(),
    );
    menu.selected = 1;
    fx.ui.overlays.push(Overlay::context_menu(menu));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_links_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    let item = fx.app.active_item().expect("active sharepoint item");
    let share_url = fx.app.created_share_links.get(&item.id).map(String::as_str);
    let preview = fx.app.text_preview_for(&item);
    let mut links_ov = LinkExtractorOverlay::from_drive_item(&item, share_url, preview);
    links_ov.selected = 2;
    fx.ui.overlays.push(Overlay::links(links_ov));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_file_picker_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    fx.ui
        .overlays
        .push(Overlay::FilePicker(Box::new(deterministic_file_picker())));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_command_palette_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    let mut palette = CommandPalette::new();
    palette.selected = 2;
    fx.ui.overlays.push(Overlay::CommandPalette(palette));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_search_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    fx.app.search_results = vec![
        DriveItem {
            id: "sp-file-rfc".to_string(),
            drive_id: "drv-eng-docs".to_string(),
            parent_path: "/Engineering Docs".to_string(),
            name: "api-gateway-rfc.md".to_string(),
            size: 8_640,
            mime_type: Some("text/markdown".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "od-file-roadmap".to_string(),
            drive_id: "drv-me".to_string(),
            parent_path: "/OneDrive".to_string(),
            name: "q4-roadmap.md".to_string(),
            size: 4_820,
            mime_type: Some("text/markdown".to_string()),
            ..Default::default()
        },
        DriveItem {
            id: "sp-file-audit".to_string(),
            drive_id: "drv-eng-docs".to_string(),
            parent_path: "/Engineering Docs/Security".to_string(),
            name: "security-audit-q4.pdf".to_string(),
            size: 1_840_200,
            mime_type: Some("application/pdf".to_string()),
            ..Default::default()
        },
    ];
    let mut search = SearchOverlay::with_query("rfc".to_string());
    search.selected = 0;
    fx.ui.overlays.push(Overlay::Search(search));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_settings_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    fx.ui
        .overlays
        .push(Overlay::Settings(SettingsState { selected: 3 }));
    let raw = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    let rendered = scrub_settings_config_file_row(&raw);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_help_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    fx.ui.overlays.push(Overlay::Help(HelpOverlay::default()));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_confirm_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    fx.ui.overlays.push(Overlay::confirm(
        "Delete 'api-gateway-rfc.md' from Engineering Docs? This moves the file to the SharePoint recycle bin.",
        Some(Action::Noop),
    ));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_theme_picker_120x36() {
    let mut fx = SnapshotFixture::sharepoint_library();
    let catalog = bitefoundry_theme::discover_themes(&[]);
    let picker = bitefoundry_theme::ThemePickerState::new(catalog, "midnight-dark");
    fx.ui.overlays.push(Overlay::theme_picker(picker));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}
