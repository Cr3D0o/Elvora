//! Shared stdin, JSON and exit helpers for the JSON-stdin vortex commands.

use std::io::{self, Read as _};
use std::process::ExitCode;

pub(crate) const MAX_VORTEX_JSON_BYTES: usize = 16 << 20;

/// Reads stdin as UTF-8 text with a hard byte cap. `label` completes both error messages, for
/// example "prebuild index request" or "frame log text".
pub(crate) fn read_bounded_stdin(label: &str, limit: usize) -> Result<String, ExitCode> {
    let mut input = String::new();
    if let Err(error) = io::stdin()
        .take((limit + 1) as u64)
        .read_to_string(&mut input)
    {
        eprintln!("elvora-backend: cannot read the {label}: {error}");
        return Err(ExitCode::FAILURE);
    }
    if input.len() > limit {
        eprintln!("elvora-backend: the {label} is too large");
        return Err(ExitCode::FAILURE);
    }
    Ok(input)
}

pub(crate) fn read_vortex_request(describe: &str) -> Result<serde_json::Value, ExitCode> {
    let label = format!("{describe} request");
    let input = read_bounded_stdin(&label, MAX_VORTEX_JSON_BYTES)?;
    serde_json::from_str(&input).map_err(|error| {
        eprintln!("elvora-backend: invalid {label}: {error}");
        ExitCode::FAILURE
    })
}

pub(crate) fn parse_vortex_request<T: serde::de::DeserializeOwned>(
    value: &serde_json::Value,
    describe: &str,
) -> Result<T, ExitCode> {
    serde_json::from_value(value.clone()).map_err(|error| {
        eprintln!("elvora-backend: invalid {describe} request: {error}");
        ExitCode::FAILURE
    })
}

pub(crate) fn print_vortex_json(value: &serde_json::Value) -> ExitCode {
    match serde_json::to_string(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the response: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn print_vortex_json_exit(value: &serde_json::Value, code: u8) -> ExitCode {
    match serde_json::to_string(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::from(code)
        }
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the error: {error}");
            ExitCode::FAILURE
        }
    }
}
