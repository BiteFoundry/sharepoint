#![cfg_attr(not(test), deny(clippy::unwrap_used))]

use std::ffi::OsStr;

use anyhow::Result;

const SHAREPOINT_FLAGS_WITH_VALUE: &[&str] = &["--theme"];

fn needs_multi_thread_runtime<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    bitefoundry_runtime::cli::needs_multi_thread_runtime(
        args,
        SHAREPOINT_FLAGS_WITH_VALUE,
        bitefoundry_runtime::cli::DEFAULT_MULTI_THREAD_CMDS,
    )
}

fn main() -> Result<()> {
    if let Some(res) = sharepoint_cli::cli::try_fast_help_or_version() {
        return res;
    }

    let multi_thread = needs_multi_thread_runtime(std::env::args_os());
    bitefoundry_runtime::cli::run_with_adaptive_runtime(multi_thread, move || async move {
        let _ = rustls::crypto::ring::default_provider().install_default();
        if multi_thread {
            tokio::task::spawn_blocking(sharepoint_cli::updater::cleanup_stale_old_binary);
        } else {
            sharepoint_cli::updater::cleanup_stale_old_binary();
        }
        sharepoint_cli::cli::run_from_env().await
    })
}

#[cfg(test)]
mod tests {
    use super::needs_multi_thread_runtime;

    #[test]
    fn detects_multi_thread_commands_only_for_tui_serve_mcp_and_daemon_run() {
        assert!(needs_multi_thread_runtime(["sharepoint"]));
        assert!(needs_multi_thread_runtime(["onedrive"]));
        assert!(needs_multi_thread_runtime([
            "sharepoint",
            "--theme",
            "dracula"
        ]));
        assert!(needs_multi_thread_runtime(["sharepoint", "--theme=nord"]));
        assert!(needs_multi_thread_runtime([
            "sharepoint",
            "--no-nerd-fonts"
        ]));
        assert!(needs_multi_thread_runtime([
            "sharepoint",
            "--theme",
            "default",
            "tui"
        ]));
        assert!(!needs_multi_thread_runtime([
            "sharepoint",
            "--theme",
            "dracula",
            "ls"
        ]));
        assert!(needs_multi_thread_runtime(["sp", "tui"]));
        assert!(needs_multi_thread_runtime(["sharepoint", "serve"]));
        assert!(needs_multi_thread_runtime(["sharepoint", "api"]));
        assert!(!needs_multi_thread_runtime(["sharepoint", "mcp"]));
        assert!(!needs_multi_thread_runtime(["sharepoint", "mcp-server"]));
        assert!(needs_multi_thread_runtime(["sharepoint", "daemon", "run"]));

        for sub in ["status", "stop", "start", "restart"] {
            assert!(
                !needs_multi_thread_runtime(["sharepoint", "daemon", sub]),
                "daemon {sub}"
            );
        }

        for cmd in [
            "login",
            "logout",
            "whoami",
            "doctor",
            "sites",
            "drives",
            "ls",
            "tree",
            "info",
            "cat",
            "download",
            "upload",
            "mkdir",
            "mv",
            "rm",
            "search",
            "share",
            "recent",
            "shared",
            "preview",
            "preview-file",
            "update",
            "--help",
            "-h",
            "--version",
            "-V",
        ] {
            assert!(!needs_multi_thread_runtime(["sharepoint", cmd]), "{cmd}");
        }
    }
}
