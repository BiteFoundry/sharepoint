//! Drive file mutation actions: download, upload, folder creation, rename, delete, share link.

use std::path::{Path, PathBuf};

use crate::graph::drives::{is_precondition_failed_error, ConflictBehavior, UploadOptions};
use crate::models::{format_human_size, DriveItem};
use crate::ops::{
    record_download_baseline, refresh_download_baseline_after_upload, rename_or_move_item_cached,
    resolve_upload_options_for_local_file, DEFAULT_TEXT_PREVIEW_MAX_BYTES,
};
use crate::storage::Storage;

use super::super::app::{AppState, LocalUploadPreview, QuickInputTarget, UiMsg, UiState};
use super::super::overlays::quick_input::QuickInputOverlay;
use super::super::overlays::Overlay;
use super::super::toast::ToastKind;
use super::Action;

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::OpenFilePicker
        | Action::UploadLocalFile(_)
        | Action::ExecuteUploadLocalFile(_)
        | Action::UploadClipboardImage
        | Action::OpenNewFolder
        | Action::CreateFolder { .. }
            if app.is_search_view() =>
        {
            ui.toast(
                "Search results have no destination folder. Open a folder first.",
                ToastKind::Warning,
            );
        }
        Action::DownloadSelected => handle_download_selected(app, ui),
        Action::OpenFilePicker => ui.push_overlay(Overlay::file_picker()),
        Action::UploadLocalFile(local_path) => handle_upload_local_file(local_path, app, ui),
        Action::ExecuteUploadLocalFile(local_path) => {
            handle_execute_upload_local_file(local_path, true, app, ui);
        }
        Action::UploadClipboardImage => {
            ui.toast("Reading clipboard image...", ToastKind::Info);
            app.spawn_upload_clipboard_png();
        }
        Action::OpenNewFolder if app.active_drive_id().is_none() => {
            ui.toast(
                "Switch to a drive or library to create a folder",
                ToastKind::Warning,
            );
        }
        Action::OpenNewFolder => {
            ui.push_overlay(Overlay::quick_input(QuickInputOverlay::new_folder()));
        }
        Action::CreateFolder { name } => handle_create_folder(name, app, ui),
        Action::OpenRenameItem => {
            if let Some(item) = app.active_item() {
                ui.push_overlay(Overlay::quick_input(QuickInputOverlay::rename_item(
                    item.effective_drive_id().to_string(),
                    item.effective_item_id().to_string(),
                    item.name,
                )));
            }
        }
        Action::RenameItem {
            drive_id,
            item_id,
            new_name,
        } => handle_rename_item(drive_id, item_id, new_name, app),
        Action::MoveItem {
            drive_id,
            item_id,
            item_name,
            dest_parent_id,
            dest_label,
        } => handle_move_item(
            drive_id,
            item_id,
            item_name,
            dest_parent_id,
            dest_label,
            app,
            ui,
        ),
        Action::ConfirmDeleteSelected => handle_confirm_delete_selected(app, ui),
        Action::ExecuteDelete {
            drive_id,
            item_id,
            name,
        } => handle_execute_delete(drive_id, item_id, name, app),
        Action::CreateAndCopyShareLink => handle_create_share_link(app, ui),
        other => return Err(other),
    }

    Ok(false)
}

fn handle_download_selected(app: &AppState, ui: &mut UiState) {
    if let Some(item) = app.active_item() {
        if item.is_folder {
            ui.toast(
                "Cannot download a folder; open it and select a file",
                ToastKind::Warning,
            );
        } else {
            spawn_download_item(app, &item);
            ui.toast(format!("Downloading {}...", item.name), ToastKind::Info);
        }
    }
}

