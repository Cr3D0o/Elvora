//! VORTEX runtime manifest inspection and source verification.
//!
//! The record is written beside the external runtime's Cargo target. Rust owns the verification
//! so Swift only renders the resulting status and the launch switches.

use crate::cache::{resolve_symlinks_path, standardize_path};
use crate::hash::{normalize_sha256, sha256_file};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const RUNTIME_TARGET: &str = "x86_64-pc-windows-gnullvm";
pub const MANIFEST_SCHEMA_VERSION: i64 = 6;
const MANIFEST_FILE: &str = "target/elvora-victory-runtime.json";

/// The build record the external runtime leaves beside its Cargo target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeManifest {
    pub version: i64,
    pub target: String,
    pub host: String,
    pub diagnostics: bool,
    pub target_dir: String,
    pub executable: String,
    pub executable_bytes: i64,
    #[serde(rename = "executableSHA256")]
    pub executable_sha256: String,
    pub executable_modified_at: i64,
    #[serde(rename = "d3d12SHA256")]
    pub d3d12_sha256: Option<String>,
    #[serde(rename = "dxgiSHA256")]
    pub dxgi_sha256: Option<String>,
    pub source_head: String,
    #[serde(rename = "worktreeSHA256")]
    pub worktree_sha256: String,
    #[serde(rename = "worktreeStamp")]
    pub worktree_stamp: String,
    pub built_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeInfo {
    pub manifest: RuntimeManifest,
    pub manifest_url: PathBuf,
    pub target_dir: PathBuf,
    pub executable: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum RuntimeStatus {
    Missing,
    Ready(RuntimeInfo),
    Stale(String),
    Invalid(String),
}

impl RuntimeStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    pub fn verified_executable_sha256(&self) -> Option<String> {
        match self {
            Self::Ready(runtime) => normalize_sha256(&runtime.manifest.executable_sha256),
            _ => None,
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Missing => {
                "No verified prebuilt VIctory runtime; the next launch may run Cargo.".to_owned()
            }
            Self::Ready(runtime) => {
                let short: String = runtime.manifest.executable_sha256.chars().take(12).collect();
                format!("Verified prebuilt VIctory runtime {short}; its Cargo build is skipped.")
            }
            Self::Stale(reason) => format!(
                "The prebuilt VIctory runtime is stale: {reason}. The next launch rebuilds it."
            ),
            Self::Invalid(reason) => format!(
                "The prebuilt VIctory runtime cannot be used: {reason}. The next launch rebuilds it."
            ),
        }
    }

    pub fn environment(&self) -> HashMap<String, String> {
        match self {
            Self::Ready(runtime) => environment_for_target(&runtime.target_dir),
            _ => HashMap::new(),
        }
    }
}

pub fn environment_for_target(target_dir: &Path) -> HashMap<String, String> {
    HashMap::from([
        ("VICTORY_SKIP_BUILD".to_owned(), "1".to_owned()),
        (
            "VICTORY_RUNTIME_TARGET_DIR".to_owned(),
            target_dir.to_string_lossy().into_owned(),
        ),
    ])
}

pub fn manifest_url(root: &Path) -> PathBuf {
    standardize_path(root).join(MANIFEST_FILE)
}

