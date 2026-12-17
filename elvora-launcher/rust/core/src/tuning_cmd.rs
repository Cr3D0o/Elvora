//! Tuning policy, resolution governor, GPU ladder and warm-policy command handlers.

use crate::common::{parse_vortex_request, print_vortex_json, read_vortex_request};
use elvora_vortex::launch;
use elvora_vortex::tuning;
use std::process::ExitCode;

pub(crate) fn vx_tuning_automatic_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        #[serde(rename = "memoryGB")]
        memory_gb: i64,
        #[serde(default)]
        state: launch::TuningStateRequest,
        #[serde(default)]
        low_detail: bool,
        #[serde(default)]
        lever: Option<String>,
    }
    let value = match read_vortex_request("tuning automatic") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "tuning automatic") {
        Ok(request) => request,
        Err(code) => return code,
    };
    let tuning = launch::automatic_tuning(
        request.memory_gb,
        &request.state,
        request.low_detail,
        request.lever.as_deref(),
    );
    match serde_json::to_value(tuning) {
        Ok(value) => print_vortex_json(&value),
        Err(error) => {
            eprintln!("elvora-backend: cannot encode automatic tuning: {error}");
            ExitCode::FAILURE
        }
    }
}

fn print_policy_state(state: &tuning::PolicyState) -> ExitCode {
    match serde_json::to_value(state) {
        Ok(value) => print_vortex_json(&value),
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the tuning state: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn vx_resolution_governor_command() -> ExitCode {
    let value = match read_vortex_request("resolution governor") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::GovernorRequest = match parse_vortex_request(&value, "resolution governor")
    {
        Ok(request) => request,
        Err(code) => return code,
    };
    print_vortex_json(&tuning::governor_value(&request))
}

pub(crate) fn vx_gpu_budget_ladder_command() -> ExitCode {
    let value = match read_vortex_request("GPU budget ladder") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::LadderRequest = match parse_vortex_request(&value, "GPU budget ladder") {
        Ok(request) => request,
        Err(code) => return code,
    };
    match tuning::ladder_value(&request) {
        Ok(value) => print_vortex_json(&value),
        Err(message) => {
            eprintln!("elvora-backend: {message}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn vx_tuning_record_run_command() -> ExitCode {
    let value = match read_vortex_request("tuning record run") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::RecordRunRequest = match parse_vortex_request(&value, "tuning record run")
    {
        Ok(request) => request,
        Err(code) => return code,
    };
    let mut state = request.state.clone();
    tuning::record_run_state(
        &mut state,
        request.clean,
        request.out_of_memory,
        request.stopped_queue,
        request.ladder_enabled,
    );
    print_policy_state(&state)
}

pub(crate) fn vx_tuning_record_pressure_command() -> ExitCode {
    let value = match read_vortex_request("tuning record pressure") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::StateRequest = match parse_vortex_request(&value, "tuning record pressure")
    {
        Ok(request) => request,
        Err(code) => return code,
    };
    let mut state = request.state.clone();
    tuning::record_pressure_state(&mut state);
    print_policy_state(&state)
}

pub(crate) fn vx_tuning_settle_resolution_command() -> ExitCode {
    let value = match read_vortex_request("tuning settle resolution") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::SettleResolutionRequest =
        match parse_vortex_request(&value, "tuning settle resolution") {
            Ok(request) => request,
            Err(code) => return code,
        };
    let mut state = request.state.clone();
    tuning::settle_resolution_state(&mut state, request.p50_ms);
    print_policy_state(&state)
}

pub(crate) fn vx_tuning_record_report_command() -> ExitCode {
    let value = match read_vortex_request("tuning record report") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::RecordReportRequest =
        match parse_vortex_request(&value, "tuning record report") {
            Ok(request) => request,
            Err(code) => return code,
        };
    let response = tuning::record_report(&request);
    match serde_json::to_value(&response) {
        Ok(value) => print_vortex_json(&value),
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the tuning report: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn vx_warm_limit_command() -> ExitCode {
    let value = match read_vortex_request("warm limit") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::WarmLimitRequest = match parse_vortex_request(&value, "warm limit") {
        Ok(request) => request,
        Err(code) => return code,
    };
    print_vortex_json(&serde_json::json!({"limit": tuning::warm_limit(request.key_count)}))
}

pub(crate) fn vx_warm_workers_command() -> ExitCode {
    let value = match read_vortex_request("warm workers") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::WarmWorkersRequest = match parse_vortex_request(&value, "warm workers") {
        Ok(request) => request,
        Err(code) => return code,
    };
    print_vortex_json(&serde_json::json!({"workers": tuning::warm_workers(&request)}))
}

pub(crate) fn vx_warm_memory_limit_command() -> ExitCode {
    let value = match read_vortex_request("warm memory limit") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::WarmMemoryLimitRequest =
        match parse_vortex_request(&value, "warm memory limit") {
            Ok(request) => request,
            Err(code) => return code,
        };
    print_vortex_json(&serde_json::json!({
        "limit": tuning::warm_memory_limit(&request)
    }))
}

pub(crate) fn vx_warm_validate_selection_command() -> ExitCode {
    let value = match read_vortex_request("warm validate selection") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: tuning::WarmValidateRequest =
        match parse_vortex_request(&value, "warm validate selection") {
            Ok(request) => request,
            Err(code) => return code,
        };
    print_vortex_json(&tuning::warm_validate_selection(&request))
}

pub(crate) fn vx_tuning_environment_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    struct Request {
        tuning: launch::Tuning,
    }
    let value = match read_vortex_request("tuning environment") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "tuning environment") {
        Ok(request) => request,
        Err(code) => return code,
    };
    let environment = request.tuning.environment();
    print_vortex_json(&serde_json::json!(environment))
}