fn handle_upload_local_file(local_path: std::path::PathBuf, app: &mut AppState, ui: &mut UiState) {
    if app.active_drive_id().is_none() {
        ui.toast(
            "Select a drive or folder before uploading",
            ToastKind::Warning,
        );
        return;
    }
    let fname = local_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    if let Some(existing) = app
        .current_items
        .iter()
        .find(|it| !it.is_folder && it.name.eq_ignore_ascii_case(&fname))
    {
        let blast_radius = vec![
            ("File".to_string(), existing.name.clone()),
            (
                "Existing Size".to_string(),
                format_human_size(existing.size),
            ),
            ("Path".to_string(), existing.display_path()),
            ("Action".to_string(), "Overwrite remote file".to_string()),
        ];
        ui.push_overlay(Overlay::confirm_destructive(
            "Overwrite Remote File",
            format!("Overwrite existing remote file '{}'?", existing.name),
            blast_radius,
            Some(Action::ExecuteUploadLocalFile(local_path)),
        ));
        return;
    }
    handle_execute_upload_local_file(local_path, false, app, ui);
}

/// Shift+Y confirmed overwrites replace. Otherwise a download baseline's ETag guards the save
/// and, without one, `Fail` makes Graph answer 409 for a same-named file the list did not show
/// (truncated or still loading) instead of silently replacing it.
fn tui_upload_options(
    storage: &Storage,
    drive_id: &str,
    parent_id: Option<&str>,
    local_path: &Path,
    overwrite_confirmed: bool,
) -> UploadOptions {
    let confirmed = overwrite_confirmed.then_some(ConflictBehavior::Replace);
    let mut opts = resolve_upload_options_for_local_file(
        storage, drive_id, parent_id, None, None, local_path, None, confirmed,
    );
    if opts.conflict_behavior.is_none() && !opts.is_conditional() {
        opts.conflict_behavior = Some(ConflictBehavior::Fail);
    }
    opts
}

fn handle_execute_upload_local_file(
    local_path: PathBuf,
    overwrite_confirmed: bool,
    app: &mut AppState,
    ui: &mut UiState,
) {
    let Some(drive_id) = app.active_drive_id() else {
        ui.toast(
            "Select a drive or folder before uploading",
            ToastKind::Warning,
        );
        return;
    };
    let parent_id = app.active_parent_id();
    let graph = app.graph.clone();
    let storage = app.storage.clone();
    let tx = app.ui_tx.clone();
    let fname = local_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    ui.toast(format!("Uploading {fname}..."), ToastKind::Info);
    app.spawn_write(async move {
        let opts = tui_upload_options(
            &storage,
            &drive_id,
            parent_id.as_deref(),
            &local_path,
            overwrite_confirmed,
        );
        match graph
            .upload_local_file_with_options(
                &drive_id,
                parent_id.as_deref(),
                None,
                &local_path,
                &opts,
            )
            .await
        {
            Ok(item) => {
                let _ = storage.upsert_drive_items(std::slice::from_ref(&item));
                refresh_download_baseline_after_upload(&storage, &local_path, &item, &opts);
                let local_preview = if !item.is_folder
                    && item.is_text_previewable()
                    && item.size <= DEFAULT_TEXT_PREVIEW_MAX_BYTES as u64
                {
                    tokio::fs::read(&local_path)
                        .await
                        .ok()
                        .filter(|b| b.len() <= DEFAULT_TEXT_PREVIEW_MAX_BYTES)
                        .and_then(|b| crate::graph::media::decode_text_file(&b).ok())
                        .map(LocalUploadPreview::Text)
                } else if !item.is_folder
                    && item.is_image()
                    && item.size <= crate::img_preview::MAX_IMAGE_CACHE_BYTES as u64
                {
                    tokio::fs::read(&local_path)
                        .await
                        .ok()
                        .filter(|b| b.len() <= crate::img_preview::MAX_IMAGE_CACHE_BYTES)
                        .map(|b| LocalUploadPreview::Image(std::sync::Arc::from(b)))
                } else {
                    None
                };
                let _ = tx.send(UiMsg::ItemUploaded {
                    item,
                    parent_id,
                    local_preview,
                });
            }
            Err(err)
                if opts.conflict_behavior == Some(ConflictBehavior::Fail)
                    && is_precondition_failed_error(&err) =>
            {
                let _ = tx.send(UiMsg::UploadNameConflict {
                    drive_id,
                    parent_id,
                    local_path,
                    name: fname,
                });
            }
            Err(err) => {
                let _ = tx.send(UiMsg::TaskError {
                    label: "Upload".into(),
                    error: format!("{err:#}"),
                });
            }
        }
    });
}

