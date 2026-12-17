//! Evidence comparison, A/B evaluation, write and archive command handlers.

use crate::common::{parse_vortex_request, print_vortex_json, read_vortex_request};
use elvora_vortex::ab;
use elvora_vortex::archive as evidence_archive;
use elvora_vortex::compare;
use elvora_vortex::launch;
use std::path::Path;
use std::process::ExitCode;

pub(crate) fn vx_evidence_versions_command() -> ExitCode {
    let value = match read_vortex_request("evidence versions") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let request: launch::EvidenceVersionsRequest =
        match parse_vortex_request(&value, "evidence versions") {
            Ok(request) => request,
            Err(code) => return code,
        };
    print_vortex_json(&launch::evidence_versions(&request))
}

fn evidence_runs(
    value: &serde_json::Value,
    key: &str,
    describe: &str,
) -> Result<Vec<serde_json::Value>, ExitCode> {
    value
        .get(key)
        .and_then(serde_json::Value::as_array)
        .cloned()
        .ok_or_else(|| {
            eprintln!("elvora-backend: invalid {describe} request: missing {key} array");
            ExitCode::FAILURE
        })
}

pub(crate) fn vx_evidence_compare_command() -> ExitCode {
    let value = match read_vortex_request("evidence compare") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let Some(before) = value.get("before") else {
        eprintln!("elvora-backend: invalid evidence compare request: missing before");
        return ExitCode::FAILURE;
    };
    let Some(after) = value.get("after") else {
        eprintln!("elvora-backend: invalid evidence compare request: missing after");
        return ExitCode::FAILURE;
    };
    print_vortex_json(&compare::compare(before, after))
}

pub(crate) fn vx_evidence_latest_pair_command() -> ExitCode {
    let value = match read_vortex_request("evidence latest pair") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let runs = match evidence_runs(&value, "runs", "evidence latest pair") {
        Ok(runs) => runs,
        Err(code) => return code,
    };
    let title_id = value.get("titleID").and_then(serde_json::Value::as_str);
    let result = compare::latest_pair(&runs, title_id).unwrap_or(serde_json::Value::Null);
    print_vortex_json(&result)
}

pub(crate) fn vx_ab_evaluate_command() -> ExitCode {
    let value = match read_vortex_request("ab evaluate") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let runs = match evidence_runs(&value, "runs", "ab evaluate") {
        Ok(runs) => runs,
        Err(code) => return code,
    };
    let title_id = value.get("titleID").and_then(serde_json::Value::as_str);
    print_vortex_json(&ab::evaluate(&runs, title_id))
}

pub(crate) fn vx_ab_bootstrap_command() -> ExitCode {
    let value = match read_vortex_request("ab bootstrap") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let numbers = |key: &str| -> Result<Vec<f64>, ExitCode> {
        let array = value
            .get(key)
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| {
                eprintln!("elvora-backend: invalid ab bootstrap request: missing {key} array");
                ExitCode::FAILURE
            })?;
        let mut parsed = Vec::with_capacity(array.len());
        for entry in array {
            let number = entry.as_f64().ok_or_else(|| {
                eprintln!("elvora-backend: invalid ab bootstrap request: non-numeric {key} value");
                ExitCode::FAILURE
            })?;
            parsed.push(number);
        }
        Ok(parsed)
    };
    let baseline = match numbers("baseline") {
        Ok(values) => values,
        Err(code) => return code,
    };
    let candidate = match numbers("candidate") {
        Ok(values) => values,
        Err(code) => return code,
    };
    let (low, high) = ab::bootstrap_interval(&baseline, &candidate);
    print_vortex_json(&serde_json::json!({"low": low, "high": high}))
}

pub(crate) fn vx_single_lever_evaluate_command() -> ExitCode {
    let value = match read_vortex_request("single-lever evaluate") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let baseline = match evidence_runs(&value, "baseline", "single-lever evaluate") {
        Ok(runs) => runs,
        Err(code) => return code,
    };
    let candidate = match evidence_runs(&value, "candidate", "single-lever evaluate") {
        Ok(runs) => runs,
        Err(code) => return code,
    };
    print_vortex_json(&ab::single_lever_evaluate(&baseline, &candidate))
}

