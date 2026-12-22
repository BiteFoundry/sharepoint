//! Central `Action` enum and `dispatch(action, app, ui) -> bool` router.

mod drag_drop;
mod mouse;
mod mutations;
mod navigation;
mod overlays;
pub mod registry;
mod workspace;

#[cfg(test)]
mod tests;

pub use registry::{leader_title, SharePointActionId, SharePointActionScope, SHAREPOINT_ACTIONS};

use std::path::PathBuf;

use super::app::{AppState, Focus, NarrowPane, UiState};
use super::hitmap::HitTarget;
use super::overlays::context_menu::{ContextMenu, ContextTarget};
use super::overlays::{Overlay, OverlayKind, OverlayOutcome};

#[cfg(test)]
use super::{
    app::{ActiveViewSource, UiMsg},
    drive_view::{inspector_body_height, list_visible_items},
    hitmap::ButtonId,
    nav_pane::{build_nav_rows, NavRow},
    toast::ToastKind,
};

#[cfg(test)]
use self::mouse::handle_click_at;
#[cfg(test)]
use self::navigation::site_row_activation;

pub use self::mouse::handle_move as handle_mouse_move;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Quit,
    ForceQuit,
    QuitConfirm,
    Noop,

    // Focus & layout
    Focus(Focus),
    NextFocus,
    PrevFocus,
    ToggleZoom,
    Unzoom,
    ToggleNavRail,
    SelectNarrowPane(NarrowPane),
    ToggleNotify,
    ToggleDensity,
    CycleTheme,
    PreviewTheme(Box<bitefoundry_theme::ThemeTokens>),
    ApplyTheme {
        id: String,
        label: String,
        tokens: Box<bitefoundry_theme::ThemeTokens>,
    },
    RevertThemePreview {
        original_tokens: Option<Box<bitefoundry_theme::ThemeTokens>>,
    },
    CycleSortMode,
    ShowDownloadDir,

    // Navigation & movement
    MoveUp,
    MoveDown,
    ScrollPageUp,
    ScrollPageDown,
    ScrollTop,
    ScrollBottom,
    PreviewScrollDown,
    PreviewScrollUp,
    PreviewScrollHalfPageDown,
    PreviewScrollHalfPageUp,
    BeginLeader(char),
    LeaderChord(char),
    CancelLeader,
    GoSidebar,
    GoFiles,
    GoPreview,
    YankSelectedLink,
    YankSelectedPath,
    YankSelectedId,
    YankSelectedQuick,
    MouseScroll {
        delta: i32,
        column: u16,
        row: u16,
    },
    Activate,
    /// Sidebar: expand the selected section or site (never collapses), step into an already
    /// expanded one, or open a leaf row.
    NavExpand,
    /// Sidebar: collapse the selected section or site, or step out to its parent row.
    NavCollapse,
    NavigateUp,
    OpenOneDriveRoot,
    OpenRecent,
    OpenSharedWithMe,
    SelectDrive {
        drive_id: String,
        label: String,
    },
    TogglePinCurrent,

    // File operations
    DownloadSelected,
    OpenFilePicker,
    UploadLocalFile(PathBuf),
    ExecuteUploadLocalFile(PathBuf),
    UploadClipboardImage,
    OpenNewFolder,
    CreateFolder {
        name: String,
    },
    OpenRenameItem,
    RenameItem {
        drive_id: String,
        item_id: String,
        new_name: String,
    },
    MoveItem {
        drive_id: String,
        item_id: String,
        item_name: String,
        dest_parent_id: String,
        dest_label: String,
    },
    ConfirmDeleteSelected,
    ExecuteDelete {
        drive_id: String,
        item_id: String,
        name: String,
    },
    CreateAndCopyShareLink,
    OpenActiveWebUrl,

    // Links & image preview
    OpenLinkExtractor,
    ToggleShowLinkUrls,
    TogglePreviewRenderMode,
    OpenUrl(String),
    CopyUrlToClipboard(String),
    CopyPreviewSource(String),
    ToggleInlineImages,
    OpenImagePreview,
    OpenHtmlPreview,
    ServeActiveHtml,
    ServeHtmlInBrowser {
        title: String,
        html: String,
    },
    LoadPreviewImage,
    CycleImageProtocol,
    DownloadPreviewImage,

    // Search & sync
    OpenSearch,
    OpenSearchWithQuery(String),
    SearchLocalFiles(String),
    SearchRemoteFiles(String),
    JumpToSearchHit(usize),
    RefreshAll,
    /// Load one more page of a folder whose listing was cut short.
    LoadMoreItems,

    // Overlay text editing & mouse
    Input(char),
    Paste(String),
    Backspace,
    DeleteForward,
    Tab,
    CursorLeft,
    CursorRight,
    CursorUp,
    CursorDown,
    CursorHome,
    CursorEnd,
    OpenOverlay(OverlayKind),
    CloseOverlay,
    OverlaySubmit,
    OpenContextMenuHere,
    OpenContextMenuAt {
        column: u16,
        row: u16,
    },
    Click {
        column: u16,
        row: u16,
    },
    AltClick {
        column: u16,
        row: u16,
    },
    MouseDrag {
        column: u16,
        row: u16,
    },
    MouseUp {
        column: u16,
        row: u16,
    },
    MouseMove {
        column: u16,
        row: u16,
    },
    MouseZoom {
        delta: i32,
    },
    ToggleMouseCapture,
    ShowToast(String),
    CheckForUpdates,
}

