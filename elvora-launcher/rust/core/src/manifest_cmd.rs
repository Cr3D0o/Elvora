//! Manifest, frame-summarize and play-status helper commands, including the persistent helper.

use elvora_vortex::frame_log::{self, FrameSample};
use elvora_vortex::manifest::{self, ManifestBuildRequest, ManifestVerifyRequest};
use elvora_vortex::runtime_log;
use std::io::{self, BufRead, BufWriter, Read as _, Write};
use std::process::ExitCode;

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
pub(crate) fn manifest_once(command: &str, describe: &str) -> ExitCode {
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
pub(crate) fn manifest_serve() -> ExitCode {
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
