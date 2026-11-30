//! Native file/folder drag-and-drop arming, target resolution, and drop execution.

use bitefoundry_tui_mouse::{DragDropOutcome, DragStep, DropFeedback, DropPosition};
use ratatui::layout::{Position, Rect};

use super::super::app::{
    ActiveViewSource, AppState, SharePointDragPayload, SharePointDropTarget, UiState,
};
use super::super::hitmap::HitTarget;
use super::super::nav_pane::{build_nav_rows, NavRow};
use super::{dispatch_workspace, Action};

/// Arms a pending file/folder drag when left-clicking a `ListItem` outside virtual
/// `Recent`/`SharedWithMe` views (and when the item has a valid drive & item ID).
/// Returns `true` when `ui.item_drag` was armed.
pub(super) fn arm_list_item_drag(
    idx: usize,
    pos: Position,
    app: &AppState,
    ui: &mut UiState,
) -> bool {
    if matches!(
        app.active_source,
        ActiveViewSource::Recent | ActiveViewSource::SharedWithMe
    ) {
        return false;
    }
    let items = app.sorted_visible_items();
    let Some(item) = items.get(idx) else {
        return false;
    };
    let drive_id = item.effective_drive_id();
    let item_id = item.effective_item_id();
    if drive_id.trim().is_empty() || item_id.trim().is_empty() {
        return false;
    }
    let current_parent_id = if matches!(app.active_source, ActiveViewSource::SearchResult { .. }) {
        item.parent_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("root")
            .to_string()
    } else {
        app.active_parent_id().unwrap_or_else(|| "root".to_string())
    };
    let payload = SharePointDragPayload {
        item_id: item_id.to_string(),
        name: item.name.clone(),
        drive_id: drive_id.to_string(),
        is_folder: item.is_folder,
        current_parent_id,
    };
    let label = if item.is_folder {
        format!("{}/", item.name)
    } else {
        item.name.clone()
    };
    ui.item_drag.begin_pending(payload, label, pos);
    true
}

/// Advances an engaged item drag gesture and updates hovered drop feedback.
/// Returns `true` when `item_drag` consumed the event.
pub(super) fn handle_drag(column: u16, row: u16, app: &AppState, ui: &mut UiState) -> bool {
    if !ui.item_drag.is_engaged() {
        return false;
    }
    let step = ui.item_drag.on_drag(Position::new(column, row));
    if matches!(step, DragStep::Activated) {
        ui.clicks.reset();
    }
    if matches!(step, DragStep::Activated | DragStep::Moved) {
        let feedback = resolve_drop_feedback(column, row, app, ui);
        ui.item_drag.set_feedback(feedback);
    }
    true
}

/// Completes an engaged item drag on mouse release.
/// Returns `Some(should_quit)` when `item_drag` consumed the release, or `None` when idle.
pub(super) fn handle_up(
    column: u16,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) -> Option<bool> {
    if !ui.item_drag.is_engaged() {
        return None;
    }
    if ui.item_drag.is_active() {
        let feedback = resolve_drop_feedback(column, row, app, ui);
        ui.item_drag.set_feedback(feedback);
    }
    match ui.item_drag.on_up(Position::new(column, row)) {
        DragDropOutcome::Dropped { payload, target } => {
            let dest = target.target();
            Some(dispatch_workspace(
                Action::MoveItem {
                    drive_id: payload.drive_id,
                    item_id: payload.item_id,
                    item_name: payload.name,
                    dest_parent_id: dest.dest_parent_id.clone(),
                    dest_label: dest.label.clone(),
                },
                app,
                ui,
            ))
        }
        DragDropOutcome::ClickedWithoutDrag(_)
        | DragDropOutcome::Cancelled
        | DragDropOutcome::Ignored => Some(false),
    }
}

fn resolve_drop_feedback(
    column: u16,
    row: u16,
    app: &AppState,
    ui: &UiState,
) -> Option<DropFeedback<SharePointDropTarget>> {
    let payload = ui.item_drag.active_payload()?;
    let hit = ui.hitmap.hit(row, column)?;
    let rect = ui
        .hitmap
        .region_of(hit)
        .unwrap_or_else(|| Rect::new(column, row, 1, 1));
    match hit {
        HitTarget::ListItem(target_idx) => resolve_list_item_target(target_idx, rect, payload, app),
        HitTarget::BreadcrumbSegment(seg) => {
            resolve_breadcrumb_segment_target(seg, rect, payload, app)
        }
        HitTarget::BreadcrumbUp => resolve_breadcrumb_up_target(rect, payload, app),
        HitTarget::NavRow(nav_idx) => resolve_nav_row_target(nav_idx, rect, payload, app, ui),
        _ => None,
    }
}

