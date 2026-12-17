//! Prebuild and warm validation, marker, backup and result-store command handlers.

use crate::common::{
    parse_vortex_request, print_vortex_json, print_vortex_json_exit, read_bounded_stdin,
    read_vortex_request,
};
use elvora_vortex::evidence;
use elvora_vortex::prebuild::{
    self, BackupError, ValidateError, ValidateRequest, WarmValidateError,
};
use elvora_vortex::prebuild_log;
use elvora_vortex::prebuild_store::{self, PrebuildResult, StoreError};
use std::path::Path;
use std::process::ExitCode;

pub(crate) fn prebuild_backup(arguments: &[&str]) -> ExitCode {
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

pub(crate) fn prebuild_index(arguments: &[&str]) -> ExitCode {
    let input = match read_bounded_stdin("prebuild index request", MAX_PREBUILD_INDEX_REQUEST_BYTES)
    {
        Ok(input) => input,
        Err(code) => return code,
    };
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

pub(crate) fn warm_ledger(arguments: &[&str]) -> ExitCode {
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

pub(crate) fn prebuild_marker(arguments: &[String]) -> ExitCode {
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

pub(crate) fn prebuild_parse(arguments: &[&str]) -> ExitCode {
    let parsed = if arguments[0].is_empty() {
        let input = match read_bounded_stdin("prebuild text", MAX_PREBUILD_PARSE_TEXT_BYTES) {
            Ok(input) => input,
            Err(code) => return code,
        };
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

pub(crate) fn prebuild_pack_root(arguments: &[&str]) -> ExitCode {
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
    let input = read_bounded_stdin("validation request", MAX_PREBUILD_VALIDATE_REQUEST_BYTES)?;
    serde_json::from_str(&input).map_err(|error| {
        eprintln!("elvora-backend: invalid validation request: {error}");
        ExitCode::FAILURE
    })
}

pub(crate) fn prebuild_validate() -> ExitCode {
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

pub(crate) fn warm_validate() -> ExitCode {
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

pub(crate) fn prebuild_library_verify(arguments: &[&str]) -> ExitCode {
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

fn prebuild_store_error_value(error: &StoreError) -> Option<serde_json::Value> {
    match error {
        StoreError::Unreadable(path) => {
            Some(serde_json::json!({"error": "unreadable", "path": path}))
        }
        StoreError::Corrupt(path) => Some(serde_json::json!({"error": "corrupt", "path": path})),
        StoreError::UnsupportedVersion(version) => {
            Some(serde_json::json!({"error": "unsupportedVersion", "version": version}))
        }
        StoreError::Io(_) => None,
    }
}

fn print_prebuild_store(result: Result<prebuild_store::PrebuildRecords, StoreError>) -> ExitCode {
    match result {
        Ok(records) => match serde_json::to_value(&records) {
            Ok(value) => print_vortex_json(&value),
            Err(error) => {
                eprintln!("elvora-backend: cannot encode the prebuild store: {error}");
                ExitCode::FAILURE
            }
        },
        Err(StoreError::Io(message)) => {
            eprintln!("elvora-backend: {message}");
            ExitCode::FAILURE
        }
        Err(error) => match prebuild_store_error_value(&error) {
            Some(value) => print_vortex_json_exit(&value, 4),
            None => {
                eprintln!("elvora-backend: unexpected prebuild store error");
                ExitCode::FAILURE
            }
        },
    }
}

pub(crate) fn prebuild_status_command() -> ExitCode {
    let value = match read_vortex_request("prebuild status") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let result: PrebuildResult = match parse_vortex_request(&value, "prebuild status") {
        Ok(result) => result,
        Err(code) => return code,
    };
    match serde_json::to_value(prebuild_store::classify(&result)) {
        Ok(value) => print_vortex_json(&value),
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the prebuild status: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn prebuild_store_load_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    struct Request {
        folder: String,
    }
    let value = match read_vortex_request("prebuild store load") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "prebuild store load") {
        Ok(request) => request,
        Err(code) => return code,
    };
    print_prebuild_store(prebuild_store::load(Path::new(&request.folder)))
}

pub(crate) fn prebuild_store_record_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    struct Request {
        folder: String,
        result: PrebuildResult,
    }
    let value = match read_vortex_request("prebuild store record") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "prebuild store record") {
        Ok(request) => request,
        Err(code) => return code,
    };
    print_prebuild_store(prebuild_store::record(
        Path::new(&request.folder),
        request.result,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_errors_map_to_structured_exit_four_values() {
        assert_eq!(
            prebuild_store_error_value(&StoreError::Unreadable("/tmp/a".into())),
            Some(serde_json::json!({"error": "unreadable", "path": "/tmp/a"}))
        );
        assert_eq!(
            prebuild_store_error_value(&StoreError::Corrupt("/tmp/b".into())),
            Some(serde_json::json!({"error": "corrupt", "path": "/tmp/b"}))
        );
        assert_eq!(
            prebuild_store_error_value(&StoreError::UnsupportedVersion(7)),
            Some(serde_json::json!({"error": "unsupportedVersion", "version": 7}))
        );
        assert_eq!(
            prebuild_store_error_value(&StoreError::Io("disk full".into())),
            None
        );
    }
}
