//! Workspace preferences, themes, external links/clipboard, sync refresh, paging, and updates.

use crate::sync::{SyncCommand, SIDEBAR_DRIVE_PREFETCH_SITES};

use super::super::app::{
    copy_text_to_clipboard, ActiveViewSource, AppState, LoadMoreOutcome, UiMsg, UiState,
};
use super::super::overlays::Overlay;
use super::super::theme::Theme;
use super::super::toast::ToastKind;
use super::{dispatch_workspace, Action};

pub(super) fn dispatch_remaining(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    let action = match try_dispatch_prefs_and_theme(action, app, ui) {
        Ok(done) => return done,
        Err(other) => other,
    };
    let action = match try_dispatch_links_and_yank(action, app, ui) {
        Ok(done) => return done,
        Err(other) => other,
    };
    dispatch_sync_and_updates(action, app, ui)
}

fn try_dispatch_prefs_and_theme(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::ToggleNotify => {
            ui.notify = !ui.notify;
            app.save_ui_prefs(ui);
            ui.toast(
                format!("Notifications: {}", if ui.notify { "On" } else { "Off" }),
                ToastKind::Info,
            );
        }
        Action::ToggleDensity => {
            ui.density = ui.density.toggle();
            app.save_ui_prefs(ui);
            ui.toast(
                format!("List density: {}", ui.density.label()),
                ToastKind::Info,
            );
        }
        Action::CycleTheme => {
            ui.theme_preset = ui.theme_preset.next();
            ui.theme_name = None;
            ui.theme = Theme::detect(ui.theme_preset);
            ui.markup_cache = None;
            app.rendered_images.clear();
            app.save_ui_prefs(ui);
            ui.toast(
                format!("Theme: {}", ui.theme_preset.label()),
                ToastKind::Info,
            );
            return Ok(refresh_after_theme_change(app, ui));
        }
        Action::PreviewTheme(tokens) => {
            ui.theme = Theme::from_tokens(&tokens);
            ui.markup_cache = None;
        }
        Action::ApplyTheme { id, label, tokens } => {
            ui.theme = Theme::from_tokens(&tokens);
            ui.theme_name = Some(id.clone());
            ui.markup_cache = None;
            app.rendered_images.clear();
            app.save_theme_name(&id);
            ui.toast(format!("Theme saved: {label}"), ToastKind::Info);
            return Ok(refresh_after_theme_change(app, ui));
        }
        Action::RevertThemePreview { original_tokens } => {
            ui.theme = if ui.theme_name.is_some() {
                if let Some(tokens) = original_tokens {
                    Theme::from_tokens(&tokens)
                } else {
                    Theme::resolve_theme(
                        ui.theme_preset,
                        ui.theme_name.as_deref(),
                        None,
                        &crate::config::config_dir(),
                    )
                }
            } else {
                Theme::detect(ui.theme_preset)
            };
            ui.markup_cache = None;
        }
        Action::ShowDownloadDir => {
            ui.toast(
                format!("Downloads: {}", app.download_dir.display()),
                ToastKind::Info,
            );
        }
        other => return Err(other),
    }
    Ok(false)
}

fn refresh_after_theme_change(app: &mut AppState, ui: &mut UiState) -> bool {
    if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
        dispatch_workspace(Action::LoadPreviewImage, app, ui)
    } else {
        app.ensure_inspector_loaded(ui);
        false
    }
}

