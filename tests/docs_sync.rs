//! 1:1 cross-verification tests preventing drift between Rust code, TUI `?` Help,
//! `README.md`, `docs/MCP.md`, `docs/API.md`, `docs/openapi.yaml`, and `docs/design.md`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::CommandFactory;
use ratatui::{backend::TestBackend, layout::Rect, Terminal};

use sharepoint_cli::{
    cli::Cli,
    config::DEFAULT_SERVE_PORT,
    mcp,
    serve::ServeOptions,
    ui::{
        action::{registry::SHAREPOINT_ACTION_DESCRIPTORS, SHAREPOINT_ACTIONS},
        app::UiState,
        hitmap::HitMap,
        overlays::HelpOverlay,
    },
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_doc(rel_path: &str) -> String {
    let path = repo_root().join(rel_path);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

/// Extracts the first backticked token (`\`name\``) from every numbered list entry
/// (`1. \`name\``) under a section heading until the next `## ` or `### ` heading.
fn parse_markdown_numbered_tool_list(doc: &str, heading_prefix: &str) -> BTreeSet<String> {
    let mut in_section = false;
    let mut names = BTreeSet::new();
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(heading_prefix) {
            in_section = true;
            continue;
        }
        if in_section && (trimmed.starts_with("## ") || trimmed.starts_with("### ")) {
            break;
        }
        if !in_section {
            continue;
        }
        let Some((num, rest)) = trimmed.split_once(". ") else {
            continue;
        };
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let rest = rest.trim_start();
        if let Some(after_open) = rest.strip_prefix('`') {
            if let Some(end) = after_open.find('`') {
                let token = &after_open[..end];
                if !token.is_empty() {
                    names.insert(token.to_string());
                }
            }
        }
    }
    names
}

/// Extracts all backticked MCP tool names from the `Exposes ...` line in the
/// `### Model Context Protocol` section of `README.md`.
fn parse_readme_mcp_tools(readme: &str) -> BTreeSet<String> {
    let mut in_section = false;
    let mut names = BTreeSet::new();
    for line in readme.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("### Model Context Protocol") {
            in_section = true;
            continue;
        }
        if in_section && (trimmed.starts_with("## ") || trimmed.starts_with("### ")) {
            break;
        }
        if !in_section {
            continue;
        }
        if trimmed.starts_with("Exposes ") {
            let mut rest = trimmed;
            while let Some(start) = rest.find('`') {
                let after = &rest[start + 1..];
                let Some(end) = after.find('`') else {
                    break;
                };
                let token = &after[..end];
                if !token.is_empty()
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit())
                {
                    names.insert(token.to_string());
                }
                rest = &after[end + 1..];
            }
            break;
        }
    }
    names
}

// ---------------------------------------------------------------------------
// Invariant 1: clap CLI <-> README.md
// ---------------------------------------------------------------------------

#[test]
fn cli_subcommands_and_flags_are_documented_in_readme() {
    let readme = read_doc("README.md");
    let mut cmd = Cli::command();
    cmd.build();

    let mut missing_subcommands = Vec::new();
    let mut subcommand_count = 0usize;
    for sub in cmd.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        let name = sub.get_name();
        if name == "help" {
            continue;
        }
        subcommand_count += 1;
        let backticked = format!("`{name}`");
        let invoked_sp = format!("sharepoint {name}");
        let invoked_od = format!("bitefoundry-onedrive {name}");
        if !readme.contains(&backticked)
            && !readme.contains(&invoked_sp)
            && !readme.contains(&invoked_od)
        {
            missing_subcommands.push(name.to_string());
        }
    }
    assert!(
        subcommand_count >= 25,
        "expected >= 25 top-level CLI subcommands, found {subcommand_count}"
    );
    assert!(
        missing_subcommands.is_empty(),
        "CLI subcommands missing from README.md: {missing_subcommands:?}"
    );

    // Every non-hidden global flag on Cli must appear in README.md.
    let mut missing_global_flags = Vec::new();
    for arg in cmd.get_arguments() {
        if !arg.is_global_set() || arg.is_hide_set() {
            continue;
        }
        if let Some(long) = arg.get_long() {
            let flag = format!("--{long}");
            if !readme.contains(&flag) {
                missing_global_flags.push(flag);
            }
        }
    }
    assert!(
        missing_global_flags.is_empty(),
        "Global CLI flags missing from README.md: {missing_global_flags:?}"
    );

    // Key cross-command output flags must also be documented in README.md.
    for flag in [
        "--no-nerd-fonts",
        "--theme",
        "--json",
        "-p",
        "--print",
        "--pager",
    ] {
        assert!(
            readme.contains(flag),
            "expected key CLI flag `{flag}` to be documented in README.md"
        );
    }
}