/// The record as written, without re-checking the runtime. Used only as evidence for a run that
/// already passed the launch gate.
pub fn recorded_manifest(root: &Path) -> Option<RuntimeManifest> {
    let data = fs::read(manifest_url(root)).ok()?;
    serde_json::from_slice(&data).ok()
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn is_same_or_inside(candidate: &Path, parent: &Path) -> bool {
    let candidate = path_string(candidate);
    let parent = path_string(parent);
    if parent == "/" {
        return candidate.starts_with('/');
    }
    candidate == parent || candidate.starts_with(&format!("{parent}/"))
}

fn is_strictly_inside(candidate: &Path, parent: &Path) -> bool {
    let candidate = path_string(candidate);
    let parent = path_string(parent);
    if parent == "/" {
        return candidate.starts_with('/') && candidate != "/";
    }
    candidate.starts_with(&format!("{parent}/"))
}

fn git_output(root: &Path, arguments: &[&str]) -> Option<String> {
    let output = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn source_path(entry: &str) -> String {
    if let Some(position) = entry.find(" -> ") {
        return entry[position + " -> ".len()..].to_owned();
    }
    entry.chars().skip(3).collect()
}

fn status_entries(status: &str) -> Vec<(String, String)> {
    status
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| (line.to_owned(), source_path(line)))
        .collect()
}

fn stat_lines(paths: &[PathBuf]) -> Option<Vec<String>> {
    if paths.is_empty() {
        return Some(Vec::new());
    }
    let output = Command::new("/usr/bin/stat")
        .arg("-f")
        .arg("%m:%z")
        .args(paths)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    lines.pop();
    Some(lines)
}

fn source_stamp(status: &str, top: &Path) -> String {
    let entries = status_entries(status);
    let paths: Vec<PathBuf> = entries.iter().map(|(_, path)| top.join(path)).collect();
    if let Some(lines) = stat_lines(&paths) {
        if lines.len() == paths.len() {
            let mut bytes = Vec::new();
            for ((entry, _), line) in entries.iter().zip(lines.iter()) {
                bytes.extend_from_slice(entry.as_bytes());
                bytes.push(b'\n');
                bytes.extend_from_slice(line.as_bytes());
                bytes.push(b'\n');
            }
            return crate::hash::sha256_bytes(&bytes);
        }
    }
    let mut bytes = Vec::new();
    for (entry, path) in &entries {
        bytes.extend_from_slice(entry.as_bytes());
        bytes.push(b'\n');
        let file = top.join(path);
        match fs::metadata(&file) {
            Ok(metadata) => {
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX));
                if let Some(modified) = modified {
                    bytes.extend_from_slice(format!("{modified}:{}\n", metadata.len()).as_bytes());
                } else {
                    bytes.extend_from_slice(b"MISSING\n");
                }
            }
            Err(_) => bytes.extend_from_slice(b"MISSING\n"),
        }
    }
    crate::hash::sha256_bytes(&bytes)
}

fn source_fingerprint(status: &str, top: &Path) -> String {
    let mut bytes = Vec::new();
    for (entry, path) in status_entries(status) {
        bytes.extend_from_slice(entry.as_bytes());
        bytes.push(b'\n');
        let file = top.join(&path);
        match sha256_file(&file) {
            Ok(digest) => {
                bytes.extend_from_slice(digest.as_bytes());
                bytes.push(b'\n');
            }
            Err(_) => bytes.extend_from_slice(b"MISSING\n"),
        }
    }
    crate::hash::sha256_bytes(&bytes)
}

fn git_state(root: &Path) -> Option<(String, String, String)> {
    // Scope the commit and status to the runtime tree. Before the tree's first commit, fall back
    // to HEAD so a newly moved or untracked working tree still matches victory.sh's manifest.
    let head = git_output(root, &["log", "-1", "--format=%H", "--", "."])
        .filter(|value| !value.trim().is_empty())
        .or_else(|| git_output(root, &["rev-parse", "HEAD"]))?;
    let status = git_output(root, &["status", "--porcelain", "--", "."])?;
    let clean_head = head.trim().to_owned();
    if clean_head.is_empty() {
        return None;
    }
    let top = git_output(root, &["rev-parse", "--show-toplevel"])
        .map(|value| PathBuf::from(value.trim()))
        .unwrap_or_else(|| root.to_path_buf());
    let stamp = source_stamp(&status, &top);
    Some((clean_head, status, stamp))
}

