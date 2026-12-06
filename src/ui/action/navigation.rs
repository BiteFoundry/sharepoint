//! Focus, sidebar tree navigation, file list movement, folder traversal, and pinning actions.

use std::time::Instant;

use bitefoundry_tui_chrome::LeaderState;

use crate::models::{DriveItem, MarkupKind, PinnedTarget};

use super::super::app::{ActiveViewSource, AppState, Focus, NarrowPane, UiMsg, UiState};
use super::super::drive_view::{inspector_body_height, list_visible_items};
use super::super::nav_pane::{build_nav_rows, NavRow};
use super::super::toast::ToastKind;
use super::{dispatch, dispatch_workspace, Action, SharePointActionScope, SHAREPOINT_ACTIONS};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    let action = match try_dispatch_focus_and_layout(action, app, ui) {
        Ok(done) => return Ok(done),
        Err(other) => other,
    };
    let action = match try_dispatch_movement(action, app, ui) {
        Ok(done) => return Ok(done),
        Err(other) => other,
    };
    try_dispatch_sources_and_pins(action, app, ui)
}

fn try_dispatch_focus_and_layout(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::Focus(f) => ui.focus = f,
        Action::NextFocus => {
            ui.focus = match ui.focus {
                Focus::Nav => Focus::List,
                Focus::List => Focus::Inspector,
                Focus::Inspector => {
                    if ui.show_nav_rail {
                        Focus::Nav
                    } else {
                        Focus::List
                    }
                }
                Focus::Overlay => Focus::List,
            };
        }
        Action::PrevFocus => {
            ui.focus = match ui.focus {
                Focus::Nav => Focus::Inspector,
                Focus::List => {
                    if ui.show_nav_rail {
                        Focus::Nav
                    } else {
                        Focus::Inspector
                    }
                }
                Focus::Inspector => Focus::List,
                Focus::Overlay => Focus::List,
            };
        }
        Action::ToggleZoom => {
            if ui.zoomed_pane.is_some() {
                ui.zoomed_pane = None;
            } else {
                let target = match ui.focus {
                    Focus::Inspector => Focus::Inspector,
                    Focus::List => Focus::List,
                    Focus::Nav | Focus::Overlay => {
                        ui.focus = Focus::List;
                        ui.narrow_pane = NarrowPane::Files;
                        Focus::List
                    }
                };
                ui.zoomed_pane = Some(target);
            }
        }
        Action::Unzoom => {
            ui.zoomed_pane = None;
        }
        Action::BeginLeader(ch) => {
            let scope = SharePointActionScope::from_focus(ui.focus);
            if SHAREPOINT_ACTIONS.is_leader(ch, scope) {
                ui.leader = Some(LeaderState::new(ch, Instant::now()));
            }
        }
        Action::LeaderChord(ch) => {
            if let Some(leader) = ui.leader.take() {
                let scope = SharePointActionScope::from_focus(ui.focus);
                if let Some(id) = SHAREPOINT_ACTIONS.resolve_leader_chord(leader.leader, ch, scope)
                {
                    return Ok(dispatch_workspace(id.to_action(), app, ui));
                }
            }
        }
        Action::CancelLeader => {
            ui.leader = None;
        }
        Action::GoSidebar => {
            ui.zoomed_pane = None;
            ui.show_nav_rail = true;
            ui.focus = Focus::Nav;
            ui.narrow_pane = NarrowPane::Sidebar;
        }
        Action::GoFiles => {
            if ui.zoomed_pane.is_some() {
                ui.zoomed_pane = Some(Focus::List);
            }
            ui.focus = Focus::List;
            ui.narrow_pane = NarrowPane::Files;
        }
        Action::GoPreview => {
            if ui.zoomed_pane.is_some() {
                ui.zoomed_pane = Some(Focus::Inspector);
            }
            ui.focus = Focus::Inspector;
            ui.narrow_pane = NarrowPane::Inspector;
            app.ensure_inspector_loaded(ui);
        }
        Action::PreviewScrollDown => {
            let vh = inspector_body_height(ui.inspector_scroll.area);
            ui.inspector_scroll.scroll_down(3, vh);
        }
        Action::PreviewScrollUp => {
            ui.inspector_scroll.scroll_up(3);
        }
        Action::PreviewScrollHalfPageDown => {
            let vh = inspector_body_height(ui.inspector_scroll.area);
            let step = (vh / 2).max(1);
            ui.inspector_scroll.scroll_down(step, vh);
        }
        Action::PreviewScrollHalfPageUp => {
            let vh = inspector_body_height(ui.inspector_scroll.area);
            let step = (vh / 2).max(1);
            ui.inspector_scroll.scroll_up(step);
        }
        Action::ToggleNavRail => {
            ui.show_nav_rail = !ui.show_nav_rail;
            if !ui.show_nav_rail && ui.focus == Focus::Nav {
                ui.focus = Focus::List;
                ui.narrow_pane = NarrowPane::Files;
            }
            app.save_ui_prefs(ui);
        }
        Action::SelectNarrowPane(p) => {
            ui.zoomed_pane = None;
            ui.drag_selection.clear();
            ui.narrow_pane = p;
            ui.focus = match p {
                NarrowPane::Sidebar => Focus::Nav,
                NarrowPane::Files => Focus::List,
                NarrowPane::Inspector => Focus::Inspector,
            };
        }
        Action::CycleSortMode => {
            app.sort_mode = app.sort_mode.next();
            app.reconcile_selection_after_items_update(ui);
            ui.toast(
                format!("Sorted by {}", app.sort_mode.label()),
                ToastKind::Info,
            );
        }
        other => return Err(other),
    }
    if matches!(action, Action::NextFocus | Action::PrevFocus) {
        set_focus(ui, ui.focus);
        ui.zoomed_pane = None;
    }
    Ok(false)
}

