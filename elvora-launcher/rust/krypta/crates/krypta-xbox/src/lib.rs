//! Read-only Xbox inspection for KRYPTA.
//!
//! This crate is deliberately a thin layer over `xbox-detect`: format detection and parsing stay
//! in one place. It adds a deterministic scan over the neutral `krypta-core` walk and
//! serializable reports for the CLI. Inputs are opened read-only; this crate writes nothing.

use krypta_core::{format_bytes, parallel_map_ordered, ReadError};
use serde::Serialize;
use std::fs;
use std::path::Path;
use xbox_detect::{Confidence, Detection};

/// One regular file found by [`scan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileReport {
    /// Path relative to a directory root; the input path when the root is a single file.
    pub path: String,
    pub size: u64,
    pub format: Option<String>,
    pub confidence: Option<String>,
    pub error: Option<String>,
}

/// The deterministic result of scanning a file or directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScanReport {
    pub root: String,
    pub files: usize,
    pub directories: usize,
    pub bytes: u64,
    pub known: usize,
    pub unknown: usize,
    pub sidecars: usize,
    pub other_skipped: usize,
    /// Workers actually used; zero when there was nothing to scan.
    pub jobs: usize,
    /// False when a directory or a file could not be read completely.
    pub complete: bool,
    pub entries: Vec<FileReport>,
    pub problems: Vec<String>,
}

/// A serializable detection from the existing Xbox reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetectionReport {
    pub format: String,
    pub confidence: String,
    pub fields: Vec<FieldReport>,
    pub checks: Vec<CheckReport>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldReport {
    pub name: String,
    pub offset: u64,
    pub length: u64,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckReport {
    pub description: String,
    pub passed: bool,
}

/// A serializable inspection of one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectReport {
    pub path: String,
    pub size: u64,
    pub detections: Vec<DetectionReport>,
    pub errors: Vec<String>,
}

fn confidence_name(confidence: Confidence) -> String {
    format!("{confidence:?}").to_ascii_lowercase()
}

fn detection_report(detection: &Detection) -> DetectionReport {
    DetectionReport {
        format: detection.format.name().to_string(),
        confidence: confidence_name(detection.confidence),
        fields: detection
            .fields
            .iter()
            .map(|field| FieldReport {
                name: field.name.to_string(),
                offset: field.offset,
                length: field.length,
                value: field.value.clone(),
            })
            .collect(),
        checks: detection
            .checks
            .iter()
            .map(|check| CheckReport {
                description: check.description.to_string(),
                passed: check.passed,
            })
            .collect(),
        notes: detection
            .notes
            .iter()
            .map(|note| note.to_string())
            .collect(),
    }
}

/// Inspect one regular file using the existing Xbox detectors.
pub fn inspect(path: &Path) -> Result<InspectReport, ReadError> {
    let report = xbox_detect::inspect(path)?;
    Ok(InspectReport {
        path: report.path.display().to_string(),
        size: report.size,
        detections: report.detections.iter().map(detection_report).collect(),
        errors: report.errors,
    })
}

fn display_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

fn file_report(root: &Path, path: &Path) -> FileReport {
    match xbox_detect::inspect(path) {
        Ok(report) => {
            let detection = report.detections.first();
            FileReport {
                path: display_path(root, &report.path),
                size: report.size,
                format: detection.map(|detection| detection.format.name().to_string()),
                confidence: detection.map(|detection| confidence_name(detection.confidence)),
                error: report.errors.first().cloned(),
            }
        }
        Err(error) => FileReport {
            path: display_path(root, path),
            size: fs::metadata(path)
                .map(|metadata| metadata.len())
                .unwrap_or(0),
            format: None,
            confidence: None,
            error: Some(error.to_string()),
        },
    }
}