pub(crate) fn vx_evidence_write_command() -> ExitCode {
    let value = match read_vortex_request("evidence write") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let Some(path) = value.get("path").and_then(serde_json::Value::as_str) else {
        eprintln!("elvora-backend: invalid evidence write request: missing path");
        return ExitCode::FAILURE;
    };
    let Some(document) = value.get("document") else {
        eprintln!("elvora-backend: invalid evidence write request: missing document");
        return ExitCode::FAILURE;
    };
    match evidence_archive::write_document(Path::new(path), document) {
        Ok(()) => print_vortex_json(&serde_json::json!({"path": path})),
        Err(message) => {
            eprintln!("elvora-backend: {message}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn vx_evidence_archive_record_command() -> ExitCode {
    let value = match read_vortex_request("evidence archive record") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let Some(folder) = value.get("folder").and_then(serde_json::Value::as_str) else {
        eprintln!("elvora-backend: invalid evidence archive record request: missing folder");
        return ExitCode::FAILURE;
    };
    let Some(document) = value.get("document") else {
        eprintln!("elvora-backend: invalid evidence archive record request: missing document");
        return ExitCode::FAILURE;
    };
    match evidence_archive::record(Path::new(folder), document) {
        Ok(path) => print_vortex_json(&serde_json::json!({"path": path.to_string_lossy()})),
        Err(message) => {
            eprintln!("elvora-backend: {message}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn vx_evidence_archive_load_command() -> ExitCode {
    let value = match read_vortex_request("evidence archive load") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let Some(folder) = value.get("folder").and_then(serde_json::Value::as_str) else {
        eprintln!("elvora-backend: invalid evidence archive load request: missing folder");
        return ExitCode::FAILURE;
    };
    let Some(id) = value.get("id").and_then(serde_json::Value::as_str) else {
        eprintln!("elvora-backend: invalid evidence archive load request: missing id");
        return ExitCode::FAILURE;
    };
    let result = evidence_archive::load(Path::new(folder), id).unwrap_or(serde_json::Value::Null);
    print_vortex_json(&result)
}

pub(crate) fn vx_evidence_archive_find_command() -> ExitCode {
    let value = match read_vortex_request("evidence archive find") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let Some(folder) = value.get("folder").and_then(serde_json::Value::as_str) else {
        eprintln!("elvora-backend: invalid evidence archive find request: missing folder");
        return ExitCode::FAILURE;
    };
    let Some(identifier) = value.get("identifier").and_then(serde_json::Value::as_str) else {
        eprintln!("elvora-backend: invalid evidence archive find request: missing identifier");
        return ExitCode::FAILURE;
    };
    let matches = evidence_archive::find_candidates(Path::new(folder), identifier);
    print_vortex_json(&serde_json::json!({"documents": matches}))
}

pub(crate) fn vx_evidence_archive_listing_command() -> ExitCode {
    let value = match read_vortex_request("evidence archive listing") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let Some(folder) = value.get("folder").and_then(serde_json::Value::as_str) else {
        eprintln!("elvora-backend: invalid evidence archive listing request: missing folder");
        return ExitCode::FAILURE;
    };
    let limit = value
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(250) as usize;
    print_vortex_json(&evidence_archive::listing(Path::new(folder), limit))
}

pub(crate) fn vx_evidence_archive_latest_command() -> ExitCode {
    let value = match read_vortex_request("evidence archive latest") {
        Ok(value) => value,
        Err(code) => return code,
    };
    let Some(folder) = value.get("folder").and_then(serde_json::Value::as_str) else {
        eprintln!("elvora-backend: invalid evidence archive latest request: missing folder");
        return ExitCode::FAILURE;
    };
    let title_id = value.get("titleID").and_then(serde_json::Value::as_str);
    let scene = value.get("scene").and_then(serde_json::Value::as_str);
    let matches = evidence_archive::latest_candidates(Path::new(folder), title_id, scene);
    print_vortex_json(&serde_json::json!({"documents": matches}))
}