/// Inspect a prebuilt runtime without launching it.
pub fn inspect(
    root: &Path,
    expected_host: Option<&str>,
    expected_diagnostics: bool,
) -> RuntimeStatus {
    let root = standardize_path(root);
    let manifest_path = manifest_url(&root);
    if !manifest_path.exists() {
        return RuntimeStatus::Missing;
    }
    let manifest: RuntimeManifest = match fs::read(&manifest_path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
    {
        Some(manifest) => manifest,
        None => return RuntimeStatus::Invalid("the runtime manifest is unreadable".to_owned()),
    };
    if manifest.version != MANIFEST_SCHEMA_VERSION {
        return RuntimeStatus::Invalid(format!(
            "unsupported manifest version {}",
            manifest.version
        ));
    }
    if manifest.target != RUNTIME_TARGET {
        return RuntimeStatus::Invalid(format!(
            "the manifest is for {}, not {RUNTIME_TARGET}",
            manifest.target
        ));
    }
    if let Some(expected_host) = expected_host {
        if manifest.host != expected_host {
            return RuntimeStatus::Invalid(format!(
                "the runtime was built for {}, not {expected_host}",
                manifest.host
            ));
        }
    }
    if manifest.diagnostics != expected_diagnostics {
        return RuntimeStatus::Invalid(
            "the runtime diagnostics setting does not match this launch".to_owned(),
        );
    }
    if manifest.executable.starts_with('/')
        || manifest.executable.split('/').any(|part| part == "..")
    {
        return RuntimeStatus::Invalid("the executable path is not relative".to_owned());
    }
    let resolved_root = resolve_symlinks_path(&root);
    let target_dir = resolve_symlinks_path(Path::new(&manifest.target_dir));
    if !is_same_or_inside(&target_dir, &resolved_root) {
        return RuntimeStatus::Invalid("the target directory is outside the checkout".to_owned());
    }
    let executable = resolve_symlinks_path(&target_dir.join(&manifest.executable));
    if !is_strictly_inside(&executable, &target_dir) {
        return RuntimeStatus::Invalid("the executable is outside the target directory".to_owned());
    }
    let metadata = match fs::symlink_metadata(&executable) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => metadata,
        _ => {
            return RuntimeStatus::Invalid(
                "victory.exe is missing or is not a regular file".to_owned(),
            )
        }
    };
    let bytes = i64::try_from(metadata.len()).unwrap_or(i64::MAX);
    if bytes <= 0 || bytes != manifest.executable_bytes {
        return RuntimeStatus::Stale("victory.exe changed size after its build".to_owned());
    }
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    if modified != manifest.executable_modified_at
        && sha256_file(&executable).ok().as_deref() != Some(manifest.executable_sha256.as_str())
    {
        return RuntimeStatus::Stale("victory.exe changed after its build".to_owned());
    }
    if manifest.host == "metal" {
        let d3d12 = manifest.d3d12_sha256.as_deref().unwrap_or("");
        let dxgi = manifest.dxgi_sha256.as_deref().unwrap_or("");
        if d3d12.is_empty() || dxgi.is_empty() {
            return RuntimeStatus::Invalid(
                "the Metal runtime record is missing its host DLL hashes".to_owned(),
            );
        }
        let release = target_dir.join(format!("{RUNTIME_TARGET}/release"));
        let d3d12_path = release.join("d3d12.dll");
        let dxgi_path = release.join("dxgi.dll");
        if sha256_file(&d3d12_path).ok().as_deref() != Some(d3d12)
            || sha256_file(&dxgi_path).ok().as_deref() != Some(dxgi)
        {
            return RuntimeStatus::Stale("a Metal host DLL changed after its build".to_owned());
        }
    } else {
        if let Some(expected) = manifest
            .d3d12_sha256
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            let dll = target_dir.join(format!("{RUNTIME_TARGET}/release/d3d12.dll"));
            if sha256_file(&dll).ok().as_deref() != Some(expected) {
                return RuntimeStatus::Stale("d3d12.dll changed after its build".to_owned());
            }
        }
        if let Some(expected) = manifest
            .dxgi_sha256
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            let dll = target_dir.join(format!("{RUNTIME_TARGET}/release/dxgi.dll"));
            if sha256_file(&dll).ok().as_deref() != Some(expected) {
                return RuntimeStatus::Stale("dxgi.dll changed after its build".to_owned());
            }
        }
    }
    let ready = |target_dir: PathBuf, executable: PathBuf| {
        RuntimeStatus::Ready(RuntimeInfo {
            manifest: manifest.clone(),
            manifest_url: manifest_path.clone(),
            target_dir,
            executable,
        })
    };
    let Some((head, status, stamp)) = git_state(&root) else {
        if manifest.source_head == "unknown"
            && manifest.worktree_sha256 == "unknown"
            && manifest.worktree_stamp == "unknown"
        {
            return ready(target_dir, executable);
        }
        return RuntimeStatus::Stale(
            "source state cannot be verified; the next launch rebuilds it".to_owned(),
        );
    };
    if manifest.source_head != head {
        return RuntimeStatus::Stale("the source checkout changed after its build".to_owned());
    }
    if manifest.worktree_stamp != stamp {
        let top = git_output(&root, &["rev-parse", "--show-toplevel"])
            .map(|value| PathBuf::from(value.trim()))
            .unwrap_or_else(|| root.clone());
        if source_fingerprint(&status, &top) != manifest.worktree_sha256 {
            return RuntimeStatus::Stale("the source checkout changed after its build".to_owned());
        }
    }
    ready(target_dir, executable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "elvora-runtime-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_runtime(root: &Path, data: &[u8]) -> PathBuf {
        let path = root.join("target/x86_64-pc-windows-gnullvm/release/victory.exe");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    }

    fn manifest_for(root: &Path, data: &[u8], host: &str) -> RuntimeManifest {
        RuntimeManifest {
            version: MANIFEST_SCHEMA_VERSION,
            target: RUNTIME_TARGET.to_owned(),
            host: host.to_owned(),
            diagnostics: false,
            target_dir: root.join("target").to_string_lossy().into_owned(),
            executable: "x86_64-pc-windows-gnullvm/release/victory.exe".to_owned(),
            executable_bytes: data.len() as i64,
            executable_sha256: crate::hash::sha256_bytes(data),
            executable_modified_at: 0,
            d3d12_sha256: None,
            dxgi_sha256: None,
            source_head: "unknown".to_owned(),
            worktree_sha256: "unknown".to_owned(),
            worktree_stamp: "unknown".to_owned(),
            built_at: "2026-12-07T00:00:00Z".to_owned(),
        }
    }

    fn write_manifest(root: &Path, manifest: &RuntimeManifest) {
        let path = manifest_url(root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec(manifest).unwrap()).unwrap();
    }

    #[test]
    fn unknown_source_record_is_ready_and_supplies_switches() {
        let temp = TempDir::new("ready");
        let data = b"MZ fake victory runtime";
        write_runtime(temp.path(), data);
        let manifest = manifest_for(temp.path(), data, "d3d12");
        write_manifest(temp.path(), &manifest);
        let status = inspect(temp.path(), Some("d3d12"), false);
        assert!(status.is_ready(), "{}", status.detail());
        let environment = status.environment();
        assert_eq!(environment.get("VICTORY_SKIP_BUILD").unwrap(), "1");
        assert_eq!(
            environment.get("VICTORY_RUNTIME_TARGET_DIR").unwrap(),
            &temp.path().join("target").to_string_lossy().into_owned()
        );
        assert_eq!(
            status.verified_executable_sha256(),
            Some(manifest.executable_sha256)
        );
    }

    #[test]
    fn changed_executable_schema_host_and_diagnostics_are_reported() {
        let temp = TempDir::new("inspect");
        let data = b"MZ fake victory runtime";
        write_runtime(temp.path(), data);
        let manifest = manifest_for(temp.path(), data, "d3d12");
        write_manifest(temp.path(), &manifest);
        fs::write(
            temp.path()
                .join("target/x86_64-pc-windows-gnullvm/release/victory.exe"),
            b"MZ changed",
        )
        .unwrap();
        assert!(matches!(
            inspect(temp.path(), None, false),
            RuntimeStatus::Stale(ref reason) if reason.contains("size")
        ));
        let mut invalid = manifest.clone();
        invalid.version = 5;
        write_manifest(temp.path(), &invalid);
        assert!(matches!(
            inspect(temp.path(), None, false),
            RuntimeStatus::Invalid(ref reason) if reason.contains("version")
        ));
        let mut other_host = manifest.clone();
        other_host.host = "metal".to_owned();
        write_manifest(temp.path(), &other_host);
        assert!(matches!(
            inspect(temp.path(), Some("d3d12"), false),
            RuntimeStatus::Invalid(ref reason) if reason.contains("metal")
        ));
        write_manifest(temp.path(), &manifest);
        assert!(matches!(
            inspect(temp.path(), None, true),
            RuntimeStatus::Invalid(ref reason) if reason.contains("diagnostics")
        ));
    }

    #[test]
    fn symlinked_target_outside_checkout_is_invalid() {
        let temp = TempDir::new("symlink");
        let outside = TempDir::new("outside");
        let root = temp.path();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), root.join("target")).unwrap();
        let manifest = RuntimeManifest {
            version: MANIFEST_SCHEMA_VERSION,
            target: RUNTIME_TARGET.to_owned(),
            host: "d3d12".to_owned(),
            diagnostics: false,
            target_dir: root.join("target").to_string_lossy().into_owned(),
            executable: "x86_64-pc-windows-gnullvm/release/victory.exe".to_owned(),
            executable_bytes: 1,
            executable_sha256: crate::hash::sha256_bytes(b"x"),
            executable_modified_at: 0,
            d3d12_sha256: None,
            dxgi_sha256: None,
            source_head: "unknown".to_owned(),
            worktree_sha256: "unknown".to_owned(),
            worktree_stamp: "unknown".to_owned(),
            built_at: "2026-12-07T00:00:00Z".to_owned(),
        };
        write_manifest(root, &manifest);
        assert!(matches!(
            inspect(root, None, false),
            RuntimeStatus::Invalid(ref reason) if reason.contains("outside")
        ));
    }
}
