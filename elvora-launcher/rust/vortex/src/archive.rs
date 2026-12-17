//! Local archive IO for full VORTEX evidence documents.
//!
//! Documents stay raw JSON values here so the Swift model remains the UI-facing DTO. Rust owns
//! the file layout, atomic writes, corrupt-file reporting, ordering, exact-ID lookup and prefix
//! search semantics.

use serde_json::Value;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_LISTING_LIMIT: usize = 250;

fn is_hex_byte(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

/// Swift `UUID(uuidString:)` shape: 8-4-4-4-12 hexadecimal characters. Canonical file names use
/// the upper-case form, matching `UUID.uuidString`.
fn normalize_uuid(raw: &str) -> Option<String> {
    if raw.len() != 36 {
        return None;
    }
    for (index, byte) in raw.bytes().enumerate() {
        let hyphen = matches!(index, 8 | 13 | 18 | 23);
        if hyphen {
            if byte != b'-' {
                return None;
            }
        } else if !is_hex_byte(byte) {
            return None;
        }
    }
    Some(raw.to_ascii_uppercase())
}

fn file_name(uuid: &str) -> String {
    format!("vx-run-{uuid}.json")
}

fn path_for(folder: &Path, uuid: &str) -> PathBuf {
    folder.join(file_name(uuid))
}

fn run_id(document: &Value) -> Option<&str> {
    document
        .get("run")
        .and_then(Value::as_object)
        .and_then(|run| run.get("id"))
        .and_then(Value::as_str)
}

fn is_string(value: Option<&Value>) -> bool {
    value.map(Value::is_string).unwrap_or(false)
}

fn is_number(value: Option<&Value>) -> bool {
    value.map(Value::is_number).unwrap_or(false)
}

fn is_array(value: Option<&Value>) -> bool {
    value.map(Value::is_array).unwrap_or(false)
}

/// Mirrors the required fields of Swift's synthesized `Decodable` for `VXEvidenceDocument` and
/// `VXABRun` (including conditional nested object shapes that have non-optional stored fields).
fn valid_document(document: &Value) -> bool {
    let Some(object) = document.as_object() else {
        return false;
    };
    if !is_number(object.get("schemaVersion"))
        || !is_string(object.get("format"))
        || !is_number(object.get("exportedAt"))
        || !is_string(object.get("frameTimeBasis"))
        || !is_array(object.get("rawFrameSamples"))
        || !object
            .get("limitations")
            .and_then(Value::as_array)
            .map(|items| items.iter().all(Value::is_string))
            .unwrap_or(false)
    {
        return false;
    }
    let Some(run) = object.get("run").and_then(Value::as_object) else {
        return false;
    };
    let Some(id) = run.get("id").and_then(Value::as_str) else {
        return false;
    };
    if normalize_uuid(id).is_none()
        || !is_string(run.get("mode"))
        || !is_string(run.get("profile"))
        || !is_string(run.get("build"))
        || !is_number(run.get("startedAt"))
        || !is_number(run.get("frames"))
        || !is_number(run.get("p50MS"))
        || !is_number(run.get("p95MS"))
        || !is_number(run.get("maxMS"))
        || !is_number(run.get("medianGPUMS"))
        || !is_number(run.get("draws"))
    {
        return false;
    }
    if let Some(context) = run.get("context") {
        if !context.is_null() {
            let Some(context) = context.as_object() else {
                return false;
            };
            if let Some(summary) = context.get("frameSummary") {
                if !summary.is_null() {
                    let Some(summary) = summary.as_object() else {
                        return false;
                    };
                    let numeric_fields = [
                        "frames",
                        "skippedWarmupFrames",
                        "unmeasurableFrames",
                        "medianFrameTimeMS",
                        "p95FrameTimeMS",
                        "p99FrameTimeMS",
                        "maxFrameTimeMS",
                        "minFrameTimeMS",
                        "meanFrameTimeMS",
                        "slowestOnePercentMeanFrameTimeMS",
                        "frameTimeStdDevMS",
                        "medianPreparingMS",
                        "medianGPUMS",
                        "medianDrawsPerFrame",
                        "droppedFrameReports",
                        "unparsedFrameLines",
                    ];
                    if numeric_fields
                        .iter()
                        .any(|field| !is_number(summary.get(*field)))
                    {
                        return false;
                    }
                }
            }
            for field in [
                "cache", "manifest", "pipeline", "startup", "system", "versions",
            ] {
                if let Some(value) = context.get(field) {
                    if !value.is_null() && !value.is_object() {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn read_document(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    let document: Value = serde_json::from_slice(&bytes).ok()?;
    if valid_document(&document) {
        Some(document)
    } else {
        None
    }
}

fn load_raw(folder: &Path, normalized_uuid: &str) -> Option<Value> {
    read_document(&path_for(folder, normalized_uuid))
}

fn write_atomic(destination: &Path, document: &Value) -> Result<(), String> {
    let Some(parent) = destination.parent() else {
        return Err("the evidence document path has no parent folder".to_owned());
    };
    fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create the evidence folder: {error}"))?;
    let bytes = serde_json::to_vec_pretty(document)
        .map_err(|error| format!("cannot encode the evidence document: {error}"))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = parent.join(format!(".vx-evidence-{}.{}.tmp", std::process::id(), nanos));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, destination)
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(format!("cannot write the evidence document: {error}"));
    }
    Ok(())
}

/// Writes one full evidence document atomically under `vx-run-<UUID>.json`.
pub fn record(folder: &Path, document: &Value) -> Result<PathBuf, String> {
    if !valid_document(document) {
        return Err("the evidence document is not a valid VXEvidenceDocument".to_owned());
    }
    let uuid = run_id(document)
        .and_then(normalize_uuid)
        .ok_or_else(|| "the evidence document has no valid run UUID".to_owned())?;
    let destination = path_for(folder, &uuid);
    write_atomic(&destination, document)?;
    Ok(destination)
}

/// Writes one validated evidence document to an explicit export path atomically.
pub fn write_document(path: &Path, document: &Value) -> Result<(), String> {
    if !valid_document(document) {
        return Err("the evidence document is not a valid VXEvidenceDocument".to_owned());
    }
    if path.file_name().is_none() {
        return Err("the evidence document path has no file name".to_owned());
    }
    write_atomic(path, document)
}

/// Loads one document by identifier. Missing, unreadable and corrupt files return nil.
pub fn load(folder: &Path, id: &str) -> Option<Value> {
    let normalized = normalize_uuid(id)?;
    load_raw(folder, &normalized)
}

fn listing_entries(folder: &Path, limit: usize) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut documents: Vec<(Value, f64, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.starts_with("vx-run-") {
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let Some(document) = read_document(&path) else {
            continue;
        };
        let exported_at = document
            .get("exportedAt")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        documents.push((document, exported_at, name.to_owned()));
    }
    documents.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.2.cmp(&right.2))
    });
    documents.truncate(limit);
    documents
        .into_iter()
        .map(|(document, _, _)| document)
        .collect()
}

fn listing_value(folder: &Path, limit: usize) -> Value {
    let Ok(entries) = fs::read_dir(folder) else {
        return serde_json::json!({"documents": [], "corruptFiles": []});
    };
    let mut documents: Vec<(Value, f64, String, String)> = Vec::new();
    let mut corrupt: Vec<(String, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.starts_with("vx-run-") {
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let path_text = path.to_string_lossy().into_owned();
        match read_document(&path) {
            Some(document) => {
                let exported_at = document
                    .get("exportedAt")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                documents.push((document, exported_at, name.to_owned(), path_text));
            }
            None => corrupt.push((name.to_owned(), path_text)),
        }
    }
    documents.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.2.cmp(&right.2))
    });
    documents.truncate(limit);
    corrupt.sort_by(|left, right| left.0.cmp(&right.0));
    let listed_entries: Vec<Value> = documents
        .iter()
        .map(|(document, _, _, path)| serde_json::json!({"path": path, "document": document}))
        .collect();
    serde_json::json!({
        "documents": documents.into_iter().map(|(document, _, _, _)| document).collect::<Vec<_>>(),
        "entries": listed_entries,
        "corruptFiles": corrupt.into_iter().map(|(_, path)| path).collect::<Vec<_>>(),
    })
}