fn try_dispatch_links_and_yank(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::OpenActiveWebUrl => {
            if let Some(url) = app.active_item().and_then(|item| item.web_url) {
                return Ok(dispatch_workspace(Action::OpenUrl(url), app, ui));
            }
            ui.toast("No web URL available for selected item", ToastKind::Warning);
        }
        Action::OpenUrl(url) if !bitefoundry_runtime::is_openable_url(&url) => {
            ui.toast("Blocked unsafe URL", ToastKind::Error);
        }
        Action::OpenUrl(url) => match open::that(url.trim()) {
            Ok(()) => ui.toast(format!("Opened {url}"), ToastKind::Info),
            Err(err) => ui.toast(format!("Failed to open browser: {err}"), ToastKind::Error),
        },
        Action::CopyPreviewSource(source) => match copy_text_to_clipboard(&source) {
            Ok(()) => ui.toast("Copied preview source to clipboard", ToastKind::Success),
            Err(err) => ui.toast(format!("Clipboard error: {err}"), ToastKind::Error),
        },
        Action::CopyUrlToClipboard(url) => match copy_text_to_clipboard(&url) {
            Ok(()) => ui.toast(format!("Copied URL: {url}"), ToastKind::Success),
            Err(err) => ui.toast(format!("Clipboard error: {err}"), ToastKind::Error),
        },
        Action::YankSelectedLink => {
            let link = app.active_item().and_then(|item| {
                app.created_share_links
                    .get(&item.id)
                    .cloned()
                    .or(item.web_url)
            });
            if let Some(url) = link {
                yank_value("URL", &url, ui);
            } else {
                ui.toast("No share or web URL for selected item", ToastKind::Warning);
            }
        }
        Action::YankSelectedPath => {
            let path = app
                .active_item()
                .map(|item| item.display_path())
                .unwrap_or_else(|| app.breadcrumb_label());
            yank_value("path", &path, ui);
        }
        Action::YankSelectedId => {
            let id = app
                .active_item()
                .map(|item| item.effective_item_id().to_string())
                .or_else(|| app.active_drive_id());
            if let Some(val) = id {
                yank_value("ID", &val, ui);
            } else {
                ui.toast("No item or drive ID selected", ToastKind::Warning);
            }
        }
        Action::YankSelectedQuick => {
            if let Some(item) = app.active_item() {
                if let Some(url) = app
                    .created_share_links
                    .get(&item.id)
                    .cloned()
                    .or(item.web_url.clone())
                {
                    yank_value("link", &url, ui);
                } else {
                    let path = item.display_path();
                    yank_value("path", &path, ui);
                }
            } else {
                let path = app.breadcrumb_label();
                yank_value("path", &path, ui);
            }
        }
        other => return Err(other),
    }
    Ok(false)
}