fn handle_create_folder(name: String, app: &mut AppState, ui: &mut UiState) {
    let Some(drive_id) = app.active_drive_id() else {
        ui.toast("No active drive selected", ToastKind::Warning);
        return;
    };
    let parent_id = app.active_parent_id();
    let graph = app.graph.clone();
    let storage = app.storage.clone();
    let tx = app.ui_tx.clone();
    app.spawn_write(async move {
        match graph
            .create_folder(&drive_id, parent_id.as_deref(), &name)
            .await
        {
            Ok(folder) => {
                let _ = storage.upsert_drive_items(std::slice::from_ref(&folder));
                let _ = tx.send(UiMsg::FolderCreated { folder, parent_id });
            }
            Err(err) => {
                let _ = tx.send(UiMsg::QuickInputFailed {
                    target: QuickInputTarget::CreateFolder {
                        drive_id,
                        parent_id,
                    },
                    value: name,
                    error: format!("{err:#}"),
                });
            }
        }
    });
}

fn find_raw_item_pair(app: &AppState, drive_id: &str, item_id: &str) -> Option<(String, String)> {
    app.current_items
        .iter()
        .find(|it| {
            (it.effective_drive_id() == drive_id && it.effective_item_id() == item_id)
                || (it.drive_id == drive_id && it.id == item_id)
        })
        .map(|it| (it.drive_id.clone(), it.id.clone()))
}

fn handle_rename_item(drive_id: String, item_id: String, new_name: String, app: &mut AppState) {
    let raw_pair = find_raw_item_pair(app, &drive_id, &item_id);
    let graph = app.graph.clone();
    let storage = app.storage.clone();
    let tx = app.ui_tx.clone();
    app.spawn_write(async move {
        match rename_or_move_item_cached(
            &graph,
            &storage,
            &drive_id,
            &item_id,
            None,
            Some(&new_name),
            None,
        )
        .await
        {
            Ok(updated) => {
                if let Some((raw_did, raw_iid)) = raw_pair {
                    if raw_did != updated.drive_id || raw_iid != updated.id {
                        if let Ok(Some(mut shortcut)) = storage.get_drive_item(&raw_did, &raw_iid) {
                            shortcut.name = updated.name.clone();
                            let _ = storage.upsert_drive_items(std::slice::from_ref(&shortcut));
                        }
                    }
                }
                let _ = tx.send(UiMsg::ItemRenamed(updated));
            }
            Err(err) => {
                let _ = tx.send(UiMsg::QuickInputFailed {
                    target: QuickInputTarget::RenameItem { drive_id, item_id },
                    value: new_name,
                    error: format!("{err:#}"),
                });
            }
        }
    });
}

fn handle_move_item(
    drive_id: String,
    item_id: String,
    item_name: String,
    dest_parent_id: String,
    dest_label: String,
    app: &mut AppState,
    ui: &mut UiState,
) {
    let original_item = app
        .current_items
        .iter()
        .find(|it| {
            (it.effective_drive_id() == drive_id && it.effective_item_id() == item_id)
                || (it.drive_id == drive_id && it.id == item_id)
        })
        .cloned();
    let source_view = app.active_source.clone();
    let source_parent_id = app.active_parent_id();

    // Optimistically remove the moved item from the active listing.
    if let Some(ref orig) = original_item {
        if app.active_selected_id.as_deref() == Some(orig.id.as_str()) {
            app.clear_inspector_preview(ui);
        }
        app.current_items.retain(|it| it.id != orig.id);
        app.reconcile_selection_after_items_update(ui);
        app.refresh_open_overlays_for_items(ui);
        app.ensure_inspector_loaded(ui);
    }

    ui.toast(
        format!("Moving '{item_name}' -> '{dest_label}'..."),
        ToastKind::Info,
    );

    let graph = app.graph.clone();
    let storage = app.storage.clone();
    let tx = app.ui_tx.clone();
    app.spawn_write(async move {
        match rename_or_move_item_cached(
            &graph,
            &storage,
            &drive_id,
            &item_id,
            original_item.as_ref(),
            None,
            Some(&dest_parent_id),
        )
        .await
        {
            Ok(updated) => {
                let _ = tx.send(UiMsg::ItemMoved {
                    item: updated,
                    dest_label,
                });
            }
            Err(err) => {
                let _ = tx.send(UiMsg::ItemMoveFailed {
                    item_name,
                    dest_label,
                    original_item,
                    source_view,
                    source_parent_id,
                    error: format!("{err:#}"),
                });
            }
        }
    });
}

