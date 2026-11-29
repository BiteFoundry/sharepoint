//! Mouse wheel scrolling and hit-tested click dispatch.

use super::super::app::{AppState, Focus, NarrowPane, UiState};
use super::super::drive_view::inspector_body_height;
use super::super::hitmap::{ButtonId, HitTarget};
use super::super::nav_pane::build_nav_rows;
use super::super::overlays::{Overlay, OverlayKind, OverlayOutcome};
use super::{dispatch, dispatch_workspace, navigation, Action};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::MouseScroll { delta, column, row } => {
            let pos = ratatui::layout::Position::new(column, row);
            if ui.inspector_scroll.area.contains(pos) {
                let vh = inspector_body_height(ui.inspector_scroll.area);
                if delta < 0 {
                    ui.inspector_scroll.scroll_up((-delta) as usize);
                } else {
                    ui.inspector_scroll.scroll_down(delta as usize, vh);
                }
            } else if ui.list_scroll.area.contains(pos) {
                let len = app.current_items.len();
                if len > 0 {
                    let cur = ui.list_scroll.selected_idx.unwrap_or(0).min(len - 1);
                    let next = if delta < 0 {
                        cur.saturating_sub(1)
                    } else {
                        (cur + 1).min(len - 1)
                    };
                    navigation::select_list_index(next, app, ui);
                }
            } else if ui.nav_area.contains(pos) {
                let rows = build_nav_rows(app, ui);
                if !rows.is_empty() {
                    let cur = ui.nav_selected.min(rows.len() - 1);
                    ui.nav_selected = if delta < 0 {
                        cur.saturating_sub(1)
                    } else {
                        (cur + 1).min(rows.len() - 1)
                    };
                }
            } else if delta < 0 {
                return Ok(dispatch_workspace(Action::MoveUp, app, ui));
            } else {
                return Ok(dispatch_workspace(Action::MoveDown, app, ui));
            }
            Ok(false)
        }
        other => Err(other),
    }
}

pub(super) fn handle_click(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    let hit = ui.hitmap.hit(row, column);

    if !ui.overlays.is_empty() {
        match hit {
            Some(HitTarget::OverlayItem { index }) => {
                if let Some(top) = ui.overlays.last_mut() {
                    top.select(index);
                }
                return dispatch(Action::Activate, app, ui);
            }
            Some(HitTarget::Button(ButtonId::ConfirmOk)) => {
                return dispatch(Action::Activate, app, ui);
            }
            Some(HitTarget::Button(ButtonId::ConfirmCancel | ButtonId::OverlayClose))
            | Some(HitTarget::OverlayBackdrop)
            | None => {
                return dispatch(Action::CloseOverlay, app, ui);
            }
            Some(HitTarget::Button(ButtonId::PreviewRenderToggle)) => {
                return dispatch(Action::TogglePreviewRenderMode, app, ui);
            }
            Some(HitTarget::Button(ButtonId::ServeHtml)) => {
                return dispatch(Action::ServeActiveHtml, app, ui);
            }
            Some(HitTarget::OverlayBody) => {
                if matches!(ui.overlays.last(), Some(Overlay::HtmlPreview(_))) {
                    if let Some(mut top) = ui.overlays.pop() {
                        let outcome = match &mut top {
                            Overlay::HtmlPreview(ov) => ov.handle_click_at(column, row, ui),
                            _ => OverlayOutcome::Handled,
                        };
                        ui.overlays.push(top);
                        if let OverlayOutcome::Dispatch(next) = outcome {
                            return dispatch_workspace(next, app, ui);
                        }
                    }
                }
                return false;
            }
            _ => return false,
        }
    }

    match hit {
        Some(HitTarget::Pane(focus)) => {
            ui.focus = focus;
        }
        Some(HitTarget::NavRow(idx)) => {
            ui.focus = Focus::Nav;
            ui.nav_selected = idx;
            navigation::activate_nav_row(idx, app, ui);
        }
        Some(HitTarget::ListItem(idx)) => {
            let already_sel = ui.list_scroll.selected_idx == Some(idx);
            ui.focus = Focus::List;
            navigation::select_list_index(idx, app, ui);
            if already_sel {
                return dispatch(Action::Activate, app, ui);
            }
        }
        Some(HitTarget::BreadcrumbUp) => {
            return dispatch(Action::NavigateUp, app, ui);
        }
        Some(HitTarget::PreviewImageChip) => {
            return dispatch(Action::OpenImagePreview, app, ui);
        }
        Some(HitTarget::WebLinkUrl) => {
            return dispatch(Action::OpenActiveWebUrl, app, ui);
        }
        Some(HitTarget::Button(btn)) => match btn {
            ButtonId::Search => return dispatch(Action::OpenSearch, app, ui),
            ButtonId::CommandPalette => {
                return dispatch(Action::OpenOverlay(OverlayKind::CommandPalette), app, ui)
            }
            ButtonId::DensityToggle => return dispatch(Action::ToggleDensity, app, ui),
            ButtonId::SortToggle => return dispatch(Action::CycleSortMode, app, ui),
            ButtonId::Help => return dispatch(Action::OpenOverlay(OverlayKind::Help), app, ui),
            ButtonId::Settings => {
                return dispatch(Action::OpenOverlay(OverlayKind::Settings), app, ui)
            }
            ButtonId::Refresh => return dispatch(Action::RefreshAll, app, ui),
            ButtonId::UploadFile => return dispatch(Action::OpenFilePicker, app, ui),
            ButtonId::NewFolder => return dispatch(Action::OpenNewFolder, app, ui),
            ButtonId::DownloadItem => return dispatch(Action::DownloadSelected, app, ui),
            ButtonId::ShareItem => return dispatch(Action::CreateAndCopyShareLink, app, ui),
            ButtonId::RenameItem => return dispatch(Action::OpenRenameItem, app, ui),
            ButtonId::DeleteItem => return dispatch(Action::ConfirmDeleteSelected, app, ui),
            ButtonId::ImagePreview => return dispatch(Action::OpenImagePreview, app, ui),
            ButtonId::HtmlPreview => return dispatch(Action::OpenHtmlPreview, app, ui),
            ButtonId::ServeHtml => return dispatch(Action::ServeActiveHtml, app, ui),
            ButtonId::PreviewRenderToggle => {
                return dispatch(Action::TogglePreviewRenderMode, app, ui)
            }
            ButtonId::LinksModal => return dispatch(Action::OpenLinkExtractor, app, ui),
            ButtonId::OpenInBrowser => return dispatch(Action::OpenActiveWebUrl, app, ui),
            ButtonId::NarrowSidebar => {
                return dispatch(Action::SelectNarrowPane(NarrowPane::Sidebar), app, ui)
            }
            ButtonId::NarrowFiles => {
                return dispatch(Action::SelectNarrowPane(NarrowPane::Files), app, ui)
            }
            ButtonId::NarrowInspector => {
                return dispatch(Action::SelectNarrowPane(NarrowPane::Inspector), app, ui)
            }
            ButtonId::ConfirmOk | ButtonId::ConfirmCancel | ButtonId::OverlayClose => {}
        },
        _ => {}
    }

    false
}