fn dispatch_sync_and_updates(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    match action {
        Action::RefreshAll => {
            app.invalidate_active_item_caches(ui);
            let active_sid = app.active_site_id();
            for site in app.sites.iter().skip(SIDEBAR_DRIVE_PREFETCH_SITES) {
                if app.site_drives.contains_key(&site.id)
                    && !ui.collapsed_sites.contains(&site.id)
                    && active_sid.as_deref() != Some(site.id.as_str())
                {
                    app.sync_ctrl.request(SyncCommand::SyncSiteDrives {
                        site_id: site.id.clone(),
                        site_name: Some(site.effective_name().to_string()),
                    });
                }
            }
            app.sync_ctrl.request(SyncCommand::RefreshAll);
            match &app.active_source {
                ActiveViewSource::Recent | ActiveViewSource::SharedWithMe => {
                    // `SyncCommand::RefreshAll` already refreshes Recent and SharedWithMe once.
                    app.bump_virtual_list_seq();
                    app.loading_folder = true;
                }
                ActiveViewSource::SearchResult { .. } => {
                    app.ensure_inspector_loaded(ui);
                }
                ActiveViewSource::OneDriveRoot | ActiveViewSource::Drive { .. } => {
                    app.load_active_folder(ui);
                }
            }
            ui.toast("Refreshing SharePoint & OneDrive...", ToastKind::Info);
        }
        Action::LoadMoreItems => match app.load_more_items(ui) {
            LoadMoreOutcome::Requested(limit) => {
                ui.toast(format!("Loading up to {limit} items..."), ToastKind::Info);
            }
            LoadMoreOutcome::AtMaximum(max) => {
                ui.toast(
                    format!(
                        "The list holds at most {max} items. Use `{} ls --limit` for the rest.",
                        app.persona.bin_name()
                    ),
                    ToastKind::Info,
                );
            }
            LoadMoreOutcome::NothingMore => {
                ui.toast(
                    "Every item in this folder is already loaded",
                    ToastKind::Info,
                );
            }
        },
        Action::CheckForUpdates => {
            let repo = app.config.github_repo.clone();
            let tx = app.ui_tx.clone();
            tokio::spawn(async move {
                match crate::updater::check_or_apply_update(&repo, true, false).await {
                    Ok(res) => {
                        let _ = tx.send(UiMsg::UpdateChecked(res));
                    }
                    Err(err) => {
                        let _ = tx.send(UiMsg::TaskError {
                            label: "Update check".into(),
                            error: format!("{err:#}"),
                        });
                    }
                }
            });
        }

        // Handled by overlays or earlier stages in the dispatch chain
        Action::Input(_)
        | Action::Paste(_)
        | Action::Backspace
        | Action::DeleteForward
        | Action::Tab
        | Action::CursorLeft
        | Action::CursorRight
        | Action::CursorUp
        | Action::CursorDown
        | Action::CursorHome
        | Action::CursorEnd
        | Action::OverlaySubmit
        | Action::OpenContextMenuHere
        | Action::OpenContextMenuAt { .. }
        | Action::Click { .. }
        | Action::AltClick { .. }
        | Action::MouseDrag { .. }
        | Action::MouseUp { .. }
        | Action::MouseMove { .. }
        | Action::MouseZoom { .. }
        | Action::ToggleMouseCapture
        | Action::Quit
        | Action::ForceQuit
        | Action::QuitConfirm
        | Action::Noop
        | Action::Focus(_)
        | Action::NextFocus
        | Action::PrevFocus
        | Action::ToggleZoom
        | Action::Unzoom
        | Action::ToggleNavRail
        | Action::SelectNarrowPane(_)
        | Action::CycleSortMode
        | Action::MoveUp
        | Action::MoveDown
        | Action::ScrollPageUp
        | Action::ScrollPageDown
        | Action::ScrollTop
        | Action::ScrollBottom
        | Action::PreviewScrollDown
        | Action::PreviewScrollUp
        | Action::PreviewScrollHalfPageDown
        | Action::PreviewScrollHalfPageUp
        | Action::BeginLeader(_)
        | Action::LeaderChord(_)
        | Action::CancelLeader
        | Action::GoSidebar
        | Action::GoFiles
        | Action::GoPreview
        | Action::MouseScroll { .. }
        | Action::Activate
        | Action::NavExpand
        | Action::NavCollapse
        | Action::NavigateUp
        | Action::OpenOneDriveRoot
        | Action::OpenRecent
        | Action::OpenSharedWithMe
        | Action::SelectDrive { .. }
        | Action::TogglePinCurrent
        | Action::DownloadSelected
        | Action::OpenFilePicker
        | Action::UploadLocalFile(_)
        | Action::ExecuteUploadLocalFile(_)
        | Action::UploadClipboardImage
        | Action::OpenNewFolder
        | Action::CreateFolder { .. }
        | Action::OpenRenameItem
        | Action::RenameItem { .. }
        | Action::MoveItem { .. }
        | Action::ConfirmDeleteSelected
        | Action::ExecuteDelete { .. }
        | Action::CreateAndCopyShareLink
        | Action::OpenLinkExtractor
        | Action::ToggleShowLinkUrls
        | Action::TogglePreviewRenderMode
        | Action::ToggleInlineImages
        | Action::OpenImagePreview
        | Action::OpenHtmlPreview
        | Action::ServeActiveHtml
        | Action::ServeHtmlInBrowser { .. }
        | Action::LoadPreviewImage
        | Action::CycleImageProtocol
        | Action::DownloadPreviewImage
        | Action::OpenSearch
        | Action::OpenSearchWithQuery(_)
        | Action::SearchLocalFiles(_)
        | Action::SearchRemoteFiles(_)
        | Action::JumpToSearchHit(_)
        | Action::OpenOverlay(_)
        | Action::CloseOverlay
        | Action::ShowToast(_)
        | Action::ToggleNotify
        | Action::ToggleDensity
        | Action::CycleTheme
        | Action::PreviewTheme(_)
        | Action::ApplyTheme { .. }
        | Action::RevertThemePreview { .. }
        | Action::ShowDownloadDir
        | Action::OpenActiveWebUrl
        | Action::OpenUrl(_)
        | Action::CopyPreviewSource(_)
        | Action::CopyUrlToClipboard(_)
        | Action::YankSelectedLink
        | Action::YankSelectedPath
        | Action::YankSelectedId
        | Action::YankSelectedQuick => {}
    }

    false
}

fn yank_value(label: &str, value: &str, ui: &mut UiState) {
    #[cfg(not(test))]
    let _ = copy_text_to_clipboard(value);
    let seq = if std::env::var_os("TMUX").is_some() {
        bitefoundry_tui_mouse::encode_osc52_tmux(value)
    } else {
        bitefoundry_tui_mouse::encode_osc52(value)
    };
    ui.pending_osc52 = Some(seq);
    ui.toast(format!("Copied {label}: {value}"), ToastKind::Success);
}