// ---------------------------------------------------------------------------
// Invariant 2: SHAREPOINT_ACTIONS (ActionRegistry) <-> ? Help <-> README.md
// ---------------------------------------------------------------------------

#[test]
fn action_registry_matches_help_overlay_and_readme() {
    let readme = read_doc("README.md");

    // 1. Every descriptor in SHAREPOINT_ACTION_DESCRIPTORS must appear in SHAREPOINT_ACTIONS.help_groups().
    let help_groups = SHAREPOINT_ACTIONS.help_groups();
    let grouped_count: usize = help_groups.iter().map(|(_, entries)| entries.len()).sum();
    assert_eq!(
        grouped_count,
        SHAREPOINT_ACTION_DESCRIPTORS.len(),
        "SHAREPOINT_ACTIONS.help_groups() count must match SHAREPOINT_ACTION_DESCRIPTORS"
    );

    // 2. Every keyed action in SHAREPOINT_ACTIONS must be present in the formatted ? Help lines
    //    AND documented in README.md.
    let ui = UiState::new();
    let help_lines = HelpOverlay::build_help_lines(&ui);
    let help_text: String = help_lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut missing_in_help = Vec::new();
    let mut missing_in_readme = Vec::new();
    for desc in SHAREPOINT_ACTION_DESCRIPTORS {
        if desc.keys.is_empty() {
            continue;
        }
        let key_str = desc.keys.join(" ");
        if !help_text.contains(&key_str) {
            missing_in_help.push(format!("{:?} ({key_str})", desc.id));
        }
        let backticked = format!("`{key_str}`");
        let documented = readme.contains(&backticked)
            || readme.lines().any(|line| {
                desc.keys
                    .iter()
                    .all(|key| line.contains(&format!("`{key}`")))
            });
        if !documented {
            missing_in_readme.push(format!("{:?} ({backticked})", desc.id));
        }
    }
    assert!(
        missing_in_help.is_empty(),
        "SHAREPOINT_ACTIONS entries missing from ? Help render lines: {missing_in_help:?}"
    );
    assert!(
        missing_in_readme.is_empty(),
        "SHAREPOINT_ACTIONS keybindings missing from README.md: {missing_in_readme:?}"
    );

    // 3. Wave S2 UX craft features must be documented in README.md.
    for token in [
        "`z`",
        "`J`",
        "`K`",
        "`Ctrl+D`",
        "`Ctrl+U`",
        "`which-key`",
        "`Shift+Y`",
        "`g s`",
        "`y l`",
    ] {
        assert!(
            readme.contains(token),
            "Wave S2 UX feature {token} missing from README.md"
        );
    }

    // 4. Smoke-render the `?` Help overlay onto a TestBackend (top + scrolled bottom)
    //    and verify every group header appears.
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    let mut hitmap = HitMap::default();
    let mut help = HelpOverlay::default();
    let mut rendered = String::new();
    for scroll_to_bottom in [false, true] {
        if scroll_to_bottom {
            help.scroll_y = help.max_scroll_y;
        }
        terminal
            .draw(|frame| {
                help.draw(frame, Rect::new(0, 0, 120, 36), &ui, &mut hitmap);
            })
            .expect("render help overlay");
        rendered.extend(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol()),
        );
    }
    for (group_title, _) in &help_groups {
        assert!(
            rendered.contains(group_title),
            "? Help TestBackend frame missing group header `{group_title}`"
        );
    }
}

