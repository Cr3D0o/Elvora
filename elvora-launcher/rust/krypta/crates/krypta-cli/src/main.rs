//! `krypta` — the KRYPTA command line.
//!
//! Commands are read-only. `scan` uses KRYPTA's ordered parallel worker map over the existing
//! Xbox detectors; `inspect` and `hash` operate on one input, and `ps5` unwraps one PS5 SELF in
//! memory without writing an output file.

use krypta_assets::{extract, parse_args, ExtractArgsError};
use krypta_core::{format_bytes, hash_file, VERSION};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: krypta <command> [options]\n\
  version\n\
  hash <file>\n\
  inspect <path> [--json]\n\
  ps5 <self> [--json]\n\
  shader <file> [--json]\n\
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

fn path_and_json(arguments: &[String]) -> Option<(PathBuf, bool)> {
    let mut path = None;
    let mut json = false;
    for argument in arguments {
        if argument == "--json" {
            json = true;
        } else if argument.starts_with('-') || path.is_some() {
            return None;
        } else {
            path = Some(PathBuf::from(argument));
        }
    }
    path.map(|path| (path, json))
}

fn command_inspect(arguments: &[String]) -> ExitCode {
    let Some((path, json)) = path_and_json(arguments) else {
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

fn command_ps5(arguments: &[String]) -> ExitCode {
    if arguments
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some((path, json)) = path_and_json(arguments) else {
        return usage();
    };
    let report = match krypta_ps5::inspect(&path) {
        Ok(report) => report,
        Err(error) => return fail(error),
    };
    if json {
        if let Err(error) = print_json(&report) {
            return fail(error);
        }
        return ExitCode::SUCCESS;
    }
    println!("{}", report.path);
    println!("  container: {} ({} bytes)", report.self_kind, report.bytes);
    println!("  sha256: {}", report.sha256);
    println!(
        "  ELF: {} {} {} (0x{:04x}), type {}, entry 0x{:x}",
        report.elf.class,
        report.elf.endianness,
        report.elf.machine,
        report.elf.machine_id,
        report.elf.kind,
        report.elf.entry
    );
    println!(
        "  {} program headers, {} PT_LOAD; {} bytes, sha256 {}",
        report.elf.program_headers, report.elf.load_segments, report.elf.bytes, report.elf.sha256
    );
    ExitCode::SUCCESS
}

fn command_shader(arguments: &[String]) -> ExitCode {
    if arguments
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some((path, json)) = path_and_json(arguments) else {
        return usage();
    };
    let report = match krypta_shaders::inspect(&path) {
        Ok(report) => report,
        Err(error) => return fail(error),
    };
    if json {
        if let Err(error) = print_json(&report) {
            return fail(error);
        }
        return ExitCode::SUCCESS;
    }
    println!("{}", report.path);
    println!("  {} bytes", report.bytes);
    println!("  sha256: {}", report.sha256);
    println!("  container: {}", report.format);
    if let Some(dxbc) = &report.dxbc {
        println!(
            "  {} chunks{}",
            dxbc.chunk_count,
            if dxbc.has_dxil { ", DXIL present" } else { "" }
        );
        for chunk in &dxbc.chunks {
            println!(
                "    {} at 0x{:x}: {} bytes",
                chunk.fourcc, chunk.offset, chunk.bytes
            );
        }
    }
    if let Some(spirv) = &report.spirv {
        println!(
            "  SPIR-V version 0x{:08x}, generator {}, bound {}, schema {}, {} words",
            spirv.version, spirv.generator, spirv.bound, spirv.schema, spirv.instruction_words
        );
    }
    ExitCode::SUCCESS
}

fn command_extract(arguments: &[String]) -> ExitCode {
    let parsed = match parse_args(arguments.iter().cloned(), true) {
        Ok(parsed) => parsed,
        Err(ExtractArgsError::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(ExtractArgsError::UnknownKind(kinds)) => {
            eprintln!("krypta: unknown kind list {kinds}");
            return usage();
        }
        Err(_) => return usage(),
    };
    let report = match extract(&parsed.archive, &parsed.out, &parsed.options) {
        Ok(report) => report,
        Err(error) => return fail(error),
    };
    if parsed.json {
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
        "ps5" => command_ps5(rest),
        "shader" => command_shader(rest),
        "scan" => command_scan(rest),
        "extract" => command_extract(rest),
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_shader_command_reads_a_synthetic_dxbc() {
        let path = std::env::temp_dir().join(format!(
            "krypta-cli-shader-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut bytes = vec![0u8; 32];
        bytes[..4].copy_from_slice(b"DXBC");
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        bytes[24..28].copy_from_slice(&56u32.to_le_bytes());
        bytes[28..32].copy_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&36u32.to_le_bytes());
        bytes.extend_from_slice(b"DXIL");
        bytes.extend_from_slice(&12u32.to_le_bytes());
        bytes.extend_from_slice(b"0123456789ab");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(&bytes).unwrap();
        drop(file);
        let code = command_shader(&[path.display().to_string(), "--json".to_string()]);
        assert_eq!(code, ExitCode::SUCCESS);
        std::fs::remove_file(path).unwrap();
    }
}