/// Moves keyboard focus and shows its pane in the narrow (< 80 columns) single-pane layout.
pub(super) fn set_focus(ui: &mut UiState, focus: Focus) {
    ui.focus = focus;
    ui.narrow_pane = match focus {
        Focus::Nav => NarrowPane::Sidebar,
        Focus::List | Focus::Overlay => NarrowPane::Files,
        Focus::Inspector => NarrowPane::Inspector,
    };
}

fn try_dispatch_movement(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::MoveUp => match ui.focus {
            Focus::Nav => {
                let rows = build_nav_rows(app, ui);
                if !rows.is_empty() {
                    let cur = ui.nav_selected.min(rows.len() - 1);
                    ui.nav_selected = cur.saturating_sub(1);
                }
            }
            Focus::List => {
                let len = app.current_items.len();
                if len > 0 {
                    let cur = ui.list_selected.unwrap_or(0).min(len - 1);
                    select_list_index(cur.saturating_sub(1), app, ui);
                }
            }
            Focus::Inspector => {
                ui.inspector_scroll.scroll_up(2);
            }
            Focus::Overlay => {}
        },
        Action::MoveDown => match ui.focus {
            Focus::Nav => {
                let rows = build_nav_rows(app, ui);
                if !rows.is_empty() {
                    ui.nav_selected = (ui.nav_selected + 1).min(rows.len() - 1);
                }
            }
            Focus::List => {
                let len = app.current_items.len();
                if len > 0 {
                    let cur = ui.list_selected.unwrap_or(0).min(len - 1);
                    select_list_index((cur + 1).min(len - 1), app, ui);
                }
            }
            Focus::Inspector => {
                let vh = inspector_body_height(ui.inspector_scroll.area);
                ui.inspector_scroll.scroll_down(2, vh);
            }
            Focus::Overlay => {}
        },
        Action::ScrollPageUp => match ui.focus {
            Focus::List => page_list_selection(-1, app, ui),
            Focus::Nav => page_nav_selection(-1, app, ui),
            Focus::Inspector | Focus::Overlay => {
                let vh = inspector_body_height(ui.inspector_scroll.area).max(4);
                ui.inspector_scroll.scroll_up(vh / 2);
            }
        },
        Action::ScrollPageDown => match ui.focus {
            Focus::List => page_list_selection(1, app, ui),
            Focus::Nav => page_nav_selection(1, app, ui),
            Focus::Inspector | Focus::Overlay => {
                let vh = inspector_body_height(ui.inspector_scroll.area).max(4);
                ui.inspector_scroll.scroll_down(vh / 2, vh);
            }
        },
        Action::ScrollTop => match ui.focus {
            Focus::Nav => ui.nav_selected = 0,
            Focus::List => select_list_index(0, app, ui),
            Focus::Inspector => ui.inspector_scroll.top(),
            Focus::Overlay => {}
        },
        Action::ScrollBottom => match ui.focus {
            Focus::Nav => {
                let rows = build_nav_rows(app, ui);
                if !rows.is_empty() {
                    ui.nav_selected = rows.len() - 1;
                }
            }
            Focus::List => {
                if !app.current_items.is_empty() {
                    select_list_index(app.current_items.len() - 1, app, ui);
                }
            }
            Focus::Inspector => {
                let vh = inspector_body_height(ui.inspector_scroll.area);
                ui.inspector_scroll.bottom(vh);
            }
            Focus::Overlay => {}
        },
        Action::Activate => match ui.focus {
            Focus::Nav => {
                ui.nav_follow_selected = true;
                activate_nav_row(ui.nav_selected, app, ui);
            }
            Focus::List => {
                if let Some(item) = app.active_item() {
                    if item.is_folder {
                        open_folder_item(&item, app, ui);
                    } else {
                        ui.focus = Focus::Inspector;
                        ui.narrow_pane = NarrowPane::Inspector;
                        app.ensure_inspector_loaded(ui);
                    }
                }
            }
            Focus::Inspector => {
                if let Some(item) = app.active_item() {
                    if item.is_folder {
                        ui.focus = Focus::List;
                        ui.narrow_pane = NarrowPane::Files;
                        open_folder_item(&item, app, ui);
                    } else if item.is_image() {
                        return Ok(dispatch_workspace(Action::OpenImagePreview, app, ui));
                    } else if item.markup_kind() == Some(MarkupKind::Html) {
                        return Ok(dispatch_workspace(Action::OpenHtmlPreview, app, ui));
                    }
                }
            }
            Focus::Overlay => {}
        },
        Action::NavExpand => {
            if ui.focus == Focus::Nav {
                expand_nav_row(ui.nav_selected, app, ui);
            }
        }
        Action::NavCollapse => {
            if ui.focus == Focus::Nav {
                collapse_nav_row(ui.nav_selected, app, ui);
            }
        }
        other => return Err(other),
    }
    if ui.focus == Focus::Nav {
        ui.nav_follow_selected = true;
    }
    Ok(false)
}

