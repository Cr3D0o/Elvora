//! The launcher's conversion and decoding backend.
//!
//! Swift owns the interface and app bundle; every byte-level conversion lives here: SELF
//! containers unwrapped, `.ffpfsc` PFS/PFSC images and zip dumps read and unpacked, and a
//! relinked Mach-O's patches and output resolution written.

mod archive;
mod macho;
mod paths;
mod pfs;
mod zipfmt;

use elvora_codecs::pak::Pak;
use elvora_vortex::cache::{self, CacheIdentityError, CacheIdentityRequest, QuarantineError};
use elvora_vortex::evidence;
use elvora_vortex::frame_log::{self, FrameLogError, FrameSample};
use elvora_vortex::manifest::{self, ManifestBuildRequest, ManifestVerifyRequest};
use elvora_vortex::prebuild::{
    self, BackupError, ValidateError, ValidateRequest, WarmValidateError,
};
use elvora_vortex::prebuild_log;
use elvora_vortex::report;
use elvora_vortex::runtime_log;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufWriter, Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn usage() -> ExitCode {
    eprintln!(
        "usage: elvora-backend unwrap-self <input.self> <output.elf>\n       \
         elvora-backend check-self <input.self>\n       \
         elvora-backend plan <archive> [icon-out]\n       \
         elvora-backend unpack <archive> <folder>\n       \
         elvora-backend apply-patches <patches.json> <eboot>\n       \
         elvora-backend resolution-offsets <patches.json> <eboot>\n       \
         elvora-backend write-resolution <patches.json> <eboot> <WIDTHxHEIGHT>\n       \
         elvora-backend pak-list <archive.pak>\n       \
         elvora-backend pak-read <archive.pak> --path <entry> | --suffix <suffix>\n       \
         elvora-backend vx-cache-identity <title> <build> <game> <runtime> <runtime-hash> <host> <d3d-metal> <profile> <executable>\n       \
         elvora-backend vx-cache-quarantine <home> <title> <identity> <short> <reason> <unix-seconds>\n       \
         elvora-backend vx-manifest-build < request.json\n       \
         elvora-backend vx-manifest-verify < request.json\n       \
         elvora-backend vx-evidence-serve\n       \
         elvora-backend vx-prebuild-backup <cache> <folder>\n       \
         elvora-backend vx-prebuild-library-verify <library>\n       \
         elvora-backend vx-prebuild-index <index> < request.json\n       \
         elvora-backend vx-warm-ledger <done> <bad> <fingerprint>\n       \
         elvora-backend vx-cache-report <cache> <driver> <limit> <library-mapped> <fingerprint> <initially-cancelled> <log>\n       \
         elvora-backend vx-cache-report-prefix <prefix> <limit>\n       \
         elvora-backend vx-library-mapped <log>\n       \
         elvora-backend vx-prebuild-pack-root <source>\n       \
         elvora-backend vx-prebuild-validate < request.json\n       \
         elvora-backend vx-warm-validate < request.json\n       \
         elvora-backend vx-prebuild-parse <log>\n       \
         elvora-backend vx-prebuild-marker <read|write|clear> <cache> [fingerprint]\n       \
         elvora-backend vx-frame-log <parse|build|summary|read> ...\n       \
         elvora-backend vx-log-evidence [created-at-epoch-seconds] < log\n       \
         elvora-backend vx-run-signals < log"
    );
    ExitCode::from(2)
}

fn is_ffpfsc(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.eq_ignore_ascii_case("ffpfsc"))
        .unwrap_or(false)
}

