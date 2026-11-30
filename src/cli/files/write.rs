use std::{
    io::{self, Write},
    path::PathBuf,
};

use anyhow::{bail, Result};
use serde_json::json;

use crate::{
    config::{AppConfig, Persona},
    graph::drives::{explicit_if_match, ConflictBehavior},
    models::format_human_size,
    resolver,
    safe_text::sanitize_terminal_inline,
};

use super::super::{
    args::DELETE_JSON_REQUIRES_YES,
    data::{
        init_runtime, record_download_baseline, refresh_download_baseline_after_upload,
        rename_or_move_item_cached, resolve_upload_options_for_local_file,
    },
};

#[allow(clippy::too_many_arguments)]
pub(in crate::cli) async fn cmd_download(
    config: &AppConfig,
    persona: Persona,
    item_or_path: String,
    drive: Option<String>,
    site: Option<String>,
    dir: Option<PathBuf>,
    as_json: bool,
) -> Result<()> {
    let (_, graph, storage) = init_runtime(config, false).await?;
    let target_drive = resolver::resolve_target_drive(
        &graph,
        &storage,
        drive.as_deref(),
        site.as_deref(),
        persona,
        false,
    )
    .await?;
    let item =
        resolver::resolve_item(&graph, &storage, &target_drive.id, &item_or_path, false).await?;
    if item.is_folder {
        bail!("Cannot download folder '{}'; select a file.", item.name);
    }
    let dest_dir = dir.unwrap_or_else(|| config.resolved_download_dir());
    let mut downloaded = graph
        .download_item_to_file(
            item.effective_drive_id(),
            item.effective_item_id(),
            Some(&item.name),
            item.mime_type.as_deref(),
            item.download_url.as_deref(),
            &dest_dir,
        )
        .await?;
    record_download_baseline(&storage, &item, &mut downloaded);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&downloaded)?);
    } else {
        println!(
            "Downloaded {} ({}) -> {}",
            sanitize_terminal_inline(&downloaded.file_name),
            format_human_size(downloaded.size_bytes),
            sanitize_terminal_inline(&downloaded.path.display().to_string())
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::cli) async fn cmd_upload(
    config: &AppConfig,
    persona: Persona,
    local_path: PathBuf,
    dest_folder: Option<String>,
    drive: Option<String>,
    site: Option<String>,
    name: Option<String>,
    item_id: Option<String>,
    if_match: Option<String>,
    conflict: Option<String>,
    as_json: bool,
) -> Result<()> {
    let if_match = explicit_if_match(if_match.as_deref())?;
    let (_, graph, storage) = init_runtime(config, false).await?;
    let target_drive = resolver::resolve_target_drive(
        &graph,
        &storage,
        drive.as_deref(),
        site.as_deref(),
        persona,
        false,
    )
    .await?;
    let parent_item = match dest_folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "/" && *s != "root")
    {
        Some(p) => {
            Some(resolver::resolve_item_for_write(&graph, &storage, &target_drive.id, p).await?)
        }
        None => None,
    };
    let parent_id = parent_item.as_ref().map(|p| p.id.clone());
    let parent_path = parent_item
        .as_ref()
        .map(|p| p.display_path())
        .unwrap_or_default();
    let explicit_conflict = match conflict.as_deref() {
        Some(raw) => Some(ConflictBehavior::parse_str(raw)?),
        None => None,
    };
    let mut upload_opts = resolve_upload_options_for_local_file(
        &storage,
        &target_drive.id,
        parent_id.as_deref(),
        Some(&parent_path),
        name.as_deref(),
        &local_path,
        if_match.as_deref(),
        explicit_conflict,
    );
    if let Some(explicit_id) = item_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if if_match
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
            && upload_opts.target_item_id.as_deref() != Some(explicit_id)
        {
            upload_opts.if_match = None;
            upload_opts.expected_c_tag = None;
        }
        upload_opts.target_item_id = Some(explicit_id.to_string());
    }
    let uploaded = graph
        .upload_local_file_with_options(
            &target_drive.id,
            parent_id.as_deref(),
            name.as_deref(),
            &local_path,
            &upload_opts,
        )
        .await?;
    let _ = storage.upsert_drive_items(std::slice::from_ref(&uploaded));
    refresh_download_baseline_after_upload(&storage, &local_path, &uploaded, &upload_opts);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&uploaded)?);
    } else {
        println!(
            "Uploaded {} ({}) -> {} (id: {})",
            sanitize_terminal_inline(&uploaded.name),
            format_human_size(uploaded.size),
            sanitize_terminal_inline(&uploaded.display_path()),
            sanitize_terminal_inline(&uploaded.id)
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::cli) async fn cmd_mkdir(
    config: &AppConfig,
    persona: Persona,
    name: String,
    drive: Option<String>,
    site: Option<String>,
    parent: Option<String>,
    as_json: bool,
) -> Result<()> {
    let (_, graph, storage) = init_runtime(config, false).await?;
    let target_drive = resolver::resolve_target_drive(
        &graph,
        &storage,
        drive.as_deref(),
        site.as_deref(),
        persona,
        false,
    )
    .await?;
    let parent_id = match parent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "/" && *s != "root")
    {
        Some(p) => Some(
            resolver::resolve_item_for_write(&graph, &storage, &target_drive.id, p)
                .await?
                .id,
        ),
        None => None,
    };
    let folder = graph
        .create_folder(&target_drive.id, parent_id.as_deref(), &name)
        .await?;
    let _ = storage.upsert_drive_items(std::slice::from_ref(&folder));
    if as_json {
        println!("{}", serde_json::to_string_pretty(&folder)?);
    } else {
        println!(
            "Created folder '{}' (id: {})",
            sanitize_terminal_inline(&folder.display_path()),
            sanitize_terminal_inline(&folder.id)
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::cli) async fn cmd_mv(
    config: &AppConfig,
    persona: Persona,
    item_or_path: String,
    drive: Option<String>,
    site: Option<String>,
    name: Option<String>,
    parent: Option<String>,
    as_json: bool,
) -> Result<()> {
    if name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
        && parent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
    {
        bail!("Must specify at least a new name or a destination parent folder ID.");
    }
    let (_, graph, storage) = init_runtime(config, false).await?;
    let target_drive = resolver::resolve_target_drive(
        &graph,
        &storage,
        drive.as_deref(),
        site.as_deref(),
        persona,
        false,
    )
    .await?;
    let item_fut =
        resolver::resolve_item_for_write(&graph, &storage, &target_drive.id, &item_or_path);
    let parent_fut = async {
        match parent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) if p == "/" || p.eq_ignore_ascii_case("root") => Ok(Some("root".to_string())),
            Some(p) => resolver::resolve_item_for_write(&graph, &storage, &target_drive.id, p)
                .await
                .map(|dest| Some(dest.id)),
            None => Ok(None),
        }
    };
    let (item_res, dest_parent_res) = tokio::join!(item_fut, parent_fut);
    let item = item_res?;
    let dest_parent_id = dest_parent_res?;
    let updated = rename_or_move_item_cached(
        &graph,
        &storage,
        &target_drive.id,
        &item.id,
        Some(&item),
        name.as_deref(),
        dest_parent_id.as_deref(),
    )
    .await?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&updated)?);
    } else {
        println!(
            "Updated item -> {} (id: {})",
            sanitize_terminal_inline(&updated.display_path()),
            sanitize_terminal_inline(&updated.id)
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::cli) async fn cmd_rm(
    config: &AppConfig,
    persona: Persona,
    item_or_path: String,
    drive: Option<String>,
    site: Option<String>,
    yes: bool,
    as_json: bool,
) -> Result<()> {
    if as_json && !yes {
        bail!("{DELETE_JSON_REQUIRES_YES}");
    }
    let (_, graph, storage) = init_runtime(config, false).await?;
    let target_drive = resolver::resolve_target_drive(
        &graph,
        &storage,
        drive.as_deref(),
        site.as_deref(),
        persona,
        false,
    )
    .await?;
    let item =
        resolver::resolve_item_for_write(&graph, &storage, &target_drive.id, &item_or_path).await?;
    if !yes {
        eprint!(
            "Delete '{}' ({})? [y/N]: ",
            sanitize_terminal_inline(&item.display_path()),
            sanitize_terminal_inline(&item.id)
        );
        let _ = io::stderr().flush();
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Cancelled.");
            return Ok(());
        }
    }
    graph.delete_item(&target_drive.id, &item.id).await?;
    let _ = storage.delete_drive_item(&target_drive.id, &item.id);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "deleted": true,
                "drive_id": target_drive.id,
                "item_id": item.id,
                "name": item.name,
            }))?
        );
    } else {
        println!(
            "Deleted '{}' ({}).",
            sanitize_terminal_inline(&item.display_path()),
            sanitize_terminal_inline(&item.id)
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::cli) async fn cmd_share(
    config: &AppConfig,
    persona: Persona,
    item_or_path: String,
    drive: Option<String>,
    site: Option<String>,
    link_type: String,
    scope: String,
    expires: Option<String>,
    as_json: bool,
) -> Result<()> {
    let (_, graph, storage) = init_runtime(config, false).await?;
    let target_drive = resolver::resolve_target_drive(
        &graph,
        &storage,
        drive.as_deref(),
        site.as_deref(),
        persona,
        false,
    )
    .await?;
    let item =
        resolver::resolve_item(&graph, &storage, &target_drive.id, &item_or_path, false).await?;
    let link = graph
        .create_share_link(
            item.effective_drive_id(),
            item.effective_item_id(),
            &link_type,
            &scope,
            expires.as_deref(),
        )
        .await?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&link)?);
    } else {
        println!(
            "Share link ({} / {}): {}",
            sanitize_terminal_inline(&link.link_type),
            sanitize_terminal_inline(&link.scope),
            sanitize_terminal_inline(&link.web_url)
        );
    }
    Ok(())
}