fn try_dispatch_sources_and_pins(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::NavigateUp => {
            if app.folder_stack.pop().is_some() {
                // Leaving the top folder of a hop into another drive returns to the view the
                // hop started from: that drive's root is usually not readable (403).
                if app.folder_stack.is_empty() {
                    if let Some(origin) = app.origin_source.take() {
                        app.active_source = origin;
                    }
                }
                app.navigate_to_active_folder(ui);
            } else if ui.focus == Focus::Inspector {
                ui.focus = Focus::List;
                ui.narrow_pane = NarrowPane::Files;
            }
        }
        Action::OpenOneDriveRoot => switch_top_source(ActiveViewSource::OneDriveRoot, app, ui),
        Action::OpenRecent => switch_top_source(ActiveViewSource::Recent, app, ui),
        Action::OpenSharedWithMe => switch_top_source(ActiveViewSource::SharedWithMe, app, ui),
        Action::SelectDrive { drive_id, label } => {
            switch_top_source(ActiveViewSource::Drive { drive_id, label }, app, ui);
        }
        Action::TogglePinCurrent => toggle_pin_current(app, ui),
        other => return Err(other),
    }
    Ok(false)
}

fn switch_top_source(source: ActiveViewSource, app: &mut AppState, ui: &mut UiState) {
    app.initial_persona_library_selected = true;
    app.active_source = source;
    app.origin_source = None;
    app.folder_stack.clear();
    set_focus(ui, Focus::List);
    app.navigate_to_active_folder(ui);
}