fn plan(path: &Path, icon: Option<&Path>) -> ExitCode {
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

fn unpack(path: &Path, dest: &Path) -> ExitCode {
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
fn pak_list(path: &Path) -> ExitCode {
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

fn pak_read(path: &Path, selector: &str, suffix: bool) -> ExitCode {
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

/// The single manifest command handler shared by the one-shot commands and the persistent helper.
fn manifest_command(
    command: &str,
    payload: serde_json::Value,
) -> Result<serde_json::Value, String> {
    match command {
        "vx-manifest-build" => serde_json::from_value::<ManifestBuildRequest>(payload)
            .map_err(|error| format!("invalid manifest build request: {error}"))
            .and_then(|request| {
                serde_json::to_value(manifest::build(&request))
                    .map_err(|error| format!("cannot encode the manifest build result: {error}"))
            }),
        "vx-manifest-verify" => serde_json::from_value::<ManifestVerifyRequest>(payload)
            .map_err(|error| format!("invalid manifest verification request: {error}"))
            .and_then(|request| {
                serde_json::to_value(manifest::verify(&request)).map_err(|error| {
                    format!("cannot encode the manifest verification result: {error}")
                })
            }),
        "vx-frame-summarize" => serde_json::from_value::<FrameSummarizePayload>(payload)
            .map_err(|error| format!("invalid frame summarize request: {error}"))
            .map(|request| {
                let summary = frame_log::summarize_samples(
                    &request.samples,
                    request.warmup_frames,
                    request.unparsed_frame_lines,
                );
                serde_json::json!({
                    "found": summary.is_some(),
                    "summary": summary,
                })
            }),
        "vx-play-status" => serde_json::from_value::<runtime_log::StatusRequest>(payload)
            .map_err(|error| format!("invalid play status request: {error}"))
            .and_then(|request| {
                serde_json::to_value(runtime_log::play_status(&request))
                    .map_err(|error| format!("cannot encode the play status result: {error}"))
            }),
        other => Err(format!("unknown evidence helper command: {other}")),
    }
}

/// Runs one manifest command from stdin and prints the raw JSON result. This remains for direct
/// CLI use; the app normally uses the persistent helper.
fn manifest_once(command: &str, describe: &str) -> ExitCode {
    let mut input = String::new();
    if let Err(error) = io::stdin().read_to_string(&mut input) {
        eprintln!("elvora-backend: cannot read the {describe} request: {error}");
        return ExitCode::FAILURE;
    }
    let payload: serde_json::Value = match serde_json::from_str(&input) {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("elvora-backend: invalid {describe} request: {error}");
            return ExitCode::FAILURE;
        }
    };
    match manifest_command(command, payload) {
        Ok(result) => match serde_json::to_string(&result) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the {describe} result: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("elvora-backend: {error}");
            ExitCode::FAILURE
        }
    }
}

fn cache_identity(arguments: &[&str]) -> ExitCode {
    let request = CacheIdentityRequest {
        title_id: arguments[0],
        build: Some(arguments[1]),
        game: Path::new(arguments[2]),
        runtime: Path::new(arguments[3]),
        runtime_hash: Some(arguments[4]),
        host: arguments[5],
        d3d_metal_version: Some(arguments[6]),
        profile: Path::new(arguments[7]),
        executable_name: Some(arguments[8]),
    };
    match cache::compute_identity(&request) {
        Ok(identity) => {
            let value = serde_json::json!({
                "titleID": identity.title_id,
                "build": identity.build,
                "gameBytes": identity.game_bytes,
                "gameHash": identity.game_hash,
                "runtimeHash": identity.runtime_hash,
                "host": identity.host,
                "d3dMetalVersion": identity.d3d_metal_version,
                "profileHash": identity.profile_hash,
                "executableName": identity.executable_name,
                "driverIdentity": identity.driver_identity,
                "digest": identity.digest,
            });
            match serde_json::to_string(&value) {
                Ok(text) => {
                    println!("{text}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("elvora-backend: cannot encode the cache identity: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(CacheIdentityError::MissingTitle) => {
            println!("{{\"error\":\"missingTitle\"}}");
            ExitCode::from(4)
        }
        Err(CacheIdentityError::Unreadable(path)) => {
            let value = serde_json::json!({"error": "unreadable", "path": path.to_string_lossy()});
            println!("{value}");
            ExitCode::from(4)
        }
        Err(CacheIdentityError::NotAFile(path)) => {
            let value = serde_json::json!({"error": "notAFile", "path": path.to_string_lossy()});
            println!("{value}");
            ExitCode::from(4)
        }
    }
}

fn prebuild_backup(arguments: &[&str]) -> ExitCode {
    match prebuild::backup(Path::new(arguments[0]), Path::new(arguments[1])) {
        Ok(backup) => match serde_json::to_string(&backup) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the prebuild backup: {error}");
                ExitCode::FAILURE
            }
        },
        Err(BackupError::Failed(message)) => {
            let value = serde_json::json!({"error": "backupFailed", "message": message});
            println!("{value}");
            ExitCode::from(4)
        }
        Err(BackupError::VerificationFailed(path)) => {
            let value = serde_json::json!({"error": "backupVerificationFailed", "path": path});
            println!("{value}");
            ExitCode::from(4)
        }
    }
}

#[derive(serde::Deserialize)]
struct PrebuildIndexRequest {
    #[serde(default)]
    matching: Option<Vec<String>>,
}

const MAX_PREBUILD_INDEX_REQUEST_BYTES: usize = 16 << 20;

fn prebuild_index(arguments: &[&str]) -> ExitCode {
    let mut input = String::new();
    if let Err(error) = io::stdin()
        .take((MAX_PREBUILD_INDEX_REQUEST_BYTES + 1) as u64)
        .read_to_string(&mut input)
    {
        eprintln!("elvora-backend: cannot read the prebuild index request: {error}");
        return ExitCode::FAILURE;
    }
    if input.len() > MAX_PREBUILD_INDEX_REQUEST_BYTES {
        eprintln!("elvora-backend: the prebuild index request is too large");
        return ExitCode::FAILURE;
    }
    let request: PrebuildIndexRequest = if input.trim().is_empty() {
        PrebuildIndexRequest { matching: None }
    } else {
        match serde_json::from_str(&input) {
            Ok(request) => request,
            Err(error) => {
                eprintln!("elvora-backend: invalid prebuild index request: {error}");
                return ExitCode::FAILURE;
            }
        }
    };
    let index = evidence::read_prebuild_index(Path::new(arguments[0]), request.matching.as_deref());
    match serde_json::to_string(&index) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the prebuild index: {error}");
            ExitCode::FAILURE
        }
    }
}

fn warm_ledger(arguments: &[&str]) -> ExitCode {
    let ledger = evidence::parse_warm_ledger(
        Path::new(arguments[0]),
        Path::new(arguments[1]),
        arguments[2],
    );
    match serde_json::to_string(&ledger) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the warm ledger: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse_limit(value: &str) -> Result<usize, String> {
    let parsed: i64 = value
        .parse()
        .map_err(|_| format!("invalid cache report limit: {value}"))?;
    Ok(usize::try_from(parsed.max(0)).unwrap_or(usize::MAX))
}

fn cache_report(arguments: &[&str]) -> ExitCode {
    let limit = match parse_limit(arguments[2]) {
        Ok(limit) => limit,
        Err(error) => {
            eprintln!("elvora-backend: {error}");
            return ExitCode::FAILURE;
        }
    };
    let library_mapped = match arguments[3] {
        "" => None,
        "true" => Some(true),
        "false" => Some(false),
        other => {
            eprintln!("elvora-backend: invalid library-mapped value: {other}");
            return ExitCode::FAILURE;
        }
    };
    let driver = if arguments[1].is_empty() {
        None
    } else {
        Some(Path::new(arguments[1]))
    };
    let fingerprint = if arguments[4].is_empty() {
        None
    } else {
        Some(arguments[4])
    };
    let initially_cancelled = match arguments[5] {
        "true" => true,
        "false" => false,
        other => {
            eprintln!("elvora-backend: invalid initially-cancelled value: {other}");
            return ExitCode::FAILURE;
        }
    };
    let log = if arguments[6].is_empty() {
        None
    } else {
        Some(Path::new(arguments[6]))
    };
    let library_mapped = match library_mapped {
        Some(value) => Some(value),
        None => report::library_mapped(log),
    };
    archive::watch_cancel();
    let cancelled = || initially_cancelled || archive::cancelled();
    let report = report::report_cache(
        Path::new(arguments[0]),
        driver,
        limit,
        library_mapped,
        fingerprint,
        &cancelled,
    );
    match serde_json::to_string(&report) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the cache report: {error}");
            ExitCode::FAILURE
        }
    }
}

fn cache_report_prefix(arguments: &[&str]) -> ExitCode {
    let limit = match parse_limit(arguments[1]) {
        Ok(limit) => limit,
        Err(error) => {
            eprintln!("elvora-backend: {error}");
            return ExitCode::FAILURE;
        }
    };
    let report = report::report_prefix(Path::new(arguments[0]), limit);
    match serde_json::to_string(&report) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the cache report: {error}");
            ExitCode::FAILURE
        }
    }
}