// ---------------------------------------------------------------------------
// Invariant 3: MCP tool definitions <-> docs/MCP.md & README.md
// ---------------------------------------------------------------------------

#[test]
fn mcp_tool_catalog_matches_docs_mcp_and_readme() {
    let mcp_md = read_doc("docs/MCP.md");
    let readme = read_doc("README.md");

    let rust_tools: BTreeSet<String> = mcp::tool_catalog()
        .into_iter()
        .map(|tool| {
            tool.get("name")
                .and_then(|v| v.as_str())
                .expect("MCP tool definition must have string name")
                .to_string()
        })
        .collect();
    let tool_count = rust_tools.len();
    assert!(tool_count > 0, "MCP tool catalog must not be empty");

    // Bidirectional equality: Rust MCP catalog <-> docs/MCP.md numbered list.
    let doc_tools = parse_markdown_numbered_tool_list(&mcp_md, "## Tools");
    assert_eq!(
        rust_tools, doc_tools,
        "MCP tool names drifted between src/mcp/catalog.rs and docs/MCP.md"
    );

    // Exact count in docs/MCP.md heading.
    let expected_heading = format!("## Tools ({tool_count})");
    assert!(
        mcp_md.contains(&expected_heading),
        "docs/MCP.md missing exact count heading `{expected_heading}`"
    );

    // Exact count & bidirectional tool list in README.md.
    let expected_highlight_count = format!("{tool_count} tools");
    let expected_section_count = format!("Exposes {tool_count} SharePoint & OneDrive tools");
    assert!(
        readme.contains(&expected_highlight_count),
        "README.md missing exact MCP tool count `{expected_highlight_count}`"
    );
    assert!(
        readme.contains(&expected_section_count),
        "README.md missing exact MCP section count `{expected_section_count}`"
    );
    let readme_tools = parse_readme_mcp_tools(&readme);
    assert_eq!(
        rust_tools, readme_tools,
        "MCP tool names drifted between src/mcp/catalog.rs and README.md"
    );
}

// ---------------------------------------------------------------------------
// Invariant 4: Default HTTP API port consistency across code & docs
// ---------------------------------------------------------------------------

#[test]
fn default_http_port_is_consistent_across_code_and_docs() {
    // Rust constant <-> ServeOptions::default() <-> clap `serve --port` default.
    assert_eq!(ServeOptions::default().port, DEFAULT_SERVE_PORT);

    let mut cmd = Cli::command();
    cmd.build();
    let serve_cmd = cmd
        .get_subcommands()
        .find(|sc| sc.get_name() == "serve")
        .expect("clap must define `serve` subcommand");
    let port_arg = serve_cmd
        .get_arguments()
        .find(|arg| arg.get_long() == Some("port"))
        .expect("`serve` subcommand must define `--port`");
    let clap_default = port_arg
        .get_default_values()
        .first()
        .and_then(|v| v.to_str())
        .expect("`serve --port` must have a default value");
    assert_eq!(
        clap_default,
        DEFAULT_SERVE_PORT.to_string(),
        "clap `serve --port` default drifted from config::DEFAULT_SERVE_PORT"
    );

    // Docs consistency across README.md, docs/API.md, docs/openapi.yaml, and docs/design.md.
    let expected_loopback = format!("127.0.0.1:{DEFAULT_SERVE_PORT}");
    for rel_path in [
        "README.md",
        "docs/API.md",
        "docs/openapi.yaml",
        "docs/design.md",
    ] {
        let content = read_doc(rel_path);
        assert!(
            content.contains(&expected_loopback),
            "{rel_path} must document default loopback address `{expected_loopback}`"
        );
    }
}