fn toggle_pin_current(app: &mut AppState, ui: &mut UiState) {
    let target: Option<(String, String, Option<String>, String)> =
        if let Some(item) = app.active_item().filter(|it| it.is_folder) {
            let eff_drive = item.effective_drive_id().to_string();
            let eff_id = item.effective_item_id().to_string();
            Some((
                format!("folder:{eff_drive}:{eff_id}"),
                eff_drive,
                Some(eff_id),
                item.name.clone(),
            ))
        } else if let Some(drive_id) = app.active_drive_id() {
            let parent_id = app.active_parent_id();
            let scope = parent_id.as_deref().unwrap_or("root");
            Some((
                format!("folder:{drive_id}:{scope}"),
                drive_id,
                parent_id,
                app.breadcrumb_label(),
            ))
        } else {
            None
        };
    if let Some((key, pin_drive_id, item_id, label)) = target {
        if app.pins.iter().any(|p| p.key == key) {
            let _ = app.storage.remove_pin(&key);
            app.pins.retain(|p| p.key != key);
            ui.toast(format!("Unpinned '{label}'"), ToastKind::Info);
        } else {
            let pin = PinnedTarget {
                key,
                kind: "folder".into(),
                drive_id: Some(pin_drive_id),
                item_id,
                site_id: None,
                label: label.clone(),
            };
            let _ = app.storage.upsert_pin(&pin);
            app.pins.push(pin);
            ui.toast(format!("Pinned '{label}'"), ToastKind::Success);
        }
    }
}

fn open_folder_item(item: &DriveItem, app: &mut AppState, ui: &mut UiState) {
    app.initial_persona_library_selected = true;
    let target_drive = item.effective_drive_id().to_string();
    let leave_search = matches!(app.active_source, ActiveViewSource::SearchResult { .. });
    if leave_search || app.active_drive_id().as_deref() != Some(target_drive.as_str()) {
        // A folder opened from Recent / Shared with Me, or one living in a drive outside the
        // sidebar (a `remoteItem` shortcut), remembers where it was opened from, so going up
        // past it returns there instead of listing a drive root the user cannot read.
        let from_list_view = matches!(
            app.active_source,
            ActiveViewSource::Recent | ActiveViewSource::SharedWithMe
        );
        let origin = if from_list_view || !app.is_known_drive(&target_drive) {
            app.return_source_for_hop()
        } else {
            None
        };
        let label = app
            .known_drive_label(&target_drive)
            .unwrap_or_else(|| item.name.clone());
        app.active_source = ActiveViewSource::Drive {
            drive_id: target_drive,
            label,
        };
        app.origin_source = origin;
        app.folder_stack.clear();
    }
    app.folder_stack
        .push((item.effective_item_id().to_string(), item.name.clone()));
    app.navigate_to_active_folder(ui);
}

pub(super) fn select_list_index(idx: usize, app: &mut AppState, ui: &mut UiState) {
    ui.list_follow_selected = true;
    let items = app.sorted_visible_items();
    if items.is_empty() {
        ui.list_selected = None;
        app.active_selected_id = None;
        app.clear_inspector_preview(ui);
        return;
    }
    let clamped = idx.min(items.len() - 1);
    let selected = items[clamped].clone();
    let changed = app.active_selected_id.as_deref() != Some(selected.id.as_str());
    ui.list_selected = Some(clamped);
    app.active_selected_id = Some(selected.id.clone());
    if changed {
        ui.inspector_scroll.top();
        ui.drag_selection.clear();
    }
    app.sync_inspector_preview_for(Some(&selected), ui);
    app.ensure_inspector_loaded(ui);
}