fn library_mapped(arguments: &[&str]) -> ExitCode {
    let value = report::library_mapped(Some(Path::new(arguments[0])));
    println!(
        "{}",
        match value {
            Some(true) => "true",
            Some(false) => "false",
            None => "null",
        }
    );
    ExitCode::SUCCESS
}

const MAX_FRAME_LOG_TEXT_BYTES: usize = 256 << 20;

fn read_frame_log_text() -> Result<String, ExitCode> {
    let mut input = String::new();
    if let Err(error) = io::stdin()
        .take((MAX_FRAME_LOG_TEXT_BYTES + 1) as u64)
        .read_to_string(&mut input)
    {
        eprintln!("elvora-backend: cannot read the frame log text: {error}");
        return Err(ExitCode::FAILURE);
    }
    if input.len() > MAX_FRAME_LOG_TEXT_BYTES {
        eprintln!("elvora-backend: the frame log text is too large");
        return Err(ExitCode::FAILURE);
    }
    Ok(input)
}

fn frame_log_error_json(error: FrameLogError) -> serde_json::Value {
    match error {
        FrameLogError::NotFound(path) => {
            serde_json::json!({"error": "notFound", "path": path})
        }
        FrameLogError::Unreadable(path) => {
            serde_json::json!({"error": "unreadable", "path": path})
        }
        FrameLogError::NoFrames(path) => {
            serde_json::json!({"error": "noFrames", "path": path})
        }
        FrameLogError::MalformedOnly { path, unparsed } => {
            serde_json::json!({"error": "malformedOnly", "path": path, "unparsed": unparsed})
        }
        FrameLogError::NoPositiveFrameTime { path, lines } => {
            serde_json::json!({"error": "noPositiveFrameTime", "path": path, "lines": lines})
        }
        FrameLogError::NothingMeasurableAfterWarmup {
            path,
            lines,
            warmup,
        } => serde_json::json!({
            "error": "nothingMeasurableAfterWarmup",
            "path": path,
            "lines": lines,
            "warmup": warmup,
        }),
    }
}

