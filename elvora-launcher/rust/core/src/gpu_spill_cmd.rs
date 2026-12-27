//! `gpu-spill` command: status, in-Elvora self-test and benchmark for the external
//! GPU memory spill system on the Samsung T7.

use crate::common::{parse_vortex_request, print_vortex_json, read_vortex_request};
use arcane_platform::spill::{self, DeviceFacts, SpillConfig};
use std::process::ExitCode;
use std::time::Duration;

fn default_action() -> String {
    "status".to_owned()
}

pub(crate) fn gpu_spill_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    struct Request {
        #[serde(default = "default_action")]
        action: String,
    }
    let value = match read_vortex_request("gpu spill") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "gpu spill") {
        Ok(request) => request,
        Err(code) => return code,
    };
    match request.action.as_str() {
        "status" => status(),
        "self-test" => self_test(),
        "benchmark" => benchmark(),
        other => {
            eprintln!("elvora-backend: unknown gpu-spill action {other} (status, self-test, benchmark)");
            ExitCode::FAILURE
        }
    }
}

/// Facts about the Mac's Metal device, when Metal is available on this host.
fn device_facts() -> (DeviceFacts, bool) {
    let physical = spill::system_memory().total_bytes;
    #[cfg(target_os = "macos")]
    {
        match arcane_platform::spill_metal::device_facts() {
            Some((name, unified_memory, recommended_working_set)) => (
                DeviceFacts {
                    name,
                    unified_memory,
                    physical_memory_bytes: physical,
                    recommended_working_set_bytes: recommended_working_set,
                },
                true,
            ),
            None => (fallback_facts(physical), false),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        (fallback_facts(physical), false)
    }
}

fn fallback_facts(physical: u64) -> DeviceFacts {
    DeviceFacts {
        name: "Metal unavailable".to_owned(),
        unified_memory: false,
        physical_memory_bytes: physical,
        recommended_working_set_bytes: 0,
    }
}

fn status() -> ExitCode {
    let (device, have_metal) = device_facts();
    let config = SpillConfig::detect(
        if have_metal { device.recommended_working_set_bytes } else { 0 },
        device.physical_memory_bytes,
    );
    // A live Elvora engine session writes its snapshot to the status file; show that
    // when it is fresh and the process is alive. Otherwise report the real, read-only
    // view: kernel memory, T7 probe and the index in the spill file.
    if let Some(file) = spill::read_live_status_file(&config.status_path, Duration::from_secs(600)) {
        return match serde_json::to_value(&file) {
            Ok(value) => print_vortex_json(&value),
            Err(error) => {
                eprintln!("elvora-backend: cannot encode gpu spill status: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let mut status_value = match serde_json::to_value(spill::idle_status(device, &config)) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("elvora-backend: cannot encode gpu spill status: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(object) = status_value.as_object_mut() {
        object.insert("liveSession".to_owned(), serde_json::Value::Bool(false));
        object.insert("sessionUpdatedAt".to_owned(), serde_json::Value::Null);
    }
    print_vortex_json(&status_value)
}

fn self_test() -> ExitCode {
    #[cfg(target_os = "macos")]
    {
        match arcane_platform::spill_metal::self_test() {
            Ok(report) => match serde_json::to_value(&report) {
                Ok(value) => print_vortex_json(&value),
                Err(error) => {
                    eprintln!("elvora-backend: cannot encode the spill self-test report: {error}");
                    ExitCode::FAILURE
                }
            },
            Err(error) => {
                eprintln!("elvora-backend: gpu spill self-test failed to run: {error}");
                ExitCode::FAILURE
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("elvora-backend: the GPU spill self-test needs Metal on macOS");
        ExitCode::FAILURE
    }
}

fn benchmark() -> ExitCode {
    #[cfg(target_os = "macos")]
    {
        match arcane_platform::spill_metal::benchmark() {
            Ok(report) => match serde_json::to_value(&report) {
                Ok(value) => print_vortex_json(&value),
                Err(error) => {
                    eprintln!("elvora-backend: cannot encode the spill benchmark report: {error}");
                    ExitCode::FAILURE
                }
            },
            Err(error) => {
                eprintln!("elvora-backend: gpu spill benchmark failed: {error}");
                ExitCode::FAILURE
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("elvora-backend: the GPU spill benchmark needs Metal on macOS");
        ExitCode::FAILURE
    }
}
