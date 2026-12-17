//! Runtime manifest inspection and environment commands.

use crate::common::{parse_vortex_request, print_vortex_json, read_vortex_request};
use elvora_vortex::runtime;
use std::path::Path;
use std::process::ExitCode;

pub(crate) fn vx_runtime_recorded_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    struct Request {
        root: String,
    }
    let value = match read_vortex_request("runtime recorded") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "runtime recorded") {
        Ok(request) => request,
        Err(code) => return code,
    };
    let manifest = runtime::recorded_manifest(Path::new(&request.root));
    print_vortex_json(&serde_json::json!({"manifest": manifest}))
}

pub(crate) fn vx_runtime_environment_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        target_dir: String,
    }
    let value = match read_vortex_request("runtime environment") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "runtime environment") {
        Ok(request) => request,
        Err(code) => return code,
    };
    let environment = runtime::environment_for_target(Path::new(&request.target_dir));
    print_vortex_json(&serde_json::json!({ "environment": environment }))
}

pub(crate) fn vx_runtime_inspect_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        root: String,
        #[serde(default)]
        expected_host: Option<String>,
        #[serde(default)]
        expected_diagnostics: bool,
    }
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Response {
        status: &'static str,
        reason: Option<String>,
        manifest: Option<runtime::RuntimeManifest>,
        manifest_path: Option<String>,
        target_dir: Option<String>,
        executable: Option<String>,
        environment: std::collections::HashMap<String, String>,
        detail: String,
        #[serde(rename = "verifiedExecutableSHA256")]
        verified_executable_sha256: Option<String>,
    }
    let value = match read_vortex_request("runtime inspect") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "runtime inspect") {
        Ok(request) => request,
        Err(code) => return code,
    };
    let status = runtime::inspect(
        Path::new(&request.root),
        request.expected_host.as_deref(),
        request.expected_diagnostics,
    );
    let response = match &status {
        runtime::RuntimeStatus::Missing => Response {
            status: "missing",
            reason: None,
            manifest: None,
            manifest_path: None,
            target_dir: None,
            executable: None,
            environment: std::collections::HashMap::new(),
            detail: status.detail(),
            verified_executable_sha256: None,
        },
        runtime::RuntimeStatus::Ready(info) => Response {
            status: "ready",
            reason: None,
            manifest: Some(info.manifest.clone()),
            manifest_path: Some(info.manifest_url.to_string_lossy().into_owned()),
            target_dir: Some(info.target_dir.to_string_lossy().into_owned()),
            executable: Some(info.executable.to_string_lossy().into_owned()),
            environment: status.environment(),
            detail: status.detail(),
            verified_executable_sha256: status.verified_executable_sha256(),
        },
        runtime::RuntimeStatus::Stale(reason) => Response {
            status: "stale",
            reason: Some(reason.clone()),
            manifest: None,
            manifest_path: None,
            target_dir: None,
            executable: None,
            environment: std::collections::HashMap::new(),
            detail: status.detail(),
            verified_executable_sha256: None,
        },
        runtime::RuntimeStatus::Invalid(reason) => Response {
            status: "invalid",
            reason: Some(reason.clone()),
            manifest: None,
            manifest_path: None,
            target_dir: None,
            executable: None,
            environment: std::collections::HashMap::new(),
            detail: status.detail(),
            verified_executable_sha256: None,
        },
    };
    match serde_json::to_value(&response) {
        Ok(value) => print_vortex_json(&value),
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the runtime status: {error}");
            ExitCode::FAILURE
        }
    }
}
