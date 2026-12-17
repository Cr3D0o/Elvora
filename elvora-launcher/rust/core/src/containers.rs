//! Container, archive and Mach-O command handlers.

use crate::{archive, macho, pfs, zipfmt};
use elvora_codecs::pak::Pak;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::ExitCode;

pub(crate) fn is_ffpfsc(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.eq_ignore_ascii_case("ffpfsc"))
        .unwrap_or(false)
}

pub(crate) fn plan(path: &Path, icon: Option<&Path>) -> ExitCode {
    let read = if is_ffpfsc(path) {
        pfs::plan(path)
    } else {
        zipfmt::plan(path)
    };
    match read {
        Ok(plan) => {
            if let (Some(icon), Some(bytes)) = (icon, plan.icon.as_deref()) {
                if let Err(error) = fs::write(icon, bytes) {
                    eprintln!("elvora-backend: cannot write {}: {error}", icon.display());
                    return ExitCode::FAILURE;
                }
            }
            println!("{}", plan.json());
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn unpack(path: &Path, dest: &Path) -> ExitCode {
    archive::watch_cancel();
    let progress = |done: i64, total: i64| {
        eprintln!("progress {done} {total}");
    };
    let cancel = archive::cancelled;
    let read = if is_ffpfsc(path) {
        pfs::unpack(path, dest, &progress, &cancel)
    } else {
        zipfmt::unpack(path, dest, &progress, &cancel)
    };
    match read {
        Ok(()) => ExitCode::SUCCESS,
        Err(archive::UnpackError::Cancelled) => {
            eprintln!("cancelled");
            ExitCode::from(3)
        }
        Err(archive::UnpackError::Message(message)) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// The archive's version, mount point and paths as one JSON object. Errors go to stderr so a
/// caller never mistakes a partial listing for a valid one.
pub(crate) fn pak_list(path: &Path) -> ExitCode {
    match Pak::open(path).and_then(|pak| {
        let info = pak.info();
        serde_json::to_string(&serde_json::json!({
            "version": info.version,
            "mount": info.mount,
            "paths": info.paths,
        }))
        .map_err(|error| elvora_codecs::pak::Error::from(io::Error::other(error)))
    }) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("elvora-backend: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn pak_read(path: &Path, selector: &str, suffix: bool) -> ExitCode {
    let read = Pak::open(path).and_then(|mut pak| {
        if suffix {
            pak.file_ending_with(selector)?.ok_or_else(|| {
                elvora_codecs::pak::Error::from(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no entry ends with {selector}"),
                ))
            })
        } else {
            pak.file(selector)
        }
    });
    match read {
        Ok(bytes) => match io::stdout().write_all(&bytes) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("elvora-backend: cannot write the extracted file: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("elvora-backend: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn unwrap_self(input: &str, output: &str) -> ExitCode {
    let bytes = match fs::read(input) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("elvora-backend: cannot read {input}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let elf = match elvora_self::unwrap(&bytes) {
        Ok(elf) => elf,
        Err(error) => {
            eprintln!("elvora-backend: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = fs::write(output, &elf) {
        eprintln!("elvora-backend: cannot write {output}: {error}");
        return ExitCode::FAILURE;
    }
    println!("{}", elf.len());
    ExitCode::SUCCESS
}

pub(crate) fn check_self(input: &str) -> ExitCode {
    let bytes = match fs::read(input) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("elvora-backend: cannot read {input}: {error}");
            return ExitCode::FAILURE;
        }
    };
    if !elvora_self::is_container(&bytes) {
        eprintln!("elvora-backend: {input} is not a SELF container");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

pub(crate) fn apply_patches(patches: &str, eboot: &str) -> ExitCode {
    match macho::apply(Path::new(patches), Path::new(eboot)) {
        Ok(results) => {
            let entries: Vec<String> = results
                .iter()
                .map(|(name, state)| {
                    format!(
                        "[{},{}]",
                        archive::json_string(name),
                        archive::json_string(state)
                    )
                })
                .collect();
            println!("[{}]", entries.join(","));
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn resolution_offsets(patches: &str, eboot: &str) -> ExitCode {
    match macho::resolution_offsets(Path::new(patches), Path::new(eboot)) {
        Ok(Some((width, height))) => {
            println!("{{\"width\":{width},\"height\":{height}}}");
            ExitCode::SUCCESS
        }
        Ok(None) => {
            println!("null");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn write_resolution(patches: &str, eboot: &str, resolution: &str) -> ExitCode {
    match macho::write_resolution(Path::new(patches), Path::new(eboot), resolution) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
