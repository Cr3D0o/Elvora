//! Bounded cache reporting: one directory walk, the evidence ledgers and the shared driver cache.
//!
//! Swift keeps the panel model and the UI. This module owns the file-system scan so a report does
//! not cross several process boundaries or read the same evidence files twice.

use crate::evidence::{self, split_newlines};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// The state the panel shows for one identity. It is evidence, not a speed claim.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheReport {
    pub bytes: i64,
    pub files: usize,
    pub reached_limit: bool,
    pub shaders_bytes: i64,
    pub pipelines_bytes: i64,
    pub library_bytes: i64,
    pub early_count: usize,
    pub warm_done_count: usize,
    pub warm_bad_count: usize,
    pub warm_fingerprint: Option<String>,
    pub warm_current_done_count: usize,
    pub warm_current_bad_count: usize,
    pub warm_foreign_count: usize,
    pub warm_malformed_count: usize,
    pub warm_ledger_unreadable: bool,
    pub prebuilt: bool,
    pub prebuild_partial: bool,
    pub driver_bytes: Option<i64>,
    pub driver_modified_millis: Option<i64>,
    pub library_mapped: Option<bool>,
}

enum Walk {
    Continue,
    StopLimit,
    Cancelled,
}

#[cfg(unix)]
fn allocated_size(metadata: &fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    i64::try_from(metadata.blocks())
        .unwrap_or(i64::MAX)
        .saturating_mul(512)
}

#[cfg(not(unix))]
fn allocated_size(metadata: &fs::Metadata) -> i64 {
    i64::try_from(metadata.len()).unwrap_or(i64::MAX)
}

fn modified_millis(metadata: &fs::Metadata) -> Option<i64> {
    let modified = metadata.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(duration.as_millis()).ok()
}