/// Applies one activation of a SharePoint site row and returns whether its libraries must
/// be fetched.
///
/// A site whose libraries are not loaded yet (past the sidebar prefetch, or a failed load)
/// renders collapsed (`▸`); its activation loads them and marks the row expanded so it opens
/// once they arrive (toggling here would collapse it and need a second activation). Only a
/// loaded site toggles collapse.
pub(crate) fn site_row_activation(
    collapsed_sites: &mut std::collections::HashSet<String>,
    site_id: &str,
    drives_loaded: bool,
) -> bool {
    if !drives_loaded {
        collapsed_sites.remove(site_id);
        return true;
    }
    if !collapsed_sites.remove(site_id) {
        collapsed_sites.insert(site_id.to_string());
    }
    false
}

/// Loads a site's document libraries for the sidebar. A failure is shown rather than dropped;
/// the row stays collapsed (`▸`) and activating it again retries.
fn spawn_site_drives_load(app: &AppState, site_id: String, label: String) {
    let graph = app.graph.clone();
    let storage = app.storage.clone();
    let tx = app.ui_tx.clone();
    tokio::spawn(async move {
        match graph.list_site_drives(&site_id, Some(&label)).await {
            Ok(drives) => {
                let _ = storage.upsert_drives(&drives);
                let _ = tx.send(UiMsg::SiteDrivesLoaded { site_id, drives });
            }
            Err(err) => {
                let _ = tx.send(UiMsg::Toast {
                    message: format!("Libraries for {label} failed to load: {err:#}"),
                    kind: ToastKind::Error,
                });
            }
        }
    });
}

/// Moves the file-list selection one visible page (`direction` 1 = down, -1 = up).
fn page_list_selection(direction: i32, app: &mut AppState, ui: &mut UiState) {
    let len = app.current_items.len();
    if len == 0 {
        return;
    }
    let page = list_visible_items(ui.list_area, ui.density);
    let cur = ui.list_selected.unwrap_or(0).min(len - 1);
    let next = if direction < 0 {
        cur.saturating_sub(page)
    } else {
        cur.saturating_add(page).min(len - 1)
    };
    select_list_index(next, app, ui);
}

/// Moves the sidebar selection one visible page (`direction` 1 = down, -1 = up).
fn page_nav_selection(direction: i32, app: &AppState, ui: &mut UiState) {
    let rows = build_nav_rows(app, ui);
    if rows.is_empty() {
        return;
    }
    let page = (ui.nav_area.height.saturating_sub(2) as usize).max(1);
    let cur = ui.nav_selected.min(rows.len() - 1);
    ui.nav_selected = if direction < 0 {
        cur.saturating_sub(page)
    } else {
        cur.saturating_add(page).min(rows.len() - 1)
    };
}

/// `Right` / `l` in the sidebar: expands a collapsed section or site (loading the site's
/// libraries when needed), steps into an expanded one, and opens a leaf row. It never
/// collapses anything; `Left` / `h` does that.
fn expand_nav_row(row_idx: usize, app: &mut AppState, ui: &mut UiState) {
    let rows = build_nav_rows(app, ui);
    let Some(row) = rows.get(row_idx).cloned() else {
        return;
    };
    match row {
        NavRow::SectionHeader {
            section_id,
            collapsed,
            ..
        } => {
            if collapsed {
                ui.collapsed_sections.remove(section_id);
            } else if rows.len() > row_idx + 1
                && !matches!(rows[row_idx + 1], NavRow::SectionHeader { .. })
            {
                ui.nav_selected = row_idx + 1;
            }
        }
        NavRow::SharePointSite {
            site_id,
            label,
            collapsed,
            ..
        } => {
            if !app.site_drives.contains_key(&site_id) {
                ui.collapsed_sites.remove(&site_id);
                spawn_site_drives_load(app, site_id, label);
            } else if collapsed {
                ui.collapsed_sites.remove(&site_id);
            } else if matches!(
                rows.get(row_idx + 1),
                Some(NavRow::SharePointLibrary { .. })
            ) {
                ui.nav_selected = row_idx + 1;
            }
        }
        NavRow::OneDriveMyFiles
        | NavRow::OneDriveRecent
        | NavRow::OneDriveShared
        | NavRow::SharePointLibrary { .. }
        | NavRow::PinnedItem { .. } => activate_nav_row(row_idx, app, ui),
    }
}

