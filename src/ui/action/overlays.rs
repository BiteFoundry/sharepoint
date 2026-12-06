//! Overlay lifecycle, media/HTML previews, link extraction, and search actions.

use std::path::PathBuf;

use crate::models::MarkupKind;
use crate::ops::{search_items_combined, DEFAULT_TEXT_PREVIEW_MAX_BYTES};
use crate::sync::FocusTarget;

use super::super::app::{ActiveViewSource, AppState, Focus, UiMsg, UiState};
use super::super::overlays::html_preview::HtmlPreviewOverlay;
use super::super::overlays::image_preview::ImagePreviewOverlay;
use super::super::overlays::links::LinkExtractorOverlay;
use super::super::overlays::search::SearchOverlay;
use super::super::overlays::{Overlay, OverlayKind};
use super::super::toast::ToastKind;
use super::{dispatch_workspace, mutations, navigation, Action};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    let action = match try_dispatch_previews_and_links(action, app, ui) {
        Ok(done) => return Ok(done),
        Err(other) => other,
    };
    let action = match try_dispatch_search(action, app, ui) {
        Ok(done) => return Ok(done),
        Err(other) => other,
    };
    try_dispatch_overlay_lifecycle(action, app, ui)
}

fn try_dispatch_previews_and_links(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::OpenLinkExtractor => {
            if let Some(item) = app.active_item() {
                let share = app.created_share_links.get(&item.id).map(String::as_str);
                let text = app.text_preview_for(&item);
                let overlay = LinkExtractorOverlay::from_drive_item(&item, share, text);
                ui.push_overlay(Overlay::links(overlay));
            }
        }
        Action::ToggleShowLinkUrls => {
            ui.show_link_urls = !ui.show_link_urls;
            ui.toast(
                format!(
                    "Inline link URLs: {}",
                    if ui.show_link_urls { "Shown" } else { "Hidden" }
                ),
                ToastKind::Info,
            );
        }
        Action::TogglePreviewRenderMode => {
            ui.render_markup = !ui.render_markup;
            app.save_ui_prefs(ui);
            ui.toast(
                format!(
                    "Preview mode: {}",
                    if ui.render_markup { "Rendered" } else { "Raw" }
                ),
                ToastKind::Info,
            );
        }
        Action::ToggleInlineImages => {
            ui.inline_images = !ui.inline_images;
            app.save_ui_prefs(ui);
            app.ensure_inspector_loaded(ui);
            ui.toast(
                format!(
                    "Inline image previews: {}",
                    if ui.inline_images { "On" } else { "Off" }
                ),
                ToastKind::Info,
            );
        }
        Action::OpenImagePreview => {
            if let Some(active) = app.active_item() {
                if active.markup_kind() == Some(MarkupKind::Html) {
                    return Ok(dispatch_workspace(Action::OpenHtmlPreview, app, ui));
                }
            }
            let items: Vec<_> = app.sorted_visible_items().into_iter().cloned().collect();
            let active_id = app.active_item().map(|i| i.id);
            if let Some(overlay) =
                ImagePreviewOverlay::from_folder_items(&items, active_id.as_deref())
            {
                ui.push_overlay(Overlay::ImagePreview(overlay));
                return Ok(dispatch_workspace(Action::LoadPreviewImage, app, ui));
            } else {
                ui.toast("No images in current folder", ToastKind::Info);
            }
        }
        Action::OpenHtmlPreview => handle_open_html_preview(app, ui),
        Action::ServeActiveHtml => return Ok(handle_serve_active_html(app, ui)),
        Action::ServeHtmlInBrowser { title, html } => {
            let server = app.html_server.clone();
            let tx = app.ui_tx.clone();
            tokio::spawn(async move {
                match server.serve_html(&title, &html).await {
                    Ok(url) => {
                        let _ = tx.send(UiMsg::HtmlServed { url });
                    }
                    Err(err) => {
                        let _ = tx.send(UiMsg::TaskError {
                            label: "Serve HTML".into(),
                            error: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        Action::LoadPreviewImage => {
            if let Some(Overlay::ImagePreview(ov)) = ui.overlays.last() {
                if let Some(cur) = ov.current().cloned() {
                    let fit = ov.fit_box(ui.term_width, ui.term_height);
                    let key = app.modal_image_cache_key(
                        &cur,
                        fit.view_cols,
                        fit.view_rows,
                        fit.zoom_pct,
                        ui.graphics_caps,
                    );
                    let bg_rgb =
                        crate::img_preview::color_to_rgb(ui.theme.bg_elevated, (18, 20, 26));
                    app.request_image_decode(&cur, key, fit, bg_rgb, ui.graphics_caps);
                }
            }
        }
        Action::CycleImageProtocol => {
            ui.graphics_caps.protocol = ui.graphics_caps.protocol.next_manual();
            app.rendered_images.clear();
            app.save_image_protocol_choice(ui);
            ui.toast(
                format!("Image protocol: {}", ui.graphics_caps.protocol.label()),
                ToastKind::Info,
            );
            if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
                return Ok(dispatch_workspace(Action::LoadPreviewImage, app, ui));
            } else {
                app.ensure_inspector_loaded(ui);
            }
        }
        Action::DownloadPreviewImage => {
            if let Some(Overlay::ImagePreview(ov)) = ui.overlays.last() {
                if let Some(cur) = ov.current().cloned() {
                    mutations::spawn_download_item(app, &cur);
                    ui.toast(format!("Downloading {}...", cur.name), ToastKind::Info);
                }
            }
        }
        other => return Err(other),
    }
    Ok(false)
}

fn handle_open_html_preview(app: &mut AppState, ui: &mut UiState) {
    let Some(item) = app.active_item() else {
        ui.toast("No HTML file selected", ToastKind::Info);
        return;
    };
    if item.markup_kind() != Some(MarkupKind::Html) {
        ui.toast("Selected item is not an HTML file", ToastKind::Info);
        return;
    }
    if let Some(html) = app.text_preview_for(&item).map(str::to_string) {
        ui.push_overlay(Overlay::HtmlPreview(Box::new(
            HtmlPreviewOverlay::new(item.name.clone(), html, Some(item.id.clone()))
                .with_source(item.effective_drive_id(), item.content_revision()),
        )));
    } else {
        ui.toast(
            format!("Loading interactive HTML: {}...", item.name),
            ToastKind::Info,
        );
        app.spawn_shared_text_fetch(&item, true);
    }
}

fn handle_serve_active_html(app: &mut AppState, ui: &mut UiState) -> bool {
    let Some(item) = app.active_item() else {
        ui.toast("No HTML file selected", ToastKind::Info);
        return false;
    };
    if item.markup_kind() != Some(MarkupKind::Html) {
        ui.toast("Selected item is not an HTML file", ToastKind::Info);
        return false;
    }
    if let Some(html) = app.text_preview_for(&item).map(str::to_string) {
        return dispatch_workspace(
            Action::ServeHtmlInBrowser {
                title: item.name,
                html,
            },
            app,
            ui,
        );
    }
    let graph = app.graph.clone();
    let server = app.html_server.clone();
    let tx = app.ui_tx.clone();
    let did = item.effective_drive_id().to_string();
    let iid = item.effective_item_id().to_string();
    let dl = item.download_url.clone();
    let title = item.name.clone();
    ui.toast(
        format!("Preparing local server for {}...", item.name),
        ToastKind::Info,
    );
    tokio::spawn(async move {
        match graph
            .download_item_bytes(&did, &iid, dl.as_deref(), DEFAULT_TEXT_PREVIEW_MAX_BYTES)
            .await
        {
            Ok(bytes) => {
                let html = String::from_utf8_lossy(&bytes).into_owned();
                match server.serve_html(&title, &html).await {
                    Ok(url) => {
                        let _ = tx.send(UiMsg::HtmlServed { url });
                    }
                    Err(err) => {
                        let _ = tx.send(UiMsg::TaskError {
                            label: "Serve HTML".into(),
                            error: format!("{err:#}"),
                        });
                    }
                }
            }
            Err(err) => {
                let _ = tx.send(UiMsg::TaskError {
                    label: "Serve HTML".into(),
                    error: format!("{err:#}"),
                });
            }
        }
    });
    false
}

fn try_dispatch_search(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::OpenSearch => {
            app.next_search_seq();
            app.search_results.clear();
            ui.push_overlay(Overlay::search());
        }
        Action::OpenSearchWithQuery(q) => {
            app.next_search_seq();
            app.search_results.clear();
            ui.push_overlay(Overlay::Search(SearchOverlay::with_query(q.clone())));
            if !q.trim().is_empty() {
                return Ok(dispatch_workspace(Action::SearchLocalFiles(q), app, ui));
            }
        }
        Action::SearchLocalFiles(q) => {
            let seq = app.next_search_seq();
            let storage = app.storage.clone();
            let tx = app.ui_tx.clone();
            tokio::task::spawn_blocking(move || {
                let items = storage
                    .search_items(&q, None, 40)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|h| h.item)
                    .collect();
                let _ = tx.send(UiMsg::SearchResults { seq, items });
            });
        }
        Action::SearchRemoteFiles(q) => {
            let seq = app.next_search_seq();
            let graph = app.graph.clone();
            let storage = app.storage.clone();
            let tx = app.ui_tx.clone();
            let drive_id = app.active_drive_id();
            ui.toast(format!("Searching Graph for '{q}'..."), ToastKind::Info);
            tokio::spawn(async move {
                match search_items_combined(&graph, &storage, &q, drive_id.as_deref(), true, 40)
                    .await
                {
                    Ok(items) => {
                        let _ = tx.send(UiMsg::SearchResults { seq, items });
                    }
                    Err(err) => {
                        let _ = tx.send(UiMsg::TaskError {
                            label: "Search".into(),
                            error: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        Action::JumpToSearchHit(idx) => {
            if let Some(item) = app.search_results.get(idx).cloned() {
                app.initial_persona_library_selected = true;
                let target_drive = item.effective_drive_id().to_string();
                app.active_source = ActiveViewSource::SearchResult {
                    drive_id: target_drive,
                    item_id: item.id.clone(),
                    label: "Search Result".to_string(),
                };
                app.origin_source = None;
                app.folder_stack.clear();
                app.reset_folder_listing_state();
                app.sync_ctrl.set_focus(FocusTarget::default());
                app.current_items = vec![item.clone()];
                app.active_selected_id = Some(item.id.clone());
                ui.list_selected = Some(0);
                ui.inspector_scroll.top();
                navigation::set_focus(ui, Focus::Inspector);
                app.sync_inspector_preview_for(Some(&item), ui);
                app.ensure_inspector_loaded(ui);
            }
        }
        other => return Err(other),
    }
    Ok(false)
}

fn try_dispatch_overlay_lifecycle(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::OpenOverlay(kind) => match kind {
            OverlayKind::CommandPalette => ui.push_overlay(Overlay::command_palette()),
            OverlayKind::Settings => ui.push_overlay(Overlay::settings()),
            OverlayKind::ThemePicker => {
                let dirs = bitefoundry_theme::default_theme_dirs(&crate::config::config_dir());
                let dir_refs: Vec<&std::path::Path> = dirs.iter().map(PathBuf::as_path).collect();
                let catalog = bitefoundry_theme::discover_themes(&dir_refs);
                let current_id = ui.active_theme_id();
                ui.push_overlay(Overlay::theme_picker(
                    bitefoundry_theme::ThemePickerState::new(catalog, &current_id),
                ));
            }
            OverlayKind::Search => return Ok(dispatch_workspace(Action::OpenSearch, app, ui)),
            OverlayKind::FilePicker => ui.push_overlay(Overlay::file_picker()),
            OverlayKind::Help => ui.push_overlay(Overlay::help()),
            OverlayKind::Links => {
                return Ok(dispatch_workspace(Action::OpenLinkExtractor, app, ui))
            }
            OverlayKind::ImagePreview => {
                return Ok(dispatch_workspace(Action::OpenImagePreview, app, ui))
            }
            OverlayKind::HtmlPreview => {
                return Ok(dispatch_workspace(Action::OpenHtmlPreview, app, ui))
            }
            _ => {}
        },
        Action::CloseOverlay => {
            if ui.item_drag.cancel() {
                // Active/pending item drag cancelled.
            } else if ui.pop_overlay().is_none() {
                if ui.leader.take().is_some() {
                    // Pending leader dismissed.
                } else if ui.zoomed_pane.is_some() {
                    ui.zoomed_pane = None;
                } else if ui.focus == Focus::Inspector {
                    navigation::set_focus(ui, Focus::List);
                }
            }
        }
        Action::ShowToast(msg) => ui.toast(msg, ToastKind::Info),
        other => return Err(other),
    }
    Ok(false)
}
