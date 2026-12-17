//! Persisted host-pipeline prebuild evidence: one exact manifest fingerprint owns one result.
//!
//! Validation, terminal-state normalization, capacity pruning and atomic writes live here so
//! Swift keeps only the display model and its lock around in-process writes.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

pub const STORE_FILE: &str = "vx-prebuild.json";
pub const STORE_SCHEMA_VERSION: i64 = 1;
pub const STORE_MAX_BYTES: u64 = 16 << 20;
pub const STORE_MAX_RESULTS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrebuildStatus {
    Succeeded,
    Partial,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrebuildResult {
    pub id: String,
    pub version: i64,
    pub manifest_fingerprint: String,
    pub mode: String,
    #[serde(rename = "titleID")]
    pub title_id: String,
    pub cache_identity: String,
    pub pack_root: String,
    pub pack_bytes: i64,
    pub selected_keys: i64,
    pub requested_keys: i64,
    pub matched_keys: i64,
    pub unmatched_keys: i64,
    pub already_prebuilt: i64,
    pub loaded: i64,
    pub newly_built: i64,
    pub refused: i64,
    pub excluded: i64,
    pub duplicates: i64,
    pub unkeyable: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_bytes_before: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_bytes_after: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prebuilt_index_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successful_keys: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successful_key_list: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prebuilt_index_path: Option<String>,
    pub pending_library_promoted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    pub backup_verified: bool,
    pub duration_seconds: f64,
    #[serde(rename = "peakResidentMB", skip_serializing_if = "Option::is_none")]
    pub peak_resident_mb: Option<f64>,
    #[serde(rename = "peakFootprintMB", skip_serializing_if = "Option::is_none")]
    pub peak_footprint_mb: Option<f64>,
    #[serde(
        rename = "peakSystemSwapUsedMB",
        skip_serializing_if = "Option::is_none"
    )]
    pub peak_system_swap_used_mb: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure_events: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_samples: Option<i64>,
    #[serde(rename = "memoryBudgetMB")]
    pub memory_budget_mb: i64,
    pub worker_limit: i64,
    pub log_path: String,
    pub started_at: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<f64>,
    pub succeeded: bool,
    pub completed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<PrebuildStatus>,
}

impl PrebuildResult {
    /// True when at least one selected pipeline was refused or is absent from the runtime's
    /// successful-key index.
    pub fn partial(&self) -> bool {
        match self.successful_keys {
            Some(successful) => self.refused > 0 || successful < self.matched_keys,
            None => self.refused > 0,
        }
    }