/// `Left` / `h` in the sidebar: collapses an expanded section or site; on a collapsed one,
/// or on a row inside one, moves the selection to the parent row (library -> site,
/// site / OneDrive / pinned row -> section header).
fn collapse_nav_row(row_idx: usize, app: &AppState, ui: &mut UiState) {
    let rows = build_nav_rows(app, ui);
    let Some(row) = rows.get(row_idx) else {
        return;
    };
    let parent_where = |pred: &dyn Fn(&NavRow) -> bool| rows[..row_idx].iter().rposition(pred);
    let is_section = |r: &NavRow| matches!(r, NavRow::SectionHeader { .. });
    match row {
        NavRow::SectionHeader {
            section_id,
            collapsed,
            ..
        } => {
            if !*collapsed {
                ui.collapsed_sections.insert(*section_id);
            }
        }
        NavRow::SharePointSite {
            site_id, collapsed, ..
        } => {
            if !*collapsed {
                ui.collapsed_sites.insert(site_id.clone());
            } else if let Some(parent) = parent_where(&is_section) {
                ui.nav_selected = parent;
            }
        }
        NavRow::SharePointLibrary { site_id, .. } => {
            let is_parent_site = |r: &NavRow| matches!(r, NavRow::SharePointSite { site_id: sid, .. } if sid == site_id);
            if let Some(parent) = parent_where(&is_parent_site) {
                ui.nav_selected = parent;
            }
        }
        NavRow::OneDriveMyFiles
        | NavRow::OneDriveRecent
        | NavRow::OneDriveShared
        | NavRow::PinnedItem { .. } => {
            if let Some(parent) = parent_where(&is_section) {
                ui.nav_selected = parent;
            }
        }
    }
}

pub(super) fn activate_nav_row(row_idx: usize, app: &mut AppState, ui: &mut UiState) {
    let rows = build_nav_rows(app, ui);
    let Some(row) = rows.get(row_idx).cloned() else {
        return;
    };
    match row {
        NavRow::SectionHeader { section_id, .. } => {
            if !ui.collapsed_sections.remove(section_id) {
                ui.collapsed_sections.insert(section_id);
            }
        }
        NavRow::OneDriveMyFiles => {
            let _ = dispatch(Action::OpenOneDriveRoot, app, ui);
        }
        NavRow::OneDriveRecent => {
            let _ = dispatch(Action::OpenRecent, app, ui);
        }
        NavRow::OneDriveShared => {
            let _ = dispatch(Action::OpenSharedWithMe, app, ui);
        }
        NavRow::SharePointSite { site_id, label, .. } => {
            let drives_loaded = app.site_drives.contains_key(&site_id);
            if site_row_activation(&mut ui.collapsed_sites, &site_id, drives_loaded) {
                spawn_site_drives_load(app, site_id, label);
            }
        }
        NavRow::SharePointLibrary {
            drive_id, label, ..
        } => {
            let _ = dispatch(Action::SelectDrive { drive_id, label }, app, ui);
        }
        NavRow::PinnedItem {
            drive_id,
            item_id,
            label,
            ..
        } => {
            if let Some(did) = drive_id {
                app.initial_persona_library_selected = true;
                // A pinned folder in a drive outside the sidebar (pinned from Shared with Me)
                // goes back to the view it was opened from, never to that drive's root.
                let origin = if item_id.is_some() && !app.is_known_drive(&did) {
                    app.return_source_for_hop()
                } else {
                    None
                };
                let drive_label = app.known_drive_label(&did).unwrap_or_else(|| label.clone());
                app.active_source = ActiveViewSource::Drive {
                    drive_id: did,
                    label: drive_label,
                };
                app.origin_source = origin;
                app.folder_stack.clear();
                if let Some(iid) = item_id {
                    app.folder_stack.push((iid, label));
                }
                set_focus(ui, Focus::List);
                app.navigate_to_active_folder(ui);
            }
        }
    }
}