/// Scan a regular file or directory tree without modifying it.
///
/// The neutral filesystem walk lives in `krypta-core`; this crate only adds Xbox format
/// inspection and the serializable report. AppleDouble sidecars (`._*`), `.DS_Store`, symlinks
/// and non-regular entries are skipped, and entries are sorted by path regardless of worker
/// completion order.
pub fn scan(path: &Path, jobs: usize) -> std::io::Result<ScanReport> {
    let walked = krypta_core::walk(path)?;
    let mut report = ScanReport {
        root: path.display().to_string(),
        files: 0,
        directories: walked.directories,
        bytes: 0,
        known: 0,
        unknown: 0,
        sidecars: walked.sidecars,
        other_skipped: walked.other_skipped,
        jobs: 0,
        complete: true,
        entries: Vec::new(),
        problems: walked.problems,
    };
    let files = walked.files;
    if files.is_empty() {
        report.complete = report.problems.is_empty();
        return Ok(report);
    }

    report.jobs = jobs.max(1).min(files.len());
    let entries = parallel_map_ordered(&files, report.jobs, |entry| file_report(path, entry));
    for entry in &entries {
        report.bytes += entry.size;
        report.known += usize::from(entry.format.is_some());
        report.unknown += usize::from(entry.format.is_none());
        if let Some(error) = &entry.error {
            report.problems.push(format!("{}: {error}", entry.path));
        }
    }
    report.files = entries.len();
    report.entries = entries;
    report.complete = report.problems.is_empty();
    Ok(report)
}

/// A concise summary for CLI output: the report and its formatted byte count.
pub fn summary(report: &ScanReport) -> String {
    format!(
        "{} files in {} directories, {}, {} identified, {} unknown, {} jobs",
        report.files,
        report.directories,
        format_bytes(report.bytes),
        report.known,
        report.unknown,
        report.jobs
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("krypta-xbox-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn scans_a_tree_and_skips_sidecars_symlinks_and_unknowns() {
        let root = scratch("tree");
        let xml = root.join("a.xml");
        let mut file = fs::File::create(&xml).unwrap();
        file.write_all(b"<?xml version=\"1.0\"?><a/>").unwrap();
        drop(file);
        fs::write(root.join("unknown.bin"), b"not a known format").unwrap();
        fs::write(root.join("._sidecar"), b"skip me").unwrap();
        fs::write(root.join(".DS_Store"), b"skip me").unwrap();
        symlink(&xml, root.join("link.xml")).unwrap();

        let report = scan(&root, 2).unwrap();
        assert_eq!(report.files, 2);
        assert_eq!(report.known, 1);
        assert_eq!(report.unknown, 1);
        assert_eq!(report.sidecars, 1);
        // .DS_Store and the symlink are both non-regular entries.
        assert_eq!(report.other_skipped, 2);
        assert_eq!(report.entries[0].path, "a.xml");
        assert_eq!(report.entries[1].path, "unknown.bin");
        assert!(report.entries[0]
            .format
            .as_deref()
            .is_some_and(|format| format.contains("XML")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inspects_a_file_with_the_existing_detector() {
        let root = scratch("inspect");
        let xml = root.join("a.xml");
        fs::write(&xml, b"<?xml version=\"1.0\"?><a/>").unwrap();
        let report = inspect(&xml).unwrap();
        assert!(report
            .detections
            .iter()
            .any(|detection| detection.format.contains("XML")));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn skips_a_non_regular_root() {
        use std::os::unix::net::UnixListener;

        let root = scratch("socket");
        let path = root.join("socket");
        let _listener = UnixListener::bind(&path).unwrap();
        let report = scan(&path, 1).unwrap();
        assert_eq!(report.files, 0);
        assert_eq!(report.other_skipped, 1);
        assert!(report.entries.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn single_file_scan_reports_the_file() {
        let root = scratch("single");
        let path = root.join("unknown.bin");
        fs::write(&path, b"unrecognised").unwrap();
        let report = scan(&path, 8).unwrap();
        assert_eq!(report.files, 1);
        assert_eq!(report.known, 0);
        assert_eq!(report.unknown, 1);
        assert_eq!(report.jobs, 1);
        assert!(report.complete);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_empty_directory_uses_no_workers() {
        let root = scratch("empty");
        let report = scan(&root, 8).unwrap();
        assert_eq!(report.files, 0);
        assert_eq!(report.jobs, 0);
        assert!(report.complete);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_subtree_is_incomplete() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch("permissions");
        let locked = root.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("a.bin"), b"hidden").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged test runner can read it anyway; do not turn that into a false failure.
        if fs::read_dir(&locked).is_ok() {
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let report = scan(&root, 2).unwrap();
        assert!(!report.complete);
        assert!(!report.problems.is_empty());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