fn walk_cache(
    dir: &Path,
    relative_prefix: &str,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
    report: &mut CacheReport,
    records: &mut HashMap<String, PathBuf>,
) -> Walk {
    let Ok(entries) = fs::read_dir(dir) else {
        return Walk::Continue;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Swift's `.skipsHiddenFiles` never yields hidden entries, so they must not trip the
        // limit check or the cancellation check.
        if name.starts_with('.') {
            continue;
        }
        if cancelled() {
            return Walk::Cancelled;
        }
        if report.files >= limit {
            report.reached_limit = true;
            return Walk::StopLimit;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let relative = if relative_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{relative_prefix}/{name}")
        };
        if metadata.is_dir() {
            match walk_cache(&entry.path(), &relative, limit, cancelled, report, records) {
                Walk::Continue => {}
                stop => return stop,
            }
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        let size = allocated_size(&metadata);
        report.bytes = report.bytes.saturating_add(size);
        report.files += 1;
        if relative.starts_with("shaders/") {
            report.shaders_bytes = report.shaders_bytes.saturating_add(size);
        }
        if relative.starts_with("pipelines/") {
            report.pipelines_bytes = report.pipelines_bytes.saturating_add(size);
            match relative.as_str() {
                "pipelines/host-pipelines.bin" => report.library_bytes = size,
                "pipelines/early-pipelines.txt"
                | "pipelines/warm-done.txt"
                | "pipelines/warm-bad.txt" => {
                    records.insert(relative, entry.path());
                }
                "pipelines/prebuilt-pipelines.txt" => report.prebuilt = true,
                relative if relative == crate::prebuild::PARTIAL_MARKER_RELATIVE => {
                    report.prebuild_partial = true
                }
                _ => {}
            }
        }
    }
    Walk::Continue
}

fn line_count(path: &Path) -> usize {
    let Ok(metadata) = fs::metadata(path) else {
        return 0;
    };
    if !metadata.is_file() || metadata.len() > 8 << 20 {
        return 0;
    }
    let Ok(bytes) = fs::read(path) else {
        return 0;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return 0;
    };
    split_newlines(text)
        .into_iter()
        .filter(|line| !line.is_empty())
        .count()
}

fn walk_driver(
    dir: &Path,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
    bytes: &mut i64,
    files: &mut usize,
    modified: &mut Option<i64>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if cancelled() {
            return;
        }
        if *files >= limit {
            return;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if metadata.is_dir() {
            walk_driver(&entry.path(), limit, cancelled, bytes, files, modified);
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        *files += 1;
        *bytes = bytes.saturating_add(allocated_size(&metadata));
        if let Some(stamp) = modified_millis(&metadata) {
            let newer = match *modified {
                Some(current) => stamp > current,
                None => true,
            };
            if newer {
                *modified = Some(stamp);
            }
        }
    }
}

/// Measures the shared D3DMetal cache. A directory is walked with the same file bound; a single
/// file is accepted too. A missing path is `(0, None)`.
fn measure_driver(url: &Path, limit: usize, cancelled: &dyn Fn() -> bool) -> (i64, Option<i64>) {
    let Ok(metadata) = fs::metadata(url) else {
        return (0, None);
    };
    if metadata.is_dir() {
        let mut bytes = 0_i64;
        let mut files = 0_usize;
        let mut modified = None;
        walk_driver(url, limit, cancelled, &mut bytes, &mut files, &mut modified);
        (bytes, modified)
    } else if metadata.is_file() {
        (allocated_size(&metadata), modified_millis(&metadata))
    } else {
        (0, None)
    }
}

/// Reads one identity cache. Nothing is created here, and the shared driver cache is measured only
/// when `driver` is supplied. Cancellation during the walk returns the partial report immediately,
/// matching the old enumerator loop.
pub fn report_cache(
    cache: &Path,
    driver: Option<&Path>,
    limit: usize,
    library_mapped: Option<bool>,
    runtime_fingerprint: Option<&str>,
    cancelled: &dyn Fn() -> bool,
) -> CacheReport {
    let mut report = CacheReport {
        library_mapped,
        ..CacheReport::default()
    };
    let mut records = HashMap::new();
    if matches!(
        walk_cache(cache, "", limit, cancelled, &mut report, &mut records),
        Walk::Cancelled
    ) {
        return report;
    }
    report.early_count = records
        .get("pipelines/early-pipelines.txt")
        .map_or(0, |path| line_count(path));
    report.warm_done_count = records
        .get("pipelines/warm-done.txt")
        .map_or(0, |path| line_count(path));
    report.warm_bad_count = records
        .get("pipelines/warm-bad.txt")
        .map_or(0, |path| line_count(path));
    if let Some(fingerprint) = runtime_fingerprint.filter(|value| !value.is_empty()) {
        let ledger = evidence::parse_warm_ledger(
            &cache.join("pipelines/warm-done.txt"),
            &cache.join("pipelines/warm-bad.txt"),
            fingerprint,
        );
        report.warm_fingerprint = Some(fingerprint.to_string());
        report.warm_current_done_count = ledger.current_done;
        report.warm_current_bad_count = ledger.current_bad;
        report.warm_foreign_count = ledger.foreign;
        report.warm_malformed_count = ledger.malformed;
        report.warm_ledger_unreadable = ledger.unreadable;
    }
    let prebuilt_index = cache.join("pipelines/prebuilt-pipelines.txt");
    if !report.prebuilt {
        report.prebuilt = prebuilt_index.exists();
    }
    let partial_marker = crate::prebuild::partial_marker_path(cache);
    if !report.prebuild_partial {
        report.prebuild_partial = partial_marker.exists();
    }
    if report.prebuilt {
        report.prebuilt = evidence::read_prebuild_index(&prebuilt_index, Some(&[])).verified;
    }
    if report.prebuild_partial {
        report.prebuilt = false;
    }
    if let Some(driver) = driver {
        let (bytes, modified) = measure_driver(driver, limit, cancelled);
        report.driver_bytes = Some(bytes);
        report.driver_modified_millis = modified;
    }
    report
}

/// The old prefix scan: pick the largest cache under `drive_c/users/*/AppData/Local/victory/cache`.
pub fn report_prefix(prefix: &Path, limit: usize) -> CacheReport {
    let users = prefix.join("drive_c/users");
    let Ok(entries) = fs::read_dir(&users) else {
        return CacheReport::default();
    };
    let mut best = CacheReport::default();
    for entry in entries.flatten() {
        let cache = entry.path().join("AppData/Local/victory/cache");
        let candidate = report_cache(&cache, None, limit, None, None, &|| false);
        if candidate.bytes > best.bytes {
            best = candidate;
        }
    }
    best
}

/// The runtime's own evidence that the host pipeline library mapped. Reads only the last 512 KiB
/// so a long log does not become one allocation; `None` means no such line was seen.
pub fn library_mapped(log: Option<&Path>) -> Option<bool> {
    let log = log?;
    let metadata = fs::metadata(log).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut file = File::open(log).ok()?;
    let offset = metadata.len().saturating_sub(512 * 1_024);
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut data = Vec::new();
    file.read_to_end(&mut data).ok()?;
    let text = std::str::from_utf8(&data).ok()?;
    for line in split_newlines(text).into_iter().rev() {
        let lower = line.to_lowercase();
        if lower.contains("host pipeline library rejected") {
            return Some(false);
        }
        if lower.contains("host pipeline library loaded") {
            return Some(lower.contains("mapped=true") || lower.contains("mapped true"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_folder(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "elvora-report-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn report_counts_pipeline_records_and_driver_cache() {
        let root = temp_folder("counts");
        let cache = root.join("cache");
        let pipelines = cache.join("pipelines");
        fs::create_dir_all(&pipelines).unwrap();
        fs::write(pipelines.join("host-pipelines.bin"), vec![1_u8; 4_096]).unwrap();
        fs::write(pipelines.join("early-pipelines.txt"), "a\nb\nc\n").unwrap();
        fs::write(pipelines.join("warm-done.txt"), "one\ntwo\n").unwrap();
        fs::write(pipelines.join("warm-bad.txt"), "bad\n").unwrap();
        fs::write(
            pipelines.join("prebuilt-pipelines.txt"),
            format!("tag\n{}\n", "a".repeat(32)),
        )
        .unwrap();
        let shaders = cache.join("shaders");
        fs::create_dir_all(&shaders).unwrap();
        fs::write(shaders.join("shader.bin"), vec![3_u8; 1_024]).unwrap();
        let driver = root.join("d3dm/victory.exe");
        fs::create_dir_all(&driver).unwrap();
        fs::write(driver.join("shaders.cache"), vec![2_u8; 512]).unwrap();
        fs::write(driver.join("other.bin"), vec![4_u8; 256]).unwrap();

        let report = report_cache(&cache, Some(&driver), 100, None, None, &|| false);
        assert_eq!(report.files, 6);
        assert!(report.bytes >= 5_120);
        assert!(report.shaders_bytes >= 1_024);
        assert!(report.pipelines_bytes >= 4_096);
        assert_eq!(report.library_bytes, 4_096);
        assert_eq!(report.early_count, 3);
        assert_eq!(report.warm_done_count, 2);
        assert_eq!(report.warm_bad_count, 1);
        assert!(report.prebuilt);
        assert!(report.driver_bytes.unwrap_or(0) >= 768);
        assert!(report.driver_modified_millis.is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn report_scopes_ledgers_and_handles_partial_markers() {
        let root = temp_folder("ledger");
        let cache = root.join("cache");
        let pipelines = cache.join("pipelines");
        fs::create_dir_all(&pipelines).unwrap();
        let fingerprint = "0123456789abcdef";
        fs::write(
            pipelines.join("warm-done.txt"),
            format!("{fingerprint} {}\nold {}\n", "1".repeat(32), "2".repeat(32)),
        )
        .unwrap();
        fs::write(
            pipelines.join("warm-bad.txt"),
            format!(
                "{fingerprint} {} hung\nlegacy {} old\n",
                "3".repeat(32),
                "4".repeat(32)
            ),
        )
        .unwrap();
        let partial = report_cache(&cache, None, 100, None, Some(fingerprint), &|| false);
        assert_eq!(partial.warm_current_done_count, 1);
        assert_eq!(partial.warm_current_bad_count, 1);
        assert_eq!(partial.warm_foreign_count, 2);

        fs::write(
            pipelines.join("prebuilt-pipelines.txt"),
            format!("tag\n{}\n", "a".repeat(32)),
        )
        .unwrap();
        fs::write(pipelines.join("prebuild-partial.txt"), "fp\n").unwrap();
        let blocked = report_cache(&cache, None, 100, None, None, &|| false);
        assert!(!blocked.prebuilt);
        assert!(blocked.prebuild_partial);
        fs::remove_file(pipelines.join("prebuild-partial.txt")).unwrap();
        let cleared = report_cache(&cache, None, 100, None, None, &|| false);
        assert!(cleared.prebuilt);
        assert!(!cleared.prebuild_partial);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn report_stops_on_cancellation_and_respects_the_limit() {
        let root = temp_folder("cancel");
        let cache = root.join("cache");
        fs::create_dir_all(cache.join("shaders")).unwrap();
        fs::write(cache.join("shaders/shader.bin"), vec![1_u8; 4_096]).unwrap();
        let cancelled = report_cache(&cache, None, 100, Some(true), None, &|| true);
        assert_eq!(cancelled.files, 0);
        assert_eq!(cancelled.bytes, 0);
        assert_eq!(cancelled.library_mapped, Some(true));
        let limited = report_cache(&cache, None, 0, None, None, &|| false);
        assert_eq!(limited.files, 0);
        assert!(limited.reached_limit);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn report_skips_hidden_entries_before_the_limit_check_and_symlinks() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = temp_folder("hidden");
        let cache = root.join("cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join(".hidden"), b"secret").unwrap();
        let report = report_cache(&cache, None, 0, None, None, &|| false);
        assert_eq!(report.files, 0);
        assert!(!report.reached_limit);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = root.join("outside.bin");
            fs::write(&outside, b"outside").unwrap();
            fs::write(cache.join("real.bin"), b"real").unwrap();
            symlink(&outside, cache.join("link.bin")).unwrap();
            let report = report_cache(&cache, None, 10, None, None, &|| false);
            assert_eq!(report.files, 1);
        }

        // Cancellation after the first file stops the walk and keeps the partial total.
        fs::write(cache.join("one.bin"), b"one").unwrap();
        fs::write(cache.join("two.bin"), b"two").unwrap();
        let calls = AtomicUsize::new(0);
        let cancelled = || calls.fetch_add(1, Ordering::SeqCst) >= 3;
        let partial = report_cache(&cache, None, 10, None, None, &cancelled);
        assert!(partial.files >= 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn driver_measure_accepts_a_file_and_a_missing_path() {
        let root = temp_folder("driver");
        let cache = root.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let driver = root.join("victory.exe");
        fs::write(&driver, vec![2_u8; 1_024]).unwrap();
        let report = report_cache(&cache, Some(&driver), 10, None, None, &|| false);
        assert_eq!(
            report.driver_bytes,
            Some(allocated_size(&fs::metadata(&driver).unwrap()))
        );
        assert!(report.driver_modified_millis.is_some());
        let missing = report_cache(&cache, Some(&root.join("missing")), 10, None, None, &|| {
            false
        });
        assert_eq!(missing.driver_bytes, Some(0));
        assert_eq!(missing.driver_modified_millis, None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn report_prefix_picks_the_largest_cache() {
        let root = temp_folder("prefix");
        let small = root.join("drive_c/users/a/AppData/Local/victory/cache");
        let large = root.join("drive_c/users/b/AppData/Local/victory/cache");
        fs::create_dir_all(&small).unwrap();
        fs::create_dir_all(&large).unwrap();
        fs::write(small.join("one.bin"), vec![1_u8; 100]).unwrap();
        fs::write(large.join("one.bin"), vec![1_u8; 4_096]).unwrap();
        let report = report_prefix(&root, 100);
        assert_eq!(report.files, 1);
        assert!(report.bytes >= 4_096);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn library_mapped_reads_the_last_matching_line() {
        let root = temp_folder("mapped");
        let log = root.join("run.log");
        fs::write(
            &log,
            "build 1.0\nhost pipeline library loaded bytes=4096 mapped=true ms=3\n",
        )
        .unwrap();
        assert_eq!(library_mapped(Some(&log)), Some(true));
        fs::write(
            &log,
            "host pipeline library rejected; starting an empty one\n",
        )
        .unwrap();
        assert_eq!(library_mapped(Some(&log)), Some(false));
        fs::write(&log, "build 1.0\n").unwrap();
        assert_eq!(library_mapped(Some(&log)), None);
        assert_eq!(library_mapped(None), None);
        assert_eq!(library_mapped(Some(&root.join("missing.log"))), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn report_serializes_camel_case_fields() {
        let value = serde_json::to_value(CacheReport {
            bytes: 10,
            files: 2,
            reached_limit: true,
            driver_bytes: Some(4),
            driver_modified_millis: Some(5),
            library_mapped: Some(true),
            ..CacheReport::default()
        })
        .unwrap();
        assert_eq!(value["reachedLimit"], true);
        assert_eq!(value["driverBytes"], 4);
        assert_eq!(value["driverModifiedMillis"], 5);
        assert_eq!(value["libraryMapped"], true);
    }
}