/// Dispatches an `Action`, mutating `app` and `ui`.
/// Returns `true` when the application should exit.
pub fn dispatch(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    // A committed mouse selection turns Ctrl+C / `y` into copy and Esc into clear.
    if ui.drag_selection.has_selection() {
        match action {
            Action::ForceQuit | Action::BeginLeader('y') => {
                mouse::copy_selection(ui);
                return false;
            }
            Action::CloseOverlay => {
                ui.drag_selection.clear();
                return false;
            }
            _ => {}
        }
    }

    if matches!(action, Action::ForceQuit) {
        ui.force_quit = true;
        return true;
    }

    if matches!(action, Action::ToggleMouseCapture) {
        return mouse::handle_toggle_capture(ui);
    }

    if let Action::Click { column, row } = action {
        return mouse::handle_click(column, row, app, ui);
    }

    if let Action::AltClick { column, row } = action {
        return mouse::handle_alt_click(column, row, app, ui);
    }

    if let Action::MouseDrag { column, row } = action {
        return mouse::handle_drag(column, row, app, ui);
    }

    if let Action::MouseUp { column, row } = action {
        return mouse::handle_up(column, row, app, ui);
    }

    if let Action::MouseMove { column, row } = action {
        mouse::handle_move(column, row, ui);
        return false;
    }

    if matches!(action, Action::CloseOverlay) && ui.item_drag.cancel() {
        return false;
    }

    if let Action::OpenContextMenuAt { column, row } = action {
        if ui.item_drag.is_active() {
            ui.item_drag.cancel();
            return false;
        }
        ui.item_drag.cancel();
        if !ui.overlays.is_empty() {
            if matches!(ui.overlays.last(), Some(Overlay::ContextMenu(_))) {
                ui.pop_overlay();
            } else {
                return false;
            }
        }
        let target = match ui.hitmap.hit(row, column) {
            Some(HitTarget::ListItem(idx)) => {
                ui.focus = Focus::List;
                navigation::select_list_index(idx, app, ui);
                ContextTarget::DriveItem(idx)
            }
            Some(HitTarget::Pane(Focus::Inspector))
            | Some(HitTarget::PreviewImageChip)
            | Some(HitTarget::WebLinkUrl) => {
                if app.active_item().is_some() {
                    ui.focus = Focus::Inspector;
                    let idx = ui.list_selected.unwrap_or(0);
                    ContextTarget::DriveItem(idx)
                } else {
                    ContextTarget::Global
                }
            }
            _ => {
                let pos = ratatui::layout::Position::new(column, row);
                if ui.inspector_scroll.area.contains(pos) && app.active_item().is_some() {
                    ui.focus = Focus::Inspector;
                    let idx = ui.list_selected.unwrap_or(0);
                    ContextTarget::DriveItem(idx)
                } else {
                    ContextTarget::Global
                }
            }
        };
        let active_item = app.active_item();
        let menu = ContextMenu::build(target, (column, row), active_item.as_ref());
        ui.push_overlay(Overlay::context_menu(menu));
        return false;
    }

    if matches!(action, Action::OpenContextMenuHere) && ui.overlays.is_empty() {
        let active_item = app.active_item();
        let target =
            if (ui.focus == Focus::List || ui.focus == Focus::Inspector) && active_item.is_some() {
                let idx = ui.list_selected.unwrap_or(0);
                ContextTarget::DriveItem(idx)
            } else {
                ContextTarget::Global
            };
        let anchor = (ui.term_width / 3, ui.term_height / 3);
        let menu = ContextMenu::build(target, anchor, active_item.as_ref());
        ui.push_overlay(Overlay::context_menu(menu));
        return false;
    }

    // Route through top overlay first when any overlay is open
    if let Some(mut top) = ui.overlays.pop() {
        let is_theme_picker = matches!(top, Overlay::ThemePicker(_));
        let outcome = top.handle(&action, app, ui);
        match &outcome {
            OverlayOutcome::Close | OverlayOutcome::CloseAndDispatch(_) => {
                ui.clicks.reset();
                if is_theme_picker {
                    ui.theme_picker_hover = None;
                    ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
                }
            }
            _ => ui.overlays.push(top),
        }
        match outcome {
            OverlayOutcome::Handled | OverlayOutcome::Close => return false,
            OverlayOutcome::Dispatch(next) | OverlayOutcome::CloseAndDispatch(next) => {
                // Route overlay-emitted actions directly to workspace dispatch so they are
                // never swallowed by the still-open overlay that emitted them.
                return dispatch_workspace(next, app, ui);
            }
            OverlayOutcome::NotHandled => {}
        }
    }

    dispatch_workspace(action, app, ui)
}

pub(super) fn dispatch_workspace(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    match action {
        Action::Quit => true,
        Action::QuitConfirm => {
            let message = match app.pending_writes() {
                0 => "Quit SharePoint / OneDrive TUI?".to_string(),
                n => format!("{n} upload/file operation(s) still running. Wait and quit? (Already-sent remote requests may still complete)"),
            };
            ui.push_overlay(Overlay::confirm(message, Some(Action::Quit)));
            false
        }
        Action::Noop => false,
        other => {
            let action = match navigation::try_dispatch(other, app, ui) {
                Ok(quit) => return quit,
                Err(action) => action,
            };
            let action = match mutations::try_dispatch(action, app, ui) {
                Ok(quit) => return quit,
                Err(action) => action,
            };
            let action = match overlays::try_dispatch(action, app, ui) {
                Ok(quit) => return quit,
                Err(action) => action,
            };
            let action = match mouse::try_dispatch(action, app, ui) {
                Ok(quit) => return quit,
                Err(action) => action,
            };
            workspace::dispatch_remaining(action, app, ui)
        }
    }
}