fn print_json<T: serde::Serialize>(value: &T) -> ExitCode {
    match serde_json::to_string(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the frame log result: {error}");
            ExitCode::FAILURE
        }
    }
}

fn print_frame_summary(result: Result<frame_log::FrameSummary, FrameLogError>) -> ExitCode {
    match result {
        Ok(summary) => print_json(&summary),
        Err(error) => {
            let value = frame_log_error_json(error);
            println!("{value}");
            ExitCode::from(4)
        }
    }
}

fn frame_log_command(arguments: &[String]) -> ExitCode {
    match arguments {
        [action] if action == "parse" => {
            let text = match read_frame_log_text() {
                Ok(text) => text,
                Err(code) => return code,
            };
            print_json(&frame_log::parse_frame_log(&text))
        }
        [action] if action == "build" => {
            let text = match read_frame_log_text() {
                Ok(text) => text,
                Err(code) => return code,
            };
            print_json(&frame_log::runtime_build(&text))
        }
        [action, path, warmup] if action == "summary" => {
            let Ok(warmup) = warmup.parse::<i64>() else {
                eprintln!("elvora-backend: invalid frame log warmup value: {warmup}");
                return ExitCode::FAILURE;
            };
            let text = match read_frame_log_text() {
                Ok(text) => text,
                Err(code) => return code,
            };
            print_frame_summary(frame_log::summarize_text(&text, path, warmup))
        }
        [action, path, warmup] if action == "read" => {
            let Ok(warmup) = warmup.parse::<i64>() else {
                eprintln!("elvora-backend: invalid frame log warmup value: {warmup}");
                return ExitCode::FAILURE;
            };
            print_frame_summary(frame_log::read_log(path, warmup))
        }
        _ => {
            eprintln!("elvora-backend: expected vx-frame-log <parse|build|summary|read> ...");
            ExitCode::FAILURE
        }
    }
}

const MAX_RUNTIME_LOG_TEXT_BYTES: usize = 256 << 20;

fn read_runtime_log_text() -> Result<String, ExitCode> {
    let mut input = String::new();
    if let Err(error) = io::stdin()
        .take((MAX_RUNTIME_LOG_TEXT_BYTES + 1) as u64)
        .read_to_string(&mut input)
    {
        eprintln!("elvora-backend: cannot read the runtime log text: {error}");
        return Err(ExitCode::FAILURE);
    }
    if input.len() > MAX_RUNTIME_LOG_TEXT_BYTES {
        eprintln!("elvora-backend: the runtime log text is too large");
        return Err(ExitCode::FAILURE);
    }
    Ok(input)
}

fn log_evidence_command(arguments: &[String]) -> ExitCode {
    let created_at = match arguments {
        [] => None,
        [value] => match value.parse::<f64>() {
            Ok(value) if value.is_finite() => Some(value),
            _ => {
                eprintln!("elvora-backend: invalid log creation time: {value}");
                return ExitCode::FAILURE;
            }
        },
        _ => {
            eprintln!("elvora-backend: expected vx-log-evidence [created-at-epoch-seconds]");
            return ExitCode::FAILURE;
        }
    };
    let input = match read_runtime_log_text() {
        Ok(input) => input,
        Err(code) => return code,
    };
    print_json(&runtime_log::parse_log_evidence(&input, created_at))
}

fn run_signals_command(arguments: &[String]) -> ExitCode {
    if !arguments.is_empty() {
        eprintln!("elvora-backend: expected vx-run-signals");
        return ExitCode::FAILURE;
    }
    let input = match read_runtime_log_text() {
        Ok(input) => input,
        Err(code) => return code,
    };
    print_json(&runtime_log::parse_run_signals(&input))
}

