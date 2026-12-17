//! Frame-log and runtime-log command handlers.

use crate::common::read_bounded_stdin;
use elvora_vortex::frame_log::{self, FrameLogError};
use elvora_vortex::runtime_log;
use std::process::ExitCode;

const MAX_FRAME_LOG_TEXT_BYTES: usize = 256 << 20;

fn read_frame_log_text() -> Result<String, ExitCode> {
    read_bounded_stdin("frame log text", MAX_FRAME_LOG_TEXT_BYTES)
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

pub(crate) fn frame_log_command(arguments: &[String]) -> ExitCode {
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
    read_bounded_stdin("runtime log text", MAX_RUNTIME_LOG_TEXT_BYTES)
}

pub(crate) fn log_evidence_command(arguments: &[String]) -> ExitCode {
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

pub(crate) fn run_signals_command(arguments: &[String]) -> ExitCode {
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
