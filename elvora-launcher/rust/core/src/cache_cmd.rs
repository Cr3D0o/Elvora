//! Cache identity, quarantine, report, layout and state command handlers.

use crate::archive;
use crate::common::{
    parse_vortex_request, print_vortex_json, print_vortex_json_exit, read_vortex_request,
};
use elvora_vortex::cache::{self, CacheIdentityError, CacheIdentityRequest, QuarantineError};
use elvora_vortex::report;
use std::path::Path;
use std::process::ExitCode;

pub(crate) fn cache_identity(arguments: &[&str]) -> ExitCode {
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

fn parse_limit(value: &str) -> Result<usize, String> {
    let parsed: i64 = value
        .parse()
        .map_err(|_| format!("invalid cache report limit: {value}"))?;
    Ok(usize::try_from(parsed.max(0)).unwrap_or(usize::MAX))
}

pub(crate) fn cache_report(arguments: &[&str]) -> ExitCode {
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

pub(crate) fn cache_report_prefix(arguments: &[&str]) -> ExitCode {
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

pub(crate) fn library_mapped(arguments: &[&str]) -> ExitCode {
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

pub(crate) fn cache_quarantine(arguments: &[&str]) -> ExitCode {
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

fn cache_identity_error_value(error: &CacheIdentityError) -> serde_json::Value {
    match error {
        CacheIdentityError::MissingTitle => serde_json::json!({"error": "missingTitle"}),
        CacheIdentityError::Unreadable(path) => {
            serde_json::json!({"error": "unreadable", "path": path.to_string_lossy()})
        }
        CacheIdentityError::NotAFile(path) => {
            serde_json::json!({"error": "notAFile", "path": path.to_string_lossy()})
        }
    }
}

pub(crate) fn vx_cache_layout_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        home: String,
        #[serde(rename = "titleID")]
        title_id: String,
        identity: cache::CacheIdentity,
        #[serde(default, rename = "driverCacheURL")]
        driver_cache_url: Option<String>,
    }
    let value = match read_vortex_request("cache layout") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "cache layout") {
        Ok(request) => request,
        Err(code) => return code,
    };
    let layout = cache::cache_layout(
        Path::new(&request.home),
        &request.title_id,
        &request.identity,
        request.driver_cache_url.as_deref(),
    );
    match serde_json::to_value(&layout) {
        Ok(value) => print_vortex_json(&value),
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the cache layout: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn vx_cache_state_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        #[serde(default, rename = "titleID")]
        title_id: Option<String>,
        #[serde(default)]
        build: Option<String>,
        source: String,
        runtime: String,
        #[serde(default)]
        runtime_hash: Option<String>,
        host: String,
        #[serde(default, rename = "d3dMetalVersion")]
        d3d_metal_version: Option<String>,
        profile: String,
        #[serde(default)]
        executable_name: Option<String>,
        home: String,
        #[serde(default, rename = "driverCacheURL")]
        driver_cache_url: Option<String>,
    }
    let value = match read_vortex_request("cache state") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "cache state") {
        Ok(request) => request,
        Err(code) => return code,
    };
    match cache::cache_state(
        request.title_id.as_deref(),
        request.build.as_deref(),
        Path::new(&request.source),
        Path::new(&request.runtime),
        request.runtime_hash.as_deref(),
        &request.host,
        request.d3d_metal_version.as_deref(),
        Path::new(&request.profile),
        request.executable_name.as_deref(),
        Path::new(&request.home),
        request.driver_cache_url.as_deref(),
    ) {
        Ok(state) => match serde_json::to_value(&state) {
            Ok(value) => print_vortex_json(&value),
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the cache state: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => print_vortex_json_exit(&cache_identity_error_value(&error), 4),
    }
}