/// Newest-first documents plus every undecodable file, matching `VXEvidenceArchive.listing`.
pub fn listing(folder: &Path, limit: usize) -> Value {
    listing_value(folder, limit)
}

/// Exact UUID lookup first, then prefix matches over the newest 250 documents.
pub fn find_candidates(folder: &Path, identifier: &str) -> Vec<Value> {
    let needle = identifier.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    if let Some(normalized) = normalize_uuid(&needle) {
        let Some(document) = load_raw(folder, &normalized) else {
            return Vec::new();
        };
        let matches =
            run_id(&document).and_then(normalize_uuid).as_deref() == Some(normalized.as_str());
        return if matches { vec![document] } else { Vec::new() };
    }
    listing_entries(folder, DEFAULT_LISTING_LIMIT)
        .into_iter()
        .filter(|document| {
            run_id(document)
                .and_then(normalize_uuid)
                .map(|id| id.to_lowercase().starts_with(&needle))
                .unwrap_or(false)
        })
        .collect()
}

/// Exact UUID lookup first, then prefix search over the newest 250 documents.
pub fn find(folder: &Path, identifier: &str) -> Option<Value> {
    find_candidates(folder, identifier).into_iter().next()
}

/// Newest matching documents for the requested title/scene filter over the newest 250 documents.
pub fn latest_candidates(folder: &Path, title_id: Option<&str>, scene: Option<&str>) -> Vec<Value> {
    let documents = listing_entries(folder, DEFAULT_LISTING_LIMIT);
    documents
        .into_iter()
        .filter(|document| {
            let Some(run) = document.get("run").and_then(Value::as_object) else {
                return false;
            };
            let title_matches = match title_id {
                Some(expected) => run.get("titleID").and_then(Value::as_str) == Some(expected),
                None => true,
            };
            let scene_matches = match scene {
                Some(expected) => {
                    run.get("context")
                        .and_then(Value::as_object)
                        .and_then(|context| context.get("scene"))
                        .and_then(Value::as_str)
                        == Some(expected)
                }
                None => true,
            };
            title_matches && scene_matches
        })
        .collect()
}

