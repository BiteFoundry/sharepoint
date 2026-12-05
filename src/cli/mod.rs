//! CLI parser, command dispatcher, and shared domain helpers for SharePoint and OneDrive.

mod args;
mod data;
mod files;
mod format;
mod lists;
mod sites;
mod system;

#[cfg(test)]
mod tests;

use std::ffi::OsString;

use anyhow::Result;

use crate::{
    config::{AppConfig, Persona},
    safe_text::sanitize_terminal_inline,
    serve::ServeOptions,
    tui,
};

pub use args::{
    parse_cli_from, try_fast_help_or_version, Cli, Command, DaemonAction, ListAction, ListTarget,
    DEFAULT_TEXT_PREVIEW_MAX_BYTES,
};
pub use data::{
    discover_drives, discover_sites, fetch_drives, fetch_folder_items, fetch_folder_listing,
    fetch_sites, init_runtime, record_download_baseline, refresh_download_baseline_after_upload,
    rename_or_move_item_cached, resolve_upload_options_for_local_file, search_items_combined,
    DriveDiscovery, SiteDiscovery,
};
pub use format::{
    auth_source_label, is_forbidden_error, normalize_download_dir, wrap_graph_permission_error,
    FolderListing,
};
pub(crate) use format::{file_info_fields_json, file_info_json, folder_listing_json, DetailHint};

#[cfg(test)]
use data::build_tree;
#[cfg(test)]
use format::tree_lines;

pub async fn run_from_env() -> Result<()> {
    let persona = Persona::detect();
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    let cli = parse_cli_from(raw_args.iter().cloned(), persona.bin_name())
        .unwrap_or_else(|err| err.exit());
    let json_mode = args::args_has_json_flag(&raw_args);
    let res = run_cli(cli, persona).await;
    if let Err(ref err) = res {
        if json_mode {
            let payload = format::json_error_value(err);
            if let Ok(line) = serde_json::to_string(&payload) {
                println!("{line}");
            }
        }
    }
    res
}

pub async fn run_cli(cli: Cli, persona: Persona) -> Result<()> {
    let config = AppConfig::load();
    if let Some(warning) = &config.load_warning {
        let file = crate::config::config_file_path();
        eprintln!(
            "warning: {}. File: {}",
            sanitize_terminal_inline(warning),
            file.display()
        );
    }
    let theme_override = cli.theme;
    let no_nerd_fonts = cli.no_nerd_fonts;
    match cli.command {
        None => run_tui_with_persona(config, persona, theme_override, no_nerd_fonts).await,
        Some(Command::Tui {
            persona: override_p,
        }) => {
            let effective = override_p
                .as_deref()
                .and_then(Persona::parse_str)
                .unwrap_or(persona);
            run_tui_with_persona(config, effective, theme_override, no_nerd_fonts).await
        }
        Some(cmd) => match dispatch_system_and_site_cmd(cmd, &config, persona).await {
            Ok(res) => res,
            Err(cmd) => {
                dispatch_file_cmd(
                    *cmd,
                    &config,
                    persona,
                    theme_override.as_deref(),
                    no_nerd_fonts,
                )
                .await
            }
        },
    }
}

async fn run_tui_with_persona(
    config: AppConfig,
    persona: Persona,
    theme_override: Option<String>,
    no_nerd_fonts: bool,
) -> Result<()> {
    let (auth, graph, storage) = init_runtime(&config, false).await?;
    tui::run_tui(
        config,
        auth,
        graph,
        storage,
        persona,
        theme_override,
        no_nerd_fonts,
    )
    .await
}

async fn dispatch_system_and_site_cmd(
    cmd: Command,
    config: &AppConfig,
    persona: Persona,
) -> std::result::Result<Result<()>, Box<Command>> {
    let res = match cmd {
        Command::Login {
            client_id,
            tenant_id,
            device_code,
            client_secret,
            access_token,
            token_file,
            no_save,
            port,
            json: as_json,
        } => {
            system::cmd_login(
                config,
                client_id,
                tenant_id,
                device_code,
                client_secret,
                access_token,
                token_file,
                no_save,
                port,
                as_json,
            )
            .await
        }
        Command::Logout { json: as_json } => system::cmd_logout(config.clone(), as_json).await,
        Command::Whoami { json: as_json } => system::cmd_whoami(config, persona, as_json).await,
        Command::Doctor {
            online,
            json: as_json,
        } => system::cmd_doctor(config, persona, online, as_json).await,
        Command::Sites {
            search,
            limit,
            refresh,
            offline,
            cached,
            json: as_json,
        } => sites::cmd_sites(config, search, limit, refresh, offline, cached, as_json).await,
        Command::Drives {
            site,
            refresh,
            offline,
            cached,
            json: as_json,
        } => sites::cmd_drives(config, site, refresh, offline, cached, as_json).await,
        Command::Lists { json, action } => lists::run_list_action(config, action, json).await,
        Command::Recent {
            limit,
            offline,
            cached,
            json: as_json,
        } => sites::cmd_recent(config, limit, offline, cached, as_json).await,
        Command::Shared {
            limit,
            offline,
            cached,
            json: as_json,
        } => sites::cmd_shared(config, limit, offline, cached, as_json).await,
        Command::Daemon { action } => system::cmd_daemon(config.clone(), action).await,
        Command::Serve {
            bind,
            port,
            api_key,
            allow_keyless,
            allow_local_paths,
            allowed_hosts,
            cors_origins,
            mcp_allow_write,
            mcp_max_output_chars,
        } => {
            let opts = ServeOptions {
                bind,
                port,
                api_key,
                allow_keyless,
                allow_local_paths,
                allowed_hosts,
                cors_origins,
                mcp_allow_write,
                mcp_max_output_chars,
            };
            system::cmd_serve(config.clone(), opts).await
        }
        Command::Mcp {
            read_only,
            max_output_chars,
        } => system::cmd_mcp(config.clone(), read_only, max_output_chars).await,
        Command::Update {
            check,
            force,
            repo,
            json: as_json,
        } => system::cmd_update(config, check, force, repo, as_json).await,
        other => return Err(Box::new(other)),
    };
    Ok(res)
}