    /// The authoritative terminal state. A failure always wins; a stored success is accepted
    /// only when the raw completeness and coverage flags agree.
    pub fn effective_status(&self) -> PrebuildStatus {
        if self.failure.is_some() {
            return PrebuildStatus::Failed;
        }
        if let Some(status) = self.status {
            return match status {
                PrebuildStatus::Failed => PrebuildStatus::Failed,
                PrebuildStatus::Partial => {
                    if self.completed {
                        PrebuildStatus::Partial
                    } else {
                        PrebuildStatus::Failed
                    }
                }
                PrebuildStatus::Succeeded => {
                    if self.succeeded && self.completed && !self.partial() {
                        PrebuildStatus::Succeeded
                    } else {
                        PrebuildStatus::Failed
                    }
                }
            };
        }
        if self.succeeded && self.completed && !self.partial() {
            PrebuildStatus::Succeeded
        } else if self.completed && self.partial() {
            PrebuildStatus::Partial
        } else {
            PrebuildStatus::Failed
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrebuildClassification {
    pub effective_status: PrebuildStatus,
    pub partial: bool,
}

/// The single owner of the derived status used by Swift callers and store normalization.
pub fn classify(result: &PrebuildResult) -> PrebuildClassification {
    PrebuildClassification {
        effective_status: result.effective_status(),
        partial: result.partial(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrebuildRecords {
    pub version: i64,
    pub results: BTreeMap<String, PrebuildResult>,
}

impl Default for PrebuildRecords {
    fn default() -> Self {
        Self {
            version: STORE_SCHEMA_VERSION,
            results: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    Unreadable(String),
    Corrupt(String),
    UnsupportedVersion(i64),
    /// A failed directory creation, serialization or atomic replacement. The command reports
    /// this as a backend failure, not as a structured domain error.
    Io(String),
}

pub fn store_path(folder: &Path) -> PathBuf {
    folder.join(STORE_FILE)
}

/// Loads the store. A missing file is an empty history; a corrupt or future store is an error.
pub fn load(folder: &Path) -> Result<PrebuildRecords, StoreError> {
    let path = store_path(folder);
    let path_text = path.to_string_lossy().into_owned();
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PrebuildRecords::default());
        }
        Err(_) => return Err(StoreError::Corrupt(path_text)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StoreError::Corrupt(path_text));
    }
    if metadata.len() > STORE_MAX_BYTES {
        return Err(StoreError::Corrupt(path_text));
    }
    let data = fs::read(&path).map_err(|_| StoreError::Unreadable(path_text.clone()))?;
    let records: PrebuildRecords =
        serde_json::from_slice(&data).map_err(|_| StoreError::Corrupt(path_text.clone()))?;
    if records.version > STORE_SCHEMA_VERSION {
        return Err(StoreError::UnsupportedVersion(records.version));
    }
    Ok(records)
}

/// An advisory lock that serializes the read-modify-write across separate backend processes.
struct StoreLock {
    file: fs::File,
}

impl StoreLock {
    fn acquire(folder: &Path) -> Result<Self, StoreError> {
        let path = folder.join(".vx-prebuild.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| StoreError::Io(error.to_string()))?;
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if result != 0 {
            return Err(StoreError::Io(std::io::Error::last_os_error().to_string()));
        }
        Ok(Self { file })
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Records one result, normalizes its terminal state, prunes the oldest entries beyond the
/// capacity and replaces the store atomically. An invalid existing store is never overwritten.
pub fn record(folder: &Path, mut result: PrebuildResult) -> Result<PrebuildRecords, StoreError> {
    result.status = Some(result.effective_status());
    fs::create_dir_all(folder).map_err(|error| StoreError::Io(error.to_string()))?;
    let _lock = StoreLock::acquire(folder)?;
    let mut records = load(folder)?;
    records
        .results
        .insert(result.manifest_fingerprint.clone(), result);
    if records.results.len() > STORE_MAX_RESULTS {
        let mut values: Vec<PrebuildResult> = records.results.into_values().collect();
        values.sort_by(|left, right| right.started_at.total_cmp(&left.started_at));
        values.truncate(STORE_MAX_RESULTS);
        records.results = values
            .into_iter()
            .map(|item| (item.manifest_fingerprint.clone(), item))
            .collect();
    }
    write_records(folder, &records)?;
    Ok(records)
}

fn write_records(folder: &Path, records: &PrebuildRecords) -> Result<(), StoreError> {
    fs::create_dir_all(folder).map_err(|error| StoreError::Io(error.to_string()))?;
    let data = serde_json::to_vec_pretty(records)
        .map_err(|error| StoreError::Io(format!("cannot encode the prebuild store: {error}")))?;
    let path = store_path(folder);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = folder.join(format!(".vx-prebuild-{}-{nanos}.tmp", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&data)?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(StoreError::Io(error.to_string()));
    }
    if let Err(error) = fs::rename(&temp, &path) {
        let _ = fs::remove_file(&temp);
        return Err(StoreError::Io(error.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn temp_folder(name: &str) -> PathBuf {
        let count = NEXT.fetch_add(1, Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!(
            "elvora-prebuild-store-{name}-{}-{count}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn sample(fingerprint: &str) -> PrebuildResult {
        PrebuildResult {
            id: "7E6A7C0E-3A4B-4C5D-8E9F-102030405060".into(),
            version: 1,
            manifest_fingerprint: fingerprint.into(),
            mode: "checkout".into(),
            title_id: "XBXF944C".into(),
            cache_identity: "identity".into(),
            pack_root: "/game/shaders.rpf".into(),
            pack_bytes: 1_024,
            selected_keys: 2,
            requested_keys: 2,
            matched_keys: 2,
            unmatched_keys: 0,
            already_prebuilt: 1,
            loaded: 0,
            newly_built: 1,
            refused: 0,
            excluded: 0,
            duplicates: 0,
            unkeyable: 0,
            library_bytes_before: Some(100),
            library_bytes_after: Some(200),
            prebuilt_index_bytes: Some(10),
            successful_keys: Some(2),
            successful_key_list: Some(vec!["a".repeat(32), "b".repeat(32)]),
            prebuilt_index_path: Some("/cache/prebuilt-pipelines.txt".into()),
            pending_library_promoted: false,
            backup_path: Some("/cache/backup".into()),
            backup_verified: true,
            duration_seconds: 1.25,
            peak_resident_mb: Some(512.5),
            peak_footprint_mb: Some(600.25),
            peak_system_swap_used_mb: Some(0),
            pressure_events: Some(1),
            memory_samples: Some(7),
            memory_budget_mb: 4_096,
            worker_limit: 2,
            log_path: "/tmp/prebuild.log".into(),
            started_at: 1_800_000_000.25,
            finished_at: Some(1_800_000_001.5),
            succeeded: true,
            completed: true,
            failure: None,
            status: Some(PrebuildStatus::Succeeded),
        }
    }

    #[test]
    fn missing_store_is_empty() {
        let folder = temp_folder("missing");
        let records = load(&folder).unwrap();
        assert_eq!(records.version, STORE_SCHEMA_VERSION);
        assert!(records.results.is_empty());
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn record_round_trips_and_omits_nil_optionals() {
        let folder = temp_folder("roundtrip");
        let mut result = sample("fingerprint");
        result.failure = None;
        result.status = None;
        let saved = record(&folder, result.clone()).unwrap();
        assert_eq!(
            saved.results["fingerprint"].status,
            Some(PrebuildStatus::Succeeded)
        );
        let loaded = load(&folder).unwrap();
        let stored = &loaded.results["fingerprint"];
        assert_eq!(stored.id, result.id);
        assert_eq!(stored.started_at, 1_800_000_000.25);
        assert_eq!(stored.finished_at, Some(1_800_000_001.5));
        assert_eq!(stored.successful_key_list.as_ref().map(Vec::len), Some(2));
        assert_eq!(stored.peak_footprint_mb, Some(600.25));

        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(store_path(&folder)).unwrap()).unwrap();
        let record_value = &value["results"]["fingerprint"];
        assert_eq!(record_value["titleID"].as_str(), Some("XBXF944C"));
        assert_eq!(record_value["memoryBudgetMB"].as_i64(), Some(4_096));
        assert_eq!(record_value["peakResidentMB"].as_f64(), Some(512.5));
        assert_eq!(record_value["peakFootprintMB"].as_f64(), Some(600.25));
        assert_eq!(record_value["peakSystemSwapUsedMB"].as_i64(), Some(0));
        assert_eq!(record_value["workerLimit"].as_i64(), Some(2));
        assert_eq!(
            record_value["prebuiltIndexPath"].as_str(),
            Some("/cache/prebuilt-pipelines.txt")
        );
        assert!(!record_value.as_object().unwrap().contains_key("failure"));
        let mut minimal = sample("minimal");
        minimal.prebuilt_index_path = None;
        minimal.backup_path = None;
        minimal.peak_resident_mb = None;
        minimal.peak_footprint_mb = None;
        minimal.peak_system_swap_used_mb = None;
        minimal.pressure_events = None;
        minimal.memory_samples = None;
        minimal.finished_at = None;
        minimal.successful_key_list = None;
        minimal.status = Some(PrebuildStatus::Succeeded);
        let cleaned = record(&folder, minimal.clone()).unwrap();
        let printed = serde_json::to_string(&cleaned.results["minimal"]).unwrap();
        assert!(!printed.contains("prebuiltIndexPath"));
        assert!(!printed.contains("peakFootprintMB"));
        assert!(!printed.contains("finishedAt"));
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn failed_full_count_record_stays_failed() {
        let folder = temp_folder("failed");
        let mut result = sample("m");
        result.succeeded = false;
        result.completed = true;
        result.failure = Some("The prebuild status marker could not be updated.".into());
        result.status = Some(PrebuildStatus::Failed);
        record(&folder, result).unwrap();
        let loaded = load(&folder).unwrap();
        let stored = &loaded.results["m"];
        assert_eq!(stored.status, Some(PrebuildStatus::Failed));
        assert_eq!(stored.effective_status(), PrebuildStatus::Failed);
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn legacy_and_contradictory_statuses_are_normalized() {
        let folder = temp_folder("normalize");
        let mut legacy = sample("legacy");
        legacy.status = None;
        legacy.succeeded = false;
        legacy.completed = true;
        let loaded = load(&folder).unwrap();
        assert!(loaded.results.is_empty());
        fs::write(
            store_path(&folder),
            serde_json::to_vec(&PrebuildRecords {
                version: 1,
                results: BTreeMap::from([("legacy".into(), legacy.clone())]),
            })
            .unwrap(),
        )
        .unwrap();
        let read = load(&folder).unwrap();
        assert_eq!(read.results["legacy"].status, None);
        assert_eq!(
            read.results["legacy"].effective_status(),
            PrebuildStatus::Failed
        );

        let mut legacy_partial = sample("partial");
        legacy_partial.status = None;
        legacy_partial.refused = 1;
        legacy_partial.successful_keys = Some(1);
        record(&folder, legacy_partial).unwrap();
        assert_eq!(
            load(&folder).unwrap().results["partial"].status,
            Some(PrebuildStatus::Partial)
        );

        let mut contradictory = sample("contradictory");
        contradictory.succeeded = false;
        contradictory.completed = true;
        contradictory.status = Some(PrebuildStatus::Succeeded);
        record(&folder, contradictory).unwrap();
        assert_eq!(
            load(&folder).unwrap().results["contradictory"].status,
            Some(PrebuildStatus::Failed)
        );

        let mut incomplete = sample("incomplete");
        incomplete.succeeded = true;
        incomplete.completed = false;
        incomplete.status = Some(PrebuildStatus::Succeeded);
        record(&folder, incomplete).unwrap();
        assert_eq!(
            load(&folder).unwrap().results["incomplete"].status,
            Some(PrebuildStatus::Failed)
        );
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn classify_returns_the_effective_status_and_partial_flag() {
        let mut result = sample("classified");
        assert_eq!(
            classify(&result),
            PrebuildClassification {
                effective_status: PrebuildStatus::Succeeded,
                partial: false,
            }
        );
        result.status = None;
        result.succeeded = false;
        result.completed = true;
        assert_eq!(
            classify(&result),
            PrebuildClassification {
                effective_status: PrebuildStatus::Failed,
                partial: false,
            }
        );
        result.refused = 1;
        result.successful_keys = Some(1);
        assert_eq!(classify(&result).effective_status, PrebuildStatus::Partial);
        result.succeeded = true;
        assert_eq!(classify(&result).effective_status, PrebuildStatus::Partial);
        assert!(classify(&result).partial);
    }

    #[test]
    fn partial_depends_on_successful_keys_when_present() {
        let mut result = sample("partial");
        result.refused = 0;
        result.matched_keys = 2;
        result.successful_keys = Some(1);
        assert!(result.partial());
        result.successful_keys = Some(2);
        assert!(!result.partial());
        result.successful_keys = None;
        result.refused = 0;
        assert!(!result.partial());
        result.refused = 1;
        assert!(result.partial());
    }

    #[test]
    fn corrupt_future_oversized_and_invalid_records_are_errors() {
        let folder = temp_folder("errors");
        let path = store_path(&folder);
        fs::write(&path, b"not json").unwrap();
        assert!(matches!(load(&folder), Err(StoreError::Corrupt(p)) if p.ends_with(STORE_FILE)));
        let before = fs::read(&path).unwrap();
        let mut result = sample("m");
        result.status = Some(PrebuildStatus::Succeeded);
        assert!(matches!(
            record(&folder, result.clone()),
            Err(StoreError::Corrupt(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), before);

        fs::write(
            &path,
            serde_json::to_vec(&PrebuildRecords {
                version: 999,
                results: BTreeMap::new(),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(load(&folder), Err(StoreError::UnsupportedVersion(999)));
        assert_eq!(
            record(&folder, result.clone()),
            Err(StoreError::UnsupportedVersion(999))
        );

        fs::write(
            &path,
            serde_json::json!({"version": 1, "results": {"m": {"status": "done"}}}).to_string(),
        )
        .unwrap();
        assert!(matches!(load(&folder), Err(StoreError::Corrupt(_))));

        let mut value = serde_json::to_value(PrebuildRecords {
            version: 1,
            results: BTreeMap::from([("m".into(), sample("m"))]),
        })
        .unwrap();
        value["results"]["m"]
            .as_object_mut()
            .unwrap()
            .remove("logPath");
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(matches!(load(&folder), Err(StoreError::Corrupt(_))));

        fs::write(&path, vec![b' '; (STORE_MAX_BYTES + 1) as usize]).unwrap();
        assert!(matches!(load(&folder), Err(StoreError::Corrupt(_))));
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn directory_at_the_store_path_is_corrupt() {
        let folder = temp_folder("directory");
        fs::create_dir(store_path(&folder)).unwrap();
        assert!(matches!(load(&folder), Err(StoreError::Corrupt(_))));
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    #[cfg(unix)]
    fn unreadable_store_is_an_unreadable_error() {
        use std::os::unix::fs::PermissionsExt;
        let folder = temp_folder("unreadable");
        let path = store_path(&folder);
        record(&folder, sample("m")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let result = load(&folder);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(result, Err(StoreError::Unreadable(_))));
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn symlinked_store_is_rejected() {
        let folder = temp_folder("symlink");
        let outside = temp_folder("outside");
        fs::write(store_path(&outside), b"{}").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(store_path(&outside), store_path(&folder)).unwrap();
        #[cfg(unix)]
        assert!(matches!(load(&folder), Err(StoreError::Corrupt(_))));
        let _ = fs::remove_dir_all(folder);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn record_prunes_oldest_entries_to_capacity() {
        let folder = temp_folder("prune");
        for index in 0..(STORE_MAX_RESULTS + 2) {
            let mut result = sample(&format!("fp-{index:02}"));
            result.started_at = 1_800_000_000.0 + index as f64;
            result.status = Some(PrebuildStatus::Succeeded);
            record(&folder, result).unwrap();
        }
        let records = load(&folder).unwrap();
        assert_eq!(records.results.len(), STORE_MAX_RESULTS);
        assert!(!records.results.contains_key("fp-00"));
        assert!(!records.results.contains_key("fp-01"));
        assert!(records.results.contains_key("fp-02"));
        assert!(records.results.contains_key("fp-33"));
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    #[cfg(unix)]
    fn write_failures_are_io_errors() {
        use std::os::unix::fs::PermissionsExt;
        let folder = temp_folder("io");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
        let result = record(&folder, sample("m"));
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(result, Err(StoreError::Io(_))));
        let _ = fs::remove_dir_all(folder);
    }
}