/// Newest document for the requested title/scene filter over the newest 250 documents.
pub fn latest(folder: &Path, title_id: Option<&str>, scene: Option<&str>) -> Option<Value> {
    latest_candidates(folder, title_id, scene)
        .into_iter()
        .next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary_folder(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "elvora-vortex-archive-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    fn document(id: &str, exported_at: f64, title: &str, scene: &str) -> Value {
        json!({
            "schemaVersion": 1,
            "format": "elvora.vx-performance-evidence",
            "exportedAt": exported_at,
            "frameTimeBasis": "runtime 5-second aggregate report windows",
            "run": {
                "id": id,
                "mode": "checkout",
                "profile": "checkout-default",
                "build": "1.0",
                "titleID": title,
                "startedAt": 1800000000.0,
                "frames": 120,
                "p50MS": 30.0,
                "p95MS": 50.0,
                "maxMS": 50.0,
                "medianGPUMS": 15.0,
                "draws": 4800,
                "context": {
                    "scene": scene,
                    "cacheApplied": true,
                    "frameSummary": {
                        "frames": 120,
                        "skippedWarmupFrames": 0,
                        "unmeasurableFrames": 0,
                        "medianFrameTimeMS": 30.0,
                        "p95FrameTimeMS": 50.0,
                        "p99FrameTimeMS": 50.0,
                        "maxFrameTimeMS": 50.0,
                        "minFrameTimeMS": 20.0,
                        "meanFrameTimeMS": 30.0,
                        "slowestOnePercentMeanFrameTimeMS": 45.0,
                        "frameTimeStdDevMS": 0.0,
                        "medianPreparingMS": 1.0,
                        "medianGPUMS": 15.0,
                        "medianDrawsPerFrame": 4800,
                        "droppedFrameReports": 0,
                        "unparsedFrameLines": 0
                    }
                }
            },
            "rawFrameSamples": [],
            "limitations": ["kept"]
        })
    }

    #[test]
    fn record_load_find_and_listing_skip_corrupt_files() {
        let folder = temporary_folder("basic");
        let first_id = "00000000-0000-0000-0000-000000000001";
        let second_id = "00000000-0000-0000-0000-000000000002";
        let first = document(first_id, 1_800_000_000.0, "gta", "gameplay");
        let second = document(second_id, 1_800_000_100.0, "gta", "menu");
        let first_path = record(&folder, &first).unwrap();
        record(&folder, &second).unwrap();
        assert_eq!(
            first_path,
            folder.join("vx-run-00000000-0000-0000-0000-000000000001.json")
        );
        assert_eq!(load(&folder, &first_id.to_lowercase()).unwrap(), first);
        assert_eq!(find(&folder, "00000000").unwrap(), second);
        assert_eq!(find(&folder, first_id).unwrap(), first);
        assert!(find(&folder, "ffffffff").is_none());
        fs::write(folder.join("vx-run-broken.json"), b"not json").unwrap();
        let listed = listing(&folder, 250);
        assert_eq!(listed["documents"].as_array().unwrap().len(), 2);
        assert_eq!(listed["documents"][0], second);
        assert_eq!(
            listed["corruptFiles"][0].as_str().unwrap(),
            folder.join("vx-run-broken.json").to_string_lossy()
        );
        assert_eq!(
            listing(&folder, 1)["documents"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            latest(&folder, Some("gta"), Some("gameplay")).unwrap(),
            first
        );
        assert!(latest(&folder, Some("other"), None).is_none());
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn old_run_without_context_is_valid_and_missing_folder_is_empty() {
        let folder = temporary_folder("old");
        let mut old = document(
            "00000000-0000-0000-0000-000000000010",
            1_800_000_000.0,
            "gta",
            "gameplay",
        );
        old["run"].as_object_mut().unwrap().remove("context");
        record(&folder, &old).unwrap();
        assert_eq!(
            load(&folder, "00000000-0000-0000-0000-000000000010").unwrap(),
            old
        );
        assert!(latest(&folder, None, None).is_some());
        assert!(latest(&folder, None, Some("gameplay")).is_none());
        let _ = fs::remove_dir_all(&folder);
        let missing = temporary_folder("missing");
        assert_eq!(
            listing(&missing, 250),
            json!({"documents": [], "corruptFiles": []})
        );
    }

    #[test]
    fn invalid_document_or_id_is_refused() {
        let folder = temporary_folder("invalid");
        let mut bad = document(
            "00000000-0000-0000-0000-000000000020",
            1.0,
            "gta",
            "gameplay",
        );
        bad["run"]["id"] = json!("not-a-uuid");
        assert!(record(&folder, &bad).is_err());
        let mut missing = document(
            "00000000-0000-0000-0000-000000000021",
            1.0,
            "gta",
            "gameplay",
        );
        missing.as_object_mut().unwrap().remove("exportedAt");
        assert!(record(&folder, &missing).is_err());
        assert!(load(&folder, "not-a-uuid").is_none());
        let export = folder.join("nested/export.json");
        write_document(
            &export,
            &document(
                "00000000-0000-0000-0000-000000000022",
                1.0,
                "gta",
                "gameplay",
            ),
        )
        .unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&export).unwrap()).unwrap();
        assert_eq!(written["run"]["id"], "00000000-0000-0000-0000-000000000022");
        assert!(write_document(&export, &missing).is_err());
        let _ = fs::remove_dir_all(&folder);
    }
}
