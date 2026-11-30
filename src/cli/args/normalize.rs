use std::ffi::OsString;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches};

use super::Cli;
use crate::config::Persona;

pub fn try_fast_help_or_version() -> Option<Result<()>> {
    let args: Vec<String> = std::env::args().collect();
    let persona = Persona::detect();
    let version = bitefoundry_runtime::cli::try_fast_help_or_version(
        &args,
        persona.bin_name(),
        env!("CARGO_PKG_VERSION"),
    )?;
    println!("{version}");
    Some(Ok(()))
}

fn is_hyphen_literal_value(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('-') else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    if s == "-h" {
        return false;
    }
    if s.contains('\n') || s.contains('\r') {
        return true;
    }
    if let Some(after_double) = rest.strip_prefix('-') {
        if after_double.is_empty() {
            return false;
        }
        return !after_double.as_bytes()[0].is_ascii_alphanumeric();
    }
    true
}

fn normalize_hyphen_option_arg(
    args: Vec<OsString>,
    target_flag: &str,
    other_value_flags: &[&str],
) -> Vec<OsString> {
    let mut out = Vec::with_capacity(args.len());
    out.push(args[0].clone());
    out.push(args[1].clone());

    let mut i = 2;
    while i < args.len() {
        let token = &args[i];
        let Some(text) = token.to_str() else {
            out.push(token.clone());
            i += 1;
            continue;
        };
        if text == "--" {
            out.extend_from_slice(&args[i..]);
            break;
        }
        if other_value_flags.contains(&text) {
            out.push(token.clone());
            if let Some(next) = args.get(i + 1) {
                out.push(next.clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if text == target_flag {
            if let Some(next) = args.get(i + 1) {
                if next.to_str().is_some_and(is_hyphen_literal_value) {
                    let mut combined = OsString::with_capacity(target_flag.len() + 1 + next.len());
                    combined.push(target_flag);
                    combined.push("=");
                    combined.push(next);
                    out.push(combined);
                    i += 2;
                    continue;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    out
}

fn normalize_single_hyphen_positional(
    args: Vec<OsString>,
    value_flags: &[&str],
    known_short_flags: &[&str],
) -> Vec<OsString> {
    let mut out = Vec::with_capacity(args.len() + 1);
    out.push(args[0].clone());
    out.push(args[1].clone());

    let mut deferred_positional: Option<OsString> = None;
    let mut seen_positional = false;
    let mut saw_double_dash = false;

    let mut i = 2;
    while i < args.len() {
        let token = &args[i];
        let Some(text) = token.to_str() else {
            seen_positional = true;
            out.push(token.clone());
            i += 1;
            continue;
        };
        if text == "--" {
            saw_double_dash = true;
            out.push(token.clone());
            if let Some(pos) = deferred_positional.take() {
                out.push(pos);
            }
            out.extend_from_slice(&args[i + 1..]);
            break;
        }
        if value_flags.contains(&text) {
            out.push(token.clone());
            if let Some(next) = args.get(i + 1) {
                out.push(next.clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if known_short_flags.contains(&text) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if text.starts_with('-') {
            if !seen_positional && is_hyphen_literal_value(text) {
                deferred_positional = Some(token.clone());
                seen_positional = true;
            } else {
                out.push(token.clone());
            }
            i += 1;
            continue;
        }
        seen_positional = true;
        out.push(token.clone());
        i += 1;
    }

    if let Some(pos) = deferred_positional {
        if !saw_double_dash {
            out.push(OsString::from("--"));
        }
        out.push(pos);
    }
    out
}

fn normalize_hyphen_text_args(args: Vec<OsString>) -> Vec<OsString> {
    if args.len() < 3 {
        return args;
    }
    let Some(subcmd) = args[1].to_str() else {
        return args;
    };
    match subcmd {
        "mv" => normalize_hyphen_option_arg(
            args,
            "--name",
            &["--drive", "--site", "--parent", "--theme"],
        ),
        "upload" | "up" => normalize_hyphen_option_arg(
            args,
            "--name",
            &[
                "--drive",
                "--site",
                "--item-id",
                "--if-match",
                "--conflict",
                "--theme",
            ],
        ),
        "mkdir" => normalize_single_hyphen_positional(
            args,
            &["--drive", "--site", "--parent", "--theme"],
            &[],
        ),
        "search" => normalize_single_hyphen_positional(
            args,
            &["--drive", "--site", "--limit", "--top", "--theme"],
            &[],
        ),
        "info" => normalize_single_hyphen_positional(
            args,
            &["--drive", "--site", "--versions-limit", "--theme"],
            &["-p"],
        ),
        "cat" => normalize_single_hyphen_positional(
            args,
            &["--drive", "--site", "--max-bytes", "--theme"],
            &["-p"],
        ),
        "download" | "dl" => normalize_single_hyphen_positional(
            args,
            &["--drive", "--site", "--dir", "--out", "--theme"],
            &[],
        ),
        "rm" => normalize_single_hyphen_positional(args, &["--drive", "--site", "--theme"], &[]),
        _ => args,
    }
}

pub(in crate::cli) fn args_has_json_flag(args: &[OsString]) -> bool {
    for arg in args.iter().skip(1) {
        if arg == "--" {
            break;
        }
        if arg == "--json" {
            return true;
        }
    }
    false
}

pub fn parse_cli_from<I, T>(
    args: I,
    bin_name: &'static str,
) -> std::result::Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let normalized = normalize_hyphen_text_args(args.into_iter().map(Into::into).collect());
    let mut matches = Cli::command()
        .name(bin_name)
        .bin_name(bin_name)
        .try_get_matches_from(normalized)?;
    Cli::from_arg_matches_mut(&mut matches)
}
