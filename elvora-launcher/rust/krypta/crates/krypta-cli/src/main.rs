//! `krypta` — the KRYPTA command line.
//!
//! Commands are read-only. `scan` uses KRYPTA's ordered parallel worker map over the existing
//! Xbox detectors; `inspect` and `hash` operate on one input.

use krypta_assets::{extract, parse_bytes, ExtractOptions, Kinds};
use krypta_core::{format_bytes, hash_file, VERSION};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: krypta <command> [options]\n\
  version\n\
  hash <file>\n\
  inspect <path> [--json]\n\
  scan <path> [--jobs N] [--json]\n\
  extract <archive.rpf> --out DIR [--limit BYTES] [--max-bytes BYTES]\n\
          [--only mesh,rbf0,psi,meta,xml,raw] [--json]\n\
\n\
scan jobs default to available parallelism, capped at 8.";

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn fail(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("krypta: {message}");
    ExitCode::FAILURE
}

fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|parallelism| parallelism.get())
        .unwrap_or(4)
        .min(8)
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), String> {
    let text = serde_json::to_string(value).map_err(|error| error.to_string())?;
    println!("{text}");
    Ok(())
}

fn command_hash(path: PathBuf) -> ExitCode {
    match hash_file(&path) {
        Ok(digest) => {
            println!("{digest}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

fn command_inspect(arguments: &[String]) -> ExitCode {
    let mut path: Option<PathBuf> = None;
    let mut json = false;
    for argument in arguments {
        if argument == "--json" {
            json = true;
        } else if argument.starts_with('-') {
            return usage();
        } else if path.is_none() {
            path = Some(PathBuf::from(argument));
        } else {
            return usage();
        }
    }
    let Some(path) = path else {
        return usage();
    };
    let report = match krypta_xbox::inspect(&path) {
        Ok(report) => report,
        Err(error) => return fail(error),
    };
    let failed = !report.errors.is_empty();
    if json {
        if let Err(error) = print_json(&report) {
            return fail(error);
        }
        if failed {
            return fail("inspection incomplete; see errors");
        }
        return ExitCode::SUCCESS;
    }
    println!("{}", report.path);
    println!("  {} bytes", report.size);
    if report.detections.is_empty() {
        println!("  unidentified");
    }
    for detection in &report.detections {
        println!("  {} ({})", detection.format, detection.confidence);
    }
    for error in &report.errors {
        println!("  read error: {error}");
    }
    if failed {
        eprintln!("krypta: inspection incomplete; see errors");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn command_scan(arguments: &[String]) -> ExitCode {
    let mut path: Option<PathBuf> = None;
    let mut json = false;
    let mut jobs = default_jobs();
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        if argument == "--json" {
            json = true;
            index += 1;
        } else if argument == "--jobs" {
            let Some(value) = arguments.get(index + 1) else {
                return usage();
            };
            match value.parse::<usize>() {
                Ok(parsed) if parsed > 0 => jobs = parsed,
                _ => return usage(),
            }
            index += 2;
        } else if argument.starts_with('-') {
            return usage();
        } else if path.is_none() {
            path = Some(PathBuf::from(argument));
            index += 1;
        } else {
            return usage();
        }
    }
    let Some(path) = path else {
        return usage();
    };
    let report = match krypta_xbox::scan(&path, jobs) {
        Ok(report) => report,
        Err(error) => return fail(error),
    };
    if json {
        if let Err(error) = print_json(&report) {
            return fail(error);
        }
        if !report.complete {
            return fail("scan incomplete; see problems");
        }
        return ExitCode::SUCCESS;
    }
    println!("{}", report.root);
    println!("  {}", krypta_xbox::summary(&report));
    if report.sidecars > 0 || report.other_skipped > 0 {
        println!(
            "  skipped: {} sidecars, {} other entries",
            report.sidecars, report.other_skipped
        );
    }
    for problem in &report.problems {
        println!("  problem: {problem}");
    }
    if !report.complete {
        eprintln!("krypta: scan incomplete; see problems");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn command_extract(arguments: &[String]) -> ExitCode {
    let mut archive: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut limit = 0;
    let mut max_bytes = 0;
    let mut only: Option<String> = None;
    let mut json = false;
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        match argument.as_str() {
            "--out" => {
                let Some(value) = arguments.get(index + 1) else {
                    return usage();
                };
                out = Some(PathBuf::from(value));
                index += 2;
            }
            "--limit" => {
                let Some(value) = arguments
                    .get(index + 1)
                    .and_then(|value| parse_bytes(value))
                else {
                    return usage();
                };
                limit = value;
                index += 2;
            }
            "--max-bytes" => {
                let Some(value) = arguments
                    .get(index + 1)
                    .and_then(|value| parse_bytes(value))
                else {
                    return usage();
                };
                max_bytes = value;
                index += 2;
            }
            "--only" => {
                let Some(value) = arguments.get(index + 1) else {
                    return usage();
                };
                only = Some(value.clone());
                index += 2;
            }
            "--json" => {
                json = true;
                index += 1;
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            value if value.starts_with('-') => return usage(),
            value => {
                if archive.is_some() {
                    return usage();
                }
                archive = Some(PathBuf::from(value));
                index += 1;
            }
        }
    }
    let (Some(archive), Some(out)) = (archive, out) else {
        return usage();
    };
    let mut kinds = Kinds::all();
    if let Some(only) = &only {
        kinds = Kinds::none();
        if !kinds.select(only) {
            eprintln!("krypta: unknown kind list {only}");
            return usage();
        }
    }
    let options = ExtractOptions {
        limit,
        max_bytes,
        kinds,
    };
    let report = match extract(&archive, &out, &options) {
        Ok(report) => report,
        Err(error) => return fail(error),
    };
    if json {
        if let Err(error) = print_json(&report) {
            return fail(error);
        }
    } else {
        println!(
            "{}: {} streams, {} inflated, {} unread",
            report.archive,
            report.streams,
            format_bytes(report.inflated),
            format_bytes(report.unread)
        );
        println!(
            "wrote {} files, {} decoded{}",
            report.files,
            format_bytes(report.bytes),
            if report.stopped {
                " (stopped at --max-bytes)"
            } else {
                ""
            }
        );
        println!("  {:<6} {:>7} files  {:>10}", "kind", "", "bytes");
        for (kind, totals) in &report.by_kind {
            println!(
                "  {kind:<6} {:>7} files  {:>10}",
                totals.files,
                format_bytes(totals.bytes)
            );
        }
        println!(
            "  {} meshes carry a recovered asset name, {} blank streams skipped",
            report.named, report.blank
        );
        println!("manifest written to {}", report.manifest);
    }
    for warning in &report.warnings {
        eprintln!("krypta: {warning}");
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = arguments.split_first() else {
        return usage();
    };
    match command.as_str() {
        "version" if rest.is_empty() => {
            println!("krypta {VERSION}");
            ExitCode::SUCCESS
        }
        "hash" if rest.len() == 1 => command_hash(PathBuf::from(&rest[0])),
        "inspect" => command_inspect(rest),
        "scan" => command_scan(rest),
        "extract" => command_extract(rest),
        _ => usage(),
    }
}