async fn dispatch_file_cmd(
    cmd: Command,
    config: &AppConfig,
    persona: Persona,
    theme_override: Option<&str>,
    no_nerd_fonts: bool,
) -> Result<()> {
    match cmd {
        Command::Ls {
            path_or_id,
            drive,
            site,
            limit,
            refresh,
            offline,
            cached,
            json: as_json,
            compact,
        } => {
            files::cmd_ls(
                config, persona, path_or_id, drive, site, limit, refresh, offline, cached, as_json,
                compact,
            )
            .await
        }
        Command::Tree {
            path_or_id,
            drive,
            site,
            depth,
            json: as_json,
        } => files::cmd_tree(config, persona, path_or_id, drive, site, depth, as_json).await,
        Command::Info {
            item_or_path,
            drive,
            site,
            versions,
            versions_limit,
            offline,
            json: as_json,
            compact: _,
            full,
            print,
            pager,
        } => {
            files::cmd_info(
                config,
                persona,
                item_or_path,
                drive,
                site,
                versions,
                versions_limit,
                offline,
                as_json,
                full,
                print,
                pager,
                theme_override,
                no_nerd_fonts,
            )
            .await
        }
        Command::Cat {
            item_or_path,
            drive,
            site,
            max_bytes,
            json: as_json,
            print,
            pager,
        } => {
            files::cmd_cat(
                config,
                persona,
                item_or_path,
                drive,
                site,
                max_bytes,
                as_json,
                print,
                pager,
                theme_override,
                no_nerd_fonts,
            )
            .await
        }
        Command::Download {
            item_or_path,
            drive,
            site,
            dir,
            json: as_json,
        } => files::cmd_download(config, persona, item_or_path, drive, site, dir, as_json).await,
        Command::Upload {
            local_path,
            dest_folder,
            drive,
            site,
            name,
            item_id,
            if_match,
            conflict,
            json: as_json,
        } => {
            files::cmd_upload(
                config,
                persona,
                local_path,
                dest_folder,
                drive,
                site,
                name,
                item_id,
                if_match,
                conflict,
                as_json,
            )
            .await
        }
        Command::Mkdir {
            name,
            drive,
            site,
            parent,
            json: as_json,
        } => files::cmd_mkdir(config, persona, name, drive, site, parent, as_json).await,
        Command::Mv {
            item_or_path,
            drive,
            site,
            name,
            parent,
            json: as_json,
        } => {
            files::cmd_mv(
                config,
                persona,
                item_or_path,
                drive,
                site,
                name,
                parent,
                as_json,
            )
            .await
        }
        Command::Rm {
            item_or_path,
            drive,
            site,
            yes,
            json: as_json,
        } => files::cmd_rm(config, persona, item_or_path, drive, site, yes, as_json).await,
        Command::Search {
            query,
            drive,
            site,
            remote,
            limit,
            json: as_json,
        } => files::cmd_search(config, persona, query, drive, site, remote, limit, as_json).await,
        Command::Share {
            item_or_path,
            drive,
            site,
            link_type,
            scope,
            expires,
            json: as_json,
        } => {
            files::cmd_share(
                config,
                persona,
                item_or_path,
                drive,
                site,
                link_type,
                scope,
                expires,
                as_json,
            )
            .await
        }
        Command::Preview {
            item_or_path,
            drive,
            site,
            cols,
            rows,
            protocol,
        } => {
            files::cmd_preview(
                config,
                persona,
                item_or_path,
                drive,
                site,
                cols,
                rows,
                protocol,
            )
            .await
        }
        Command::PreviewFile {
            image_path,
            cols,
            rows,
            protocol,
        } => files::cmd_preview_file(config, image_path, cols, rows, protocol),
        _ => unreachable!("non-file commands are dispatched before dispatch_file_cmd"),
    }
}
