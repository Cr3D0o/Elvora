//! Launch environment, planning, policy and storage command handlers.

use crate::common::{
    parse_vortex_request, print_vortex_json, print_vortex_json_exit, read_vortex_request,
};
use elvora_vortex::cache::CacheIdentityError;
use elvora_vortex::launch;
use std::path::Path;
use std::process::ExitCode;

pub(crate) fn vx_environment_validate_command() -> ExitCode {
    let value = match read_vortex_request("environment validate") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::EnvironmentValidateRequest =
        match parse_vortex_request(&value, "environment validate") {
            Ok(request) => request,
            Err(code) => return code,
        };
    match launch::validate_environment(
        &request.cache_windows_path,
        Path::new(&request.cache_url),
        &request.environment,
    ) {
        Ok(()) => print_vortex_json(&serde_json::json!({})),
        Err(error) => print_vortex_json_exit(
            &serde_json::json!({"error": "dataInsideCache", "path": error.raw_path}),
            4,
        ),
    }
}

pub(crate) fn vx_wide_list_count_command() -> ExitCode {
    let value = match read_vortex_request("wide list count") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::WideListCountRequest =
        match parse_vortex_request(&value, "wide list count") {
            Ok(request) => request,
            Err(code) => return code,
        };
    let count = launch::wide_list_count(Path::new(&request.cache));
    print_vortex_json(&serde_json::json!({"count": count}))
}

pub(crate) fn vx_wide_lists_migrate_command() -> ExitCode {
    let value = match read_vortex_request("wide lists migrate") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::MigrateRequest = match parse_vortex_request(&value, "wide lists migrate") {
        Ok(request) => request,
        Err(code) => return code,
    };
    let copied = launch::migrate_wide_lists(Path::new(&request.prefix), Path::new(&request.cache));
    print_vortex_json(&serde_json::json!({"copied": copied}))
}

pub(crate) fn vx_pipeline_history_migrate_command() -> ExitCode {
    let value = match read_vortex_request("pipeline history migrate") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::MigrateRequest =
        match parse_vortex_request(&value, "pipeline history migrate") {
            Ok(request) => request,
            Err(code) => return code,
        };
    let added =
        launch::migrate_pipeline_history(Path::new(&request.prefix), Path::new(&request.cache));
    print_vortex_json(&serde_json::json!({"added": added}))
}

pub(crate) fn vx_title_policy_command() -> ExitCode {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        #[serde(default, rename = "titleID")]
        title_id: Option<String>,
        memory: u64,
    }
    let value = match read_vortex_request("title policy") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: Request = match parse_vortex_request(&value, "title policy") {
        Ok(request) => request,
        Err(code) => return code,
    };
    print_vortex_json(&serde_json::json!({
        "selectsOnlyPlayer": launch::selects_only_player(request.title_id.as_deref()),
        "defaultPerformanceMode": launch::default_performance_mode(request.title_id.as_deref(), request.memory),
        "memoryWarning": launch::memory_warning(request.title_id.as_deref(), request.memory),
    }))
}

pub(crate) fn vx_setup_script_command() -> ExitCode {
    let value = match read_vortex_request("setup script") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::SetupScriptRequest = match parse_vortex_request(&value, "setup script") {
        Ok(request) => request,
        Err(code) => return code,
    };
    print_vortex_json(&launch::setup_script(&request))
}

pub(crate) fn vx_readiness_command() -> ExitCode {
    let value = match read_vortex_request("readiness") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::ReadinessRequest = match parse_vortex_request(&value, "readiness") {
        Ok(request) => request,
        Err(code) => return code,
    };
    print_vortex_json(&launch::readiness(&request))
}

pub(crate) fn vx_launch_plan_command() -> ExitCode {
    let value = match read_vortex_request("launch plan") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::LaunchPlanRequest = match parse_vortex_request(&value, "launch plan") {
        Ok(request) => request,
        Err(code) => return code,
    };
    match launch::launch_plan(&request) {
        Ok(plan) => print_vortex_json(&plan),
        Err(launch::LaunchPlanError::Failure { title, message }) => print_vortex_json_exit(
            &serde_json::json!({"error": "failure", "title": title, "message": message}),
            4,
        ),
        Err(launch::LaunchPlanError::CacheIdentity(error)) => {
            let value = match error {
                CacheIdentityError::MissingTitle => {
                    serde_json::json!({"error": "cacheIdentity", "kind": "missingTitle"})
                }
                CacheIdentityError::Unreadable(path) => serde_json::json!({
                    "error": "cacheIdentity",
                    "kind": "unreadable",
                    "path": path.to_string_lossy(),
                }),
                CacheIdentityError::NotAFile(path) => serde_json::json!({
                    "error": "cacheIdentity",
                    "kind": "notAFile",
                    "path": path.to_string_lossy(),
                }),
            };
            print_vortex_json_exit(&value, 4)
        }
    }
}

pub(crate) fn vx_pipeline_ahead_decide_command() -> ExitCode {
    let value = match read_vortex_request("pipeline ahead decide") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::PipelineAheadDecideRequest =
        match parse_vortex_request(&value, "pipeline ahead decide") {
            Ok(request) => request,
            Err(code) => return code,
        };
    print_vortex_json(&launch::pipeline_ahead_decide(&request))
}

pub(crate) fn vx_storage_report_command() -> ExitCode {
    let value = match read_vortex_request("storage report") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::StorageReportRequest = match parse_vortex_request(&value, "storage report")
    {
        Ok(request) => request,
        Err(code) => return code,
    };
    match serde_json::to_value(launch::storage_report(
        Path::new(&request.dump),
        Path::new(&request.cache),
    )) {
        Ok(value) => print_vortex_json(&value),
        Err(error) => {
            eprintln!("elvora-backend: cannot encode the storage report: {error}");
            ExitCode::FAILURE
        }
    }
}