fn prebuild_marker(arguments: &[String]) -> ExitCode {
    match arguments {
        [action, cache] if action == "read" => {
            match prebuild::read_partial_marker(Path::new(cache)) {
                Some(fingerprint) => match serde_json::to_string(&fingerprint) {
                    Ok(text) => {
                        println!("{text}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("elvora-backend: cannot encode the prebuild marker: {error}");
                        ExitCode::FAILURE
                    }
                },
                None => {
                    println!("null");
                    ExitCode::SUCCESS
                }
            }
        }
        [action, cache, fingerprint] if action == "write" => {
            match prebuild::write_partial_marker(Path::new(cache), fingerprint) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("elvora-backend: cannot write the prebuild marker: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        [action, cache] if action == "clear" => {
            match prebuild::clear_partial_marker(Path::new(cache)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("elvora-backend: cannot clear the prebuild marker: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("elvora-backend: expected vx-prebuild-marker <read|write|clear> <cache> [fingerprint]");
            ExitCode::FAILURE
        }
    }
}

const MAX_PREBUILD_PARSE_TEXT_BYTES: usize = 16 << 20;

fn prebuild_parse(arguments: &[&str]) -> ExitCode {
    let parsed = if arguments[0].is_empty() {
        let mut input = String::new();
        if let Err(error) = io::stdin()
            .take((MAX_PREBUILD_PARSE_TEXT_BYTES + 1) as u64)
            .read_to_string(&mut input)
        {
            eprintln!("elvora-backend: cannot read the prebuild text: {error}");
            return ExitCode::FAILURE;
        }
        if input.len() > MAX_PREBUILD_PARSE_TEXT_BYTES {
            eprintln!("elvora-backend: the prebuild text is too large");
            return ExitCode::FAILURE;
        }
        prebuild_log::parse_prebuild_output(&input)
    } else {
        prebuild_log::parse_prebuild_log(Path::new(arguments[0]))
    };
    match parsed {
        Some(output) => match serde_json::to_string(&output) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the prebuild output: {error}");
                ExitCode::FAILURE
            }
        },
        None => {
            println!("null");
            ExitCode::SUCCESS
        }
    }
}

fn prebuild_pack_root(arguments: &[&str]) -> ExitCode {
    match prebuild::pack_root(Path::new(arguments[0])) {
        Some(path) => match serde_json::to_string(&path.to_string_lossy().to_string()) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the pack root: {error}");
                ExitCode::FAILURE
            }
        },
        None => {
            println!("null");
            ExitCode::SUCCESS
        }
    }
}

const MAX_PREBUILD_VALIDATE_REQUEST_BYTES: usize = 16 << 20;

fn validate_error_json(error: ValidateError) -> serde_json::Value {
    match error {
        ValidateError::ManifestVersionUnsupported(version) => {
            serde_json::json!({"error": "manifestVersionUnsupported", "version": version})
        }
        ValidateError::ManifestTruncated => serde_json::json!({"error": "manifestTruncated"}),
        ValidateError::ManifestIdentityMismatch => {
            serde_json::json!({"error": "manifestIdentityMismatch"})
        }
        ValidateError::ManifestModeMismatch(recorded, requested) => serde_json::json!({
            "error": "manifestModeMismatch",
            "recorded": recorded,
            "requested": requested,
        }),
        ValidateError::ManifestBuildMismatch(recorded, current) => serde_json::json!({
            "error": "manifestBuildMismatch",
            "recorded": recorded,
            "current": current,
        }),
        ValidateError::TextMismatch => serde_json::json!({"error": "textMismatch"}),
        ValidateError::Empty => serde_json::json!({"error": "empty"}),
        ValidateError::PackNotRegular(path) => {
            serde_json::json!({"error": "packNotRegular", "path": path})
        }
        ValidateError::PackEmpty(path) => {
            serde_json::json!({"error": "packEmpty", "path": path})
        }
        ValidateError::PackTooLarge(bytes, cap) => {
            serde_json::json!({"error": "packTooLarge", "bytes": bytes, "cap": cap})
        }
        ValidateError::PackSymlinkDirectory(path) => {
            serde_json::json!({"error": "packSymlinkDirectory", "path": path})
        }
        ValidateError::PackOutsideSource(path) => {
            serde_json::json!({"error": "packOutsideSource", "path": path})
        }
    }
}

fn read_validate_request() -> Result<ValidateRequest, ExitCode> {
    let mut input = String::new();
    if let Err(error) = io::stdin()
        .take((MAX_PREBUILD_VALIDATE_REQUEST_BYTES + 1) as u64)
        .read_to_string(&mut input)
    {
        eprintln!("elvora-backend: cannot read the validation request: {error}");
        return Err(ExitCode::FAILURE);
    }
    if input.len() > MAX_PREBUILD_VALIDATE_REQUEST_BYTES {
        eprintln!("elvora-backend: the validation request is too large");
        return Err(ExitCode::FAILURE);
    }
    serde_json::from_str(&input).map_err(|error| {
        eprintln!("elvora-backend: invalid validation request: {error}");
        ExitCode::FAILURE
    })
}

fn prebuild_validate() -> ExitCode {
    let request = match read_validate_request() {
        Ok(request) => request,
        Err(code) => return code,
    };
    match prebuild::validate(&request) {
        Ok(bytes) => match serde_json::to_string(&serde_json::json!({"bytes": bytes})) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the prebuild validation result: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            let value = validate_error_json(error);
            println!("{value}");
            ExitCode::from(4)
        }
    }
}