fn handle_confirm_delete_selected(app: &AppState, ui: &mut UiState) {
    if let Some(item) = app.active_item() {
        let kind_label = if item.is_folder {
            "Folder (and contents)".to_string()
        } else {
            format!("File ({})", format_human_size(item.size))
        };
        let blast_radius = vec![
            ("Item".to_string(), item.name.clone()),
            ("Type".to_string(), kind_label),
            ("Path".to_string(), item.display_path()),
            (
                "Action".to_string(),
                "Delete from SharePoint / OneDrive".to_string(),
            ),
        ];
        let summary = format!("Permanently delete '{}'?", item.name);
        ui.push_overlay(Overlay::confirm_destructive(
            "Delete Item",
            summary,
            blast_radius,
            Some(Action::ExecuteDelete {
                drive_id: item.effective_drive_id().to_string(),
                item_id: item.effective_item_id().to_string(),
                name: item.name,
            }),
        ));
    }
}

fn handle_execute_delete(drive_id: String, item_id: String, name: String, app: &mut AppState) {
    let raw_pair = find_raw_item_pair(app, &drive_id, &item_id);
    let graph = app.graph.clone();
    let storage = app.storage.clone();
    let tx = app.ui_tx.clone();
    app.spawn_write(async move {
        match graph.delete_item(&drive_id, &item_id).await {
            Ok(()) => {
                let _ = storage.delete_drive_item(&drive_id, &item_id);
                let (raw_drive_id, raw_item_id) = match raw_pair {
                    Some((raw_did, raw_iid)) if raw_did != drive_id || raw_iid != item_id => {
                        let _ = storage.delete_drive_item(&raw_did, &raw_iid);
                        (Some(raw_did), Some(raw_iid))
                    }
                    _ => (None, None),
                };
                let _ = tx.send(UiMsg::ItemDeleted {
                    drive_id,
                    item_id,
                    raw_drive_id,
                    raw_item_id,
                    name,
                });
            }
            Err(err) => {
                let _ = tx.send(UiMsg::TaskError {
                    label: "Delete".into(),
                    error: format!("{err:#}"),
                });
            }
        }
    });
}

fn handle_create_share_link(app: &mut AppState, ui: &mut UiState) {
    if let Some(item) = app.active_item() {
        let graph = app.graph.clone();
        let tx = app.ui_tx.clone();
        let did = item.effective_drive_id().to_string();
        let iid = item.effective_item_id().to_string();
        let item_id = item.id.clone();
        ui.toast(
            format!("Creating share link for {}...", item.name),
            ToastKind::Info,
        );
        app.spawn_write(async move {
            match graph
                .create_share_link(&did, &iid, "view", "organization", None)
                .await
            {
                Ok(link) => {
                    let _ = tx.send(UiMsg::ShareLinkCreated { item_id, link });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::TaskError {
                        label: "Share link".into(),
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }
}

pub(super) fn spawn_download_item(app: &AppState, item: &DriveItem) {
    let graph = app.graph.clone();
    let storage = app.storage.clone();
    let tx = app.ui_tx.clone();
    let dest_dir = app.download_dir.clone();
    let item_clone = item.clone();
    let did = item.effective_drive_id().to_string();
    let iid = item.effective_item_id().to_string();
    let name = item.name.clone();
    let mime = item.mime_type.clone();
    let dl_url = item.download_url.clone();
    tokio::spawn(async move {
        match graph
            .download_item_to_file(
                &did,
                &iid,
                Some(&name),
                mime.as_deref(),
                dl_url.as_deref(),
                &dest_dir,
            )
            .await
        {
            Ok(mut dl) => {
                record_download_baseline(&storage, &item_clone, &mut dl);
                let _ = tx.send(UiMsg::ItemDownloaded(dl));
            }
            Err(err) => {
                let _ = tx.send(UiMsg::TaskError {
                    label: "Download".into(),
                    error: format!("{err:#}"),
                });
            }
        }
    });
}
