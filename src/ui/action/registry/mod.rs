//! Single-source-of-truth action registry (`SHAREPOINT_ACTIONS`) for `which-key` leader popups,
//! scoped responsive hints, `?` Help groups, and Command Palette commands.

mod descriptors;

use bitefoundry_tui_chrome::ActionRegistry;

use super::Action;
use crate::ui::app::Focus;
use crate::ui::overlays::OverlayKind;

pub use descriptors::SHAREPOINT_ACTION_DESCRIPTORS;

/// Logical UI scope for filtering [`SHAREPOINT_ACTIONS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharePointActionScope {
    Nav,
    List,
    Inspector,
}

impl SharePointActionScope {
    #[must_use]
    pub const fn from_focus(focus: Focus) -> Self {
        match focus {
            Focus::Nav => Self::Nav,
            Focus::List | Focus::Overlay => Self::List,
            Focus::Inspector => Self::Inspector,
        }
    }
}

/// Canonical identifier for every action declared in [`SHAREPOINT_ACTIONS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharePointActionId {
    // Leader `g` (Go)
    GoSidebar,
    GoFiles,
    GoPreview,
    GoTop,
    GoBottom,

    // Leader `y` (Yank / Copy)
    YankLink,
    YankPath,
    YankId,
    YankQuick,

    // OneDrive quick views
    OpenOneDriveRoot,
    OpenRecent,
    OpenSharedWithMe,

    // Navigation & Preview scroll
    NextFocus,
    NavigateUp,
    PreviewScrollDown,
    PreviewScrollUp,
    PreviewScrollHalfPageDown,
    PreviewScrollHalfPageUp,
    CycleSortMode,
    LoadMoreItems,

    // File operations
    DownloadSelected,
    OpenFilePicker,
    UploadClipboardImage,
    OpenNewFolder,
    OpenRenameItem,
    ConfirmDeleteSelected,
    CreateAndCopyShareLink,
    OpenActiveWebUrl,

    // Preview & Links
    OpenImagePreview,
    ServeActiveHtml,
    OpenLinkExtractor,
    ToggleShowLinkUrls,
    TogglePreviewRenderMode,
    TogglePinCurrent,
    OpenSearch,
    OpenContextMenuHere,

    // View, Palette & Preferences
    ToggleZoom,
    OpenCommandPalette,
    ToggleNavRail,
    ToggleDensity,
    RefreshAll,
    CycleTheme,
    OpenThemePicker,
    CycleImageProtocol,
    ToggleInlineImages,
    ToggleNotify,
    CheckForUpdates,
    OpenSettings,
    OpenHelp,
    QuitConfirm,
}

impl SharePointActionId {
    /// Converts a registry identifier into a dispatchable [`Action`].
    #[must_use]
    pub fn to_action(self) -> Action {
        match self {
            Self::GoSidebar => Action::GoSidebar,
            Self::GoFiles => Action::GoFiles,
            Self::GoPreview => Action::GoPreview,
            Self::GoTop => Action::ScrollTop,
            Self::GoBottom => Action::ScrollBottom,
            Self::YankLink => Action::YankSelectedLink,
            Self::YankPath => Action::YankSelectedPath,
            Self::YankId => Action::YankSelectedId,
            Self::YankQuick => Action::YankSelectedQuick,
            Self::OpenOneDriveRoot => Action::OpenOneDriveRoot,
            Self::OpenRecent => Action::OpenRecent,
            Self::OpenSharedWithMe => Action::OpenSharedWithMe,
            Self::NextFocus => Action::NextFocus,
            Self::NavigateUp => Action::NavigateUp,
            Self::PreviewScrollDown => Action::PreviewScrollDown,
            Self::PreviewScrollUp => Action::PreviewScrollUp,
            Self::PreviewScrollHalfPageDown => Action::PreviewScrollHalfPageDown,
            Self::PreviewScrollHalfPageUp => Action::PreviewScrollHalfPageUp,
            Self::CycleSortMode => Action::CycleSortMode,
            Self::LoadMoreItems => Action::LoadMoreItems,
            Self::DownloadSelected => Action::DownloadSelected,
            Self::OpenFilePicker => Action::OpenFilePicker,
            Self::UploadClipboardImage => Action::UploadClipboardImage,
            Self::OpenNewFolder => Action::OpenNewFolder,
            Self::OpenRenameItem => Action::OpenRenameItem,
            Self::ConfirmDeleteSelected => Action::ConfirmDeleteSelected,
            Self::CreateAndCopyShareLink => Action::CreateAndCopyShareLink,
            Self::OpenActiveWebUrl => Action::OpenActiveWebUrl,
            Self::OpenImagePreview => Action::OpenImagePreview,
            Self::ServeActiveHtml => Action::ServeActiveHtml,
            Self::OpenLinkExtractor => Action::OpenLinkExtractor,
            Self::ToggleShowLinkUrls => Action::ToggleShowLinkUrls,
            Self::TogglePreviewRenderMode => Action::TogglePreviewRenderMode,
            Self::TogglePinCurrent => Action::TogglePinCurrent,
            Self::OpenSearch => Action::OpenSearch,
            Self::OpenContextMenuHere => Action::OpenContextMenuHere,
            Self::ToggleZoom => Action::ToggleZoom,
            Self::OpenCommandPalette => Action::OpenOverlay(OverlayKind::CommandPalette),
            Self::ToggleNavRail => Action::ToggleNavRail,
            Self::ToggleDensity => Action::ToggleDensity,
            Self::RefreshAll => Action::RefreshAll,
            Self::CycleTheme => Action::CycleTheme,
            Self::OpenThemePicker => Action::OpenOverlay(OverlayKind::ThemePicker),
            Self::CycleImageProtocol => Action::CycleImageProtocol,
            Self::ToggleInlineImages => Action::ToggleInlineImages,
            Self::ToggleNotify => Action::ToggleNotify,
            Self::CheckForUpdates => Action::CheckForUpdates,
            Self::OpenSettings => Action::OpenOverlay(OverlayKind::Settings),
            Self::OpenHelp => Action::OpenOverlay(OverlayKind::Help),
            Self::QuitConfirm => Action::QuitConfirm,
        }
    }
}

/// Single-source-of-truth action registry for the SharePoint & OneDrive TUI.
pub static SHAREPOINT_ACTIONS: ActionRegistry<SharePointActionId, SharePointActionScope> =
    ActionRegistry::new(SHAREPOINT_ACTION_DESCRIPTORS);

/// Human-readable title for the docked `which-key` leader popup.
#[must_use]
pub const fn leader_title(leader: char) -> &'static str {
    match leader {
        'g' => "g · Go",
        'y' => "y · Yank / Copy",
        _ => "Leader",
    }
}