fn warm_validate_error_json(error: WarmValidateError) -> serde_json::Value {
    match error {
        WarmValidateError::Empty => serde_json::json!({"error": "empty"}),
        WarmValidateError::TooFewKeys(count) => {
            serde_json::json!({"error": "tooFewKeys", "count": count})
        }
        WarmValidateError::UnsupportedVersion(version) => {
            serde_json::json!({"error": "unsupportedVersion", "version": version})
        }
        WarmValidateError::ManifestIdentityMismatch => {
            serde_json::json!({"error": "manifestIdentityMismatch"})
        }
        WarmValidateError::ManifestModeMismatch(recorded, requested) => serde_json::json!({
            "error": "manifestModeMismatch",
            "recorded": recorded,
            "requested": requested,
        }),
        WarmValidateError::ManifestBuildMismatch(recorded, current) => serde_json::json!({
            "error": "manifestBuildMismatch",
            "recorded": recorded,
            "current": current,
        }),
        WarmValidateError::TextMismatch => serde_json::json!({"error": "textMismatch"}),
    }
}

fn warm_validate() -> ExitCode {
    let request = match read_validate_request() {
        Ok(request) => request,
        Err(code) => return code,
    };
    match prebuild::validate_warm(&request) {
        Ok(()) => match serde_json::to_string(&serde_json::json!({"ok": true})) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the warm validation result: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            let value = warm_validate_error_json(error);
            println!("{value}");
            ExitCode::from(4)
        }
    }
}

fn prebuild_library_verify(arguments: &[&str]) -> ExitCode {
    println!(
        "{}",
        if prebuild::verify_library(Path::new(arguments[0])) {
            "true"
        } else {
            "false"
        }
    );
    ExitCode::SUCCESS
}

fn cache_quarantine(arguments: &[&str]) -> ExitCode {
    let epoch: i64 = match arguments[5].parse() {
        Ok(epoch) => epoch,
        Err(_) => {
            eprintln!("elvora-backend: invalid quarantine timestamp");
            return ExitCode::FAILURE;
        }
    };
    match cache::quarantine(
        Path::new(arguments[0]),
        arguments[1],
        arguments[2],
        arguments[3],
        arguments[4],
        epoch,
    ) {
        Ok(Some(path)) => match serde_json::to_string(&path.to_string_lossy().to_string()) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the quarantine path: {error}");
                ExitCode::FAILURE
            }
        },
        Ok(None) => {
            println!("null");
            ExitCode::SUCCESS
        }
        Err(QuarantineError::OutsideCacheRoot) => {
            println!("{{\"error\":\"outsideCacheRoot\"}}");
            ExitCode::from(4)
        }
        Err(QuarantineError::SymbolicLink) => {
            println!("{{\"error\":\"symbolicLink\"}}");
            ExitCode::from(4)
        }
        Err(QuarantineError::Io(message)) => {
            eprintln!("elvora-backend: {message}");
            ExitCode::FAILURE
        }
    }
}

#[derive(serde::Deserialize)]
struct ManifestServeRequest {
    command: String,
    payload: serde_json::Value,
}

#[derive(serde::Deserialize)]
struct FrameSummarizePayload {
    samples: Vec<FrameSample>,
    #[serde(rename = "warmupFrames")]
    warmup_frames: i64,
    #[serde(rename = "unparsedFrameLines")]
    unparsed_frame_lines: i64,
}

const MAX_MANIFEST_REQUEST_BYTES: usize = 16 << 20;

enum ManifestLine {
    Eof,
    Oversized,
    Text(Vec<u8>),
}

/// Reads one newline-delimited request with a hard size cap. An oversized line is discarded up
/// to its newline so the next request on the pipe stays aligned. The final line may omit the
/// newline, matching `BufRead::lines`.
fn read_bounded_line(reader: &mut impl BufRead, limit: usize) -> io::Result<ManifestLine> {
    let mut line = Vec::new();
    let mut oversized = false;
    let mut read_any = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if !read_any && line.is_empty() && !oversized {
                return Ok(ManifestLine::Eof);
            }
            return Ok(if oversized {
                ManifestLine::Oversized
            } else {
                ManifestLine::Text(line)
            });
        }
        read_any = true;
        if let Some(position) = available.iter().position(|&byte| byte == b'\n') {
            let content = &available[..position];
            if line.len().saturating_add(content.len()) > limit {
                oversized = true;
                line.clear();
            } else if !oversized {
                line.extend_from_slice(content);
            }
            reader.consume(position + 1);
            return Ok(if oversized {
                ManifestLine::Oversized
            } else {
                ManifestLine::Text(line)
            });
        }
        let length = available.len();
        if line.len().saturating_add(length) > limit {
            oversized = true;
            line.clear();
        } else if !oversized {
            line.extend_from_slice(available);
        }
        reader.consume(length);
    }
}