fn resolve_list_item_target(
    target_idx: usize,
    rect: Rect,
    payload: &SharePointDragPayload,
    app: &AppState,
) -> Option<DropFeedback<SharePointDropTarget>> {
    let items = app.sorted_visible_items();
    let target = items.get(target_idx)?;
    let drop_target = SharePointDropTarget {
        drive_id: target.effective_drive_id().to_string(),
        dest_parent_id: target.effective_item_id().to_string(),
        label: target.name.clone(),
    };
    if !target.is_folder {
        return Some(DropFeedback::invalid(
            DropPosition::Into(drop_target),
            rect,
            "Not a folder",
        ));
    }
    if target.effective_item_id() == payload.item_id || target.id == payload.item_id {
        return Some(DropFeedback::invalid(
            DropPosition::Into(drop_target),
            rect,
            "Same folder",
        ));
    }
    if target.effective_drive_id() != payload.drive_id {
        return Some(DropFeedback::invalid(
            DropPosition::Into(drop_target),
            rect,
            "Different drive",
        ));
    }
    Some(DropFeedback::valid(
        DropPosition::Into(drop_target),
        rect,
        target.name.clone(),
    ))
}

fn resolve_breadcrumb_segment_target(
    seg: usize,
    rect: Rect,
    payload: &SharePointDragPayload,
    app: &AppState,
) -> Option<DropFeedback<SharePointDropTarget>> {
    let (active_drive_id, _) = app.active_folder_target()?;
    let (dest_parent_id, label) = if seg == 0 {
        if app.origin_source.is_some() {
            return None;
        }
        let label = app
            .known_drive_label(&active_drive_id)
            .unwrap_or_else(|| app.breadcrumb_root_label());
        ("root".to_string(), label)
    } else {
        let (folder_id, folder_name) = app.folder_stack.get(seg - 1)?;
        (folder_id.clone(), folder_name.clone())
    };
    Some(validate_dest_target(
        active_drive_id,
        dest_parent_id,
        label,
        rect,
        payload,
    ))
}

fn resolve_breadcrumb_up_target(
    rect: Rect,
    payload: &SharePointDragPayload,
    app: &AppState,
) -> Option<DropFeedback<SharePointDropTarget>> {
    let (active_drive_id, _) = app.active_folder_target()?;
    if app.folder_stack.is_empty() {
        return None;
    }
    let (dest_parent_id, label) = if app.folder_stack.len() == 1 {
        if app.origin_source.is_some() {
            return None;
        }
        let label = app
            .known_drive_label(&active_drive_id)
            .unwrap_or_else(|| app.breadcrumb_root_label());
        ("root".to_string(), label)
    } else {
        let (folder_id, folder_name) = &app.folder_stack[app.folder_stack.len() - 2];
        (folder_id.clone(), folder_name.clone())
    };
    Some(validate_dest_target(
        active_drive_id,
        dest_parent_id,
        label,
        rect,
        payload,
    ))
}

fn resolve_nav_row_target(
    nav_idx: usize,
    rect: Rect,
    payload: &SharePointDragPayload,
    app: &AppState,
    ui: &UiState,
) -> Option<DropFeedback<SharePointDropTarget>> {
    let rows = build_nav_rows(app, ui);
    let (drive_id, dest_parent_id, label) = match rows.get(nav_idx)? {
        NavRow::OneDriveMyFiles => {
            let my_drive = app.my_drive.as_ref()?;
            (
                my_drive.id.clone(),
                "root".to_string(),
                "My Files".to_string(),
            )
        }
        NavRow::SharePointLibrary {
            drive_id, label, ..
        } => (drive_id.clone(), "root".to_string(), label.clone()),
        NavRow::PinnedItem {
            drive_id: Some(did),
            item_id,
            label,
            ..
        } => (
            did.clone(),
            item_id.clone().unwrap_or_else(|| "root".to_string()),
            label.clone(),
        ),
        _ => return None,
    };
    Some(validate_dest_target(
        drive_id,
        dest_parent_id,
        label,
        rect,
        payload,
    ))
}

fn validate_dest_target(
    drive_id: String,
    dest_parent_id: String,
    label: String,
    rect: Rect,
    payload: &SharePointDragPayload,
) -> DropFeedback<SharePointDropTarget> {
    let target = SharePointDropTarget {
        drive_id,
        dest_parent_id,
        label: label.clone(),
    };
    if target.drive_id != payload.drive_id {
        DropFeedback::invalid(DropPosition::Into(target), rect, "Different drive")
    } else if target.dest_parent_id == payload.current_parent_id
        || (payload.is_folder && target.dest_parent_id == payload.item_id)
    {
        DropFeedback::invalid(DropPosition::Into(target), rect, "Same folder")
    } else {
        DropFeedback::valid(DropPosition::Into(target), rect, label)
    }
}
