//! `xbox-extract <archive.rpf> --out DIR`: the command-line front end for
//! [`xbox_detect::extract`]. The extraction rules and the option parser are shared with
//! KRYPTA's `krypta extract`; this file only prints the summary and maps errors to exit codes.

use std::process::ExitCode;
use xbox_detect::extract::{extract_with_summary, parse_args, ExtractArgsError};

const USAGE: &str = "usage: xbox-extract <archive.rpf> --out DIR [--limit BYTES]
                     [--max-bytes N] [--only mesh,rbf0,psi,meta,xml,raw]
  --out DIR        directory to write decoded files and manifest.tsv
  --limit N        carve only N compressed payload bytes (0 or omitted: the whole payload)
  --max-bytes N    stop after writing roughly N decoded bytes
  --only KINDS     comma-separated subset of mesh, rbf0, psi, meta, xml, raw
                   (default: all but raw)";

fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn main() -> ExitCode {
    let parsed = match parse_args(std::env::args_os().skip(1), false) {
        Ok(parsed) => parsed,
        Err(ExtractArgsError::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(ExtractArgsError::UnknownKind(kinds)) => {
            eprintln!("unknown kind list {kinds}");
            return usage();
        }
        Err(_) => return usage(),
    };
    let report =
        match extract_with_summary(&parsed.archive, &parsed.out, &parsed.options, |summary| {
            println!(
                "{}: {} streams, {} inflated, {} unread",
                parsed.archive.display(),
                summary.streams,
                size(summary.inflated),
                size(summary.unread)
            );
        }) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        };
    for warning in &report.warnings {
        eprintln!("{warning}");
    }
    println!(
        "wrote {} files, {} decoded{}",
        report.files,
        size(report.bytes),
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
            size(totals.bytes)
        );
    }
    println!(
        "  {} meshes carry a recovered asset name, {} blank streams skipped",
        report.named, report.blank
    );
    println!("manifest written to {}", report.manifest);
    ExitCode::SUCCESS
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}