/// Runs one request for the persistent evidence helper and returns the JSON envelope sent back
/// to Swift. A malformed request or command error becomes `ok: false`; the helper stays alive.
fn manifest_serve_response(line: &str) -> serde_json::Value {
    let request: ManifestServeRequest = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => {
            return serde_json::json!({
                "ok": false,
                "error": format!("invalid evidence helper request: {error}"),
            })
        }
    };
    match manifest_command(&request.command, request.payload) {
        Ok(result) => serde_json::json!({"ok": true, "result": result}),
        Err(error) => serde_json::json!({"ok": false, "error": error}),
    }
}

fn write_manifest_response(output: &mut impl Write, response: &serde_json::Value) -> bool {
    let text = match serde_json::to_string(response) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the evidence helper response: {error}");
            return false;
        }
    };
    if writeln!(output, "{text}")
        .and_then(|()| output.flush())
        .is_err()
    {
        eprintln!("elvora-backend: cannot write the evidence helper response");
        return false;
    }
    true
}

/// Serves manifest, prebuild and frame evidence requests as newline-delimited JSON. The process exits
/// when Swift closes the pipe, so it does not outlive the app or test run.
fn manifest_serve() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut output = BufWriter::new(stdout.lock());
    let mut reader = stdin.lock();
    loop {
        let line = match read_bounded_line(&mut reader, MAX_MANIFEST_REQUEST_BYTES) {
            Ok(line) => line,
            Err(error) => {
                eprintln!("elvora-backend: cannot read the evidence helper request: {error}");
                return ExitCode::FAILURE;
            }
        };
        let bytes = match line {
            ManifestLine::Eof => break,
            ManifestLine::Oversized => {
                let response = serde_json::json!({
                    "ok": false,
                    "error": "evidence helper request is too large",
                });
                if !write_manifest_response(&mut output, &response) {
                    return ExitCode::FAILURE;
                }
                continue;
            }
            ManifestLine::Text(bytes) => bytes,
        };
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(_) => {
                let response = serde_json::json!({
                    "ok": false,
                    "error": "evidence helper request is not UTF-8",
                });
                if !write_manifest_response(&mut output, &response) {
                    return ExitCode::FAILURE;
                }
                continue;
            }
        };
        if text.trim().is_empty() {
            continue;
        }
        let response = manifest_serve_response(text);
        if !write_manifest_response(&mut output, &response) {
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let at = |index: usize| PathBuf::from(&arguments[index]);
    match arguments.as_slice() {
        [command, input, output] if command == "unwrap-self" => {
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
        [command, input] if command == "check-self" => {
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
        [command, input] if command == "plan" => plan(&at(1), None),
        [command, input, icon] if command == "plan" => plan(&at(1), Some(&at(2))),
        [command, input, dest] if command == "unpack" => unpack(&at(1), &at(2)),
        [command, title, build, game, runtime, runtime_hash, host, driver, profile, executable]
            if command == "vx-cache-identity" =>
        {
            cache_identity(&[
                title,
                build,
                game,
                runtime,
                runtime_hash,
                host,
                driver,
                profile,
                executable,
            ])
        }
        [command, home, title, digest, short, reason, epoch]
            if command == "vx-cache-quarantine" =>
        {
            cache_quarantine(&[home, title, digest, short, reason, epoch])
        }
        [command] if command == "vx-manifest-build" => {
            manifest_once("vx-manifest-build", "manifest build")
        }
        [command] if command == "vx-manifest-verify" => {
            manifest_once("vx-manifest-verify", "manifest verify")
        }
        [command] if command == "vx-evidence-serve" => manifest_serve(),
        [command, cache, folder] if command == "vx-prebuild-backup" => {
            prebuild_backup(&[cache, folder])
        }
        [command, library] if command == "vx-prebuild-library-verify" => {
            prebuild_library_verify(&[library])
        }
        [command, index] if command == "vx-prebuild-index" => prebuild_index(&[index]),
        [command, done, bad, fingerprint] if command == "vx-warm-ledger" => {
            warm_ledger(&[done, bad, fingerprint])
        }
        [command, cache, driver, limit, mapped, fingerprint, initially_cancelled, log]
            if command == "vx-cache-report" =>
        {
            cache_report(&[
                cache,
                driver,
                limit,
                mapped,
                fingerprint,
                initially_cancelled,
                log,
            ])
        }
        [command, prefix, limit] if command == "vx-cache-report-prefix" => {
            cache_report_prefix(&[prefix, limit])
        }
        [command, log] if command == "vx-library-mapped" => library_mapped(&[log]),
        [command, source] if command == "vx-prebuild-pack-root" => prebuild_pack_root(&[source]),
        [command, log] if command == "vx-prebuild-parse" => prebuild_parse(&[log]),
        [command, rest @ ..] if command == "vx-prebuild-marker" => prebuild_marker(rest),
        [command, rest @ ..] if command == "vx-frame-log" => frame_log_command(rest),
        [command, rest @ ..] if command == "vx-log-evidence" => log_evidence_command(rest),
        [command, rest @ ..] if command == "vx-run-signals" => run_signals_command(rest),
        [command] if command == "vx-prebuild-validate" => prebuild_validate(),
        [command] if command == "vx-warm-validate" => warm_validate(),
        [command, input] if command == "pak-list" => pak_list(&at(1)),
        [command, input, flag, value] if command == "pak-read" && flag == "--path" => {
            pak_read(&at(1), value, false)
        }
        [command, input, flag, value] if command == "pak-read" && flag == "--suffix" => {
            pak_read(&at(1), value, true)
        }
        [command, patches, eboot] if command == "apply-patches" => {
            match macho::apply(&at(1), &at(2)) {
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
        [command, patches, eboot] if command == "resolution-offsets" => {
            match macho::resolution_offsets(&at(1), &at(2)) {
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
        [command, patches, eboot, resolution] if command == "write-resolution" => {
            match macho::write_resolution(&at(1), &at(2), resolution) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    eprintln!("{message}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_build_line() -> String {
        serde_json::json!({
            "command": "vx-manifest-build",
            "payload": {
                "titleID": "PPSA01234",
                "build": "01.002.000",
                "identity": "identity",
                "mode": "optimised",
                "sourceRunToken": "run-token",
                "recordedAtMillis": 1_700_000_000_123i64,
                "keys": ["a".repeat(32), "b".repeat(32)],
                "limit": 2_000,
            }
        })
        .to_string()
    }

    #[test]
    fn manifest_helper_builds_and_verifies_through_the_envelope() {
        let response = manifest_serve_response(&manifest_build_line());
        assert_eq!(response["ok"].as_bool(), Some(true));
        let result = &response["result"];
        assert_eq!(
            result["fingerprint"].as_str(),
            Some("f23998774649daccb51a0c2a9c8f4e5afc8d56f7ef6612af7f4cadbca203f1a8")
        );
        assert_eq!(result["keys"].as_array().map(Vec::len), Some(2));
        assert_eq!(result["truncated"].as_bool(), Some(false));

        let verify = serde_json::json!({
            "command": "vx-manifest-verify",
            "payload": {
                "titleID": "PPSA01234",
                "build": "01.002.000",
                "identity": "identity",
                "mode": "optimised",
                "sourceRunToken": "run-token",
                "recordedAtMillis": 1_700_000_000_123i64,
                "keys": ["a".repeat(32), "b".repeat(32)],
                "truncated": false,
                "fingerprint": result["fingerprint"].as_str().unwrap(),
            }
        });
        let response = manifest_serve_response(&verify.to_string());
        assert_eq!(response["ok"].as_bool(), Some(true));
        assert_eq!(response["result"]["keysValid"].as_bool(), Some(true));
        assert_eq!(response["result"]["fingerprintValid"].as_bool(), Some(true));
    }

    #[test]
    fn manifest_helper_reports_bad_requests_without_panicking() {
        for line in [
            "not json".to_owned(),
            serde_json::json!({"command": "unknown", "payload": {}}).to_string(),
            serde_json::json!({"command": "vx-manifest-build", "payload": {}}).to_string(),
        ] {
            let response = manifest_serve_response(&line);
            assert_eq!(response["ok"].as_bool(), Some(false));
            assert!(response["error"]
                .as_str()
                .is_some_and(|error| !error.is_empty()));
        }
    }

    #[test]
    fn manifest_line_reader_bounds_requests_and_stays_aligned() {
        let mut input = io::BufReader::with_capacity(
            4,
            io::Cursor::new([vec![b'a'; 24], b"\n".to_vec(), b"ok\n".to_vec()].concat()),
        );
        assert!(matches!(
            read_bounded_line(&mut input, 8),
            Ok(ManifestLine::Oversized)
        ));
        let ManifestLine::Text(line) = read_bounded_line(&mut input, 8).unwrap() else {
            panic!("expected the line after the oversized request");
        };
        assert_eq!(line, b"ok");
        assert!(matches!(
            read_bounded_line(&mut input, 8),
            Ok(ManifestLine::Eof)
        ));

        let mut input = io::BufReader::with_capacity(2, io::Cursor::new(b"last".to_vec()));
        let ManifestLine::Text(line) = read_bounded_line(&mut input, 8).unwrap() else {
            panic!("expected the final line without a newline");
        };
        assert_eq!(line, b"last");
        assert!(matches!(
            read_bounded_line(&mut input, 8),
            Ok(ManifestLine::Eof)
        ));
    }
}
