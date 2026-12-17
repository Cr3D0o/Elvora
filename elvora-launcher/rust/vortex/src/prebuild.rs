//! Host-pipeline prebuild file integrity: library seal verification and verified backup copies.
//!
//! The launcher keeps the policy and the UI. The byte-level checks live here so the seal reader
//! and the backup digest have one implementation.

use crate::hash::file_size_and_sha256;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

/// The live host library is capped at 4 GiB by its seal reader.
pub const LIBRARY_MAX_BYTES: u64 = 4 << 30;
/// The selected scope is exactly one shader archive, capped at 1 GiB.
pub const PACK_MAX_BYTES: u64 = 1 << 30;
/// The manifest selection text shares the manifest store's 8 MiB bound.
pub const MANIFEST_TEXT_MAX_BYTES: u64 = 8 << 20;
/// The app-owned marker that blocks a complete prebuilt claim after a partial prebuild.
pub const PARTIAL_MARKER_RELATIVE: &str = "pipelines/prebuild-partial.txt";
pub const PARTIAL_MARKER_MAX_BYTES: u64 = 4 << 10;
const MANIFEST_SCHEMA_VERSION: i64 = 1;
const MINIMUM_WARM_KEYS: usize = 200;
/// The small pipeline indexes share the launcher's 16 MiB evidence bound.
pub const INDEX_MAX_BYTES: u64 = 16 << 20;

const BACKUP_NAMES: [&str; 4] = [
    "host-pipelines.bin",
    "prebuilt-pipelines.txt",
    "host-pipelines.next",
    "early-pipelines.txt",
];

/// One verified backup copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupFile {
    pub path: String,
    pub bytes: i64,
    pub sha256: String,
}

/// The verified copies made before a prebuild starts. Missing source files stay `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrebuildBackup {
    pub host_library: Option<BackupFile>,
    pub prebuilt_index: Option<BackupFile>,
    pub pending_next: Option<BackupFile>,
    pub early_pipelines: Option<BackupFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    Failed(String),
    VerificationFailed(String),
}

#[derive(Debug, Clone, Deserialize)]
pub struct ValidateRequest {
    pub version: i64,
    pub truncated: bool,
    #[serde(rename = "titleID")]
    pub title_id: String,
    pub build: String,
    pub identity: String,
    pub mode: String,
    pub keys: Vec<String>,
    pub text: String,
    #[serde(rename = "manifestURL")]
    pub manifest_url: String,
    #[serde(rename = "packRoot")]
    pub pack_root: String,
    pub source: String,
    #[serde(rename = "cacheIdentity")]
    pub cache_identity: String,
    #[serde(rename = "cacheTitleID")]
    pub cache_title_id: String,
    #[serde(rename = "cacheBuild")]
    pub cache_build: String,
    #[serde(rename = "requestedMode")]
    pub requested_mode: String,
}

enum ManifestFieldError {
    VersionUnsupported(i64),
    Truncated,
    IdentityMismatch,
    ModeMismatch(String, String),
    BuildMismatch(String, String),
    TextMismatch,
}

/// The manifest schema, identity, mode, build and exact selection-file contract shared by the
/// prebuild and warm preflight paths. Key counts and the truncated rule stay with each caller.
fn check_manifest_fields(
    request: &ValidateRequest,
    reject_truncated: bool,
) -> Result<(), ManifestFieldError> {
    if request.version != MANIFEST_SCHEMA_VERSION {
        return Err(ManifestFieldError::VersionUnsupported(request.version));
    }
    if reject_truncated && request.truncated {
        return Err(ManifestFieldError::Truncated);
    }
    if request.identity != request.cache_identity || request.title_id != request.cache_title_id {
        return Err(ManifestFieldError::IdentityMismatch);
    }
    if request.mode != request.requested_mode {
        return Err(ManifestFieldError::ModeMismatch(
            request.mode.clone(),
            request.requested_mode.clone(),
        ));
    }
    if !request.build.is_empty() && request.build != request.cache_build {
        return Err(ManifestFieldError::BuildMismatch(
            request.build.clone(),
            request.cache_build.clone(),
        ));
    }
    let manifest_path = Path::new(&request.manifest_url);
    let manifest_ok = fs::metadata(manifest_path)
        .ok()
        .filter(|metadata| metadata.len() <= MANIFEST_TEXT_MAX_BYTES)
        .and_then(|_| fs::read(manifest_path).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|text| text == request.text);
    if !manifest_ok {
        return Err(ManifestFieldError::TextMismatch);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarmValidateError {
    Empty,
    TooFewKeys(usize),
    UnsupportedVersion(i64),
    ManifestIdentityMismatch,
    ManifestModeMismatch(String, String),
    ManifestBuildMismatch(String, String),
    TextMismatch,
}

/// Validates a warm selection. A truncated first-pass manifest is valid for warm because its
/// keys are already bounded; warm requires at least 200 keys.
pub fn validate_warm(request: &ValidateRequest) -> Result<(), WarmValidateError> {
    if request.keys.is_empty() {
        return Err(WarmValidateError::Empty);
    }
    if request.keys.len() < MINIMUM_WARM_KEYS {
        return Err(WarmValidateError::TooFewKeys(request.keys.len()));
    }
    check_manifest_fields(request, false).map_err(|error| match error {
        ManifestFieldError::VersionUnsupported(version) => {
            WarmValidateError::UnsupportedVersion(version)
        }
        ManifestFieldError::Truncated => unreachable!("warm does not reject truncated manifests"),
        ManifestFieldError::IdentityMismatch => WarmValidateError::ManifestIdentityMismatch,
        ManifestFieldError::ModeMismatch(recorded, requested) => {
            WarmValidateError::ManifestModeMismatch(recorded, requested)
        }
        ManifestFieldError::BuildMismatch(recorded, current) => {
            WarmValidateError::ManifestBuildMismatch(recorded, current)
        }
        ManifestFieldError::TextMismatch => WarmValidateError::TextMismatch,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidateError {
    ManifestVersionUnsupported(i64),
    ManifestTruncated,
    ManifestIdentityMismatch,
    ManifestModeMismatch(String, String),
    ManifestBuildMismatch(String, String),
    TextMismatch,
    Empty,
    PackNotRegular(String),
    PackEmpty(String),
    PackTooLarge(u64, u64),
    PackSymlinkDirectory(String),
    PackOutsideSource(String),
}

pub fn partial_marker_path(cache: &Path) -> PathBuf {
    cache.join("pipelines").join("prebuild-partial.txt")
}

/// Reads the partial-prebuild marker's fingerprint. The marker's presence is the safety gate;
/// a missing, symlinked, non-regular, oversized or empty marker returns `None`.
pub fn read_partial_marker(cache: &Path) -> Option<String> {
    let path = partial_marker_path(cache);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > PARTIAL_MARKER_MAX_BYTES
    {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let fingerprint = text.trim();
    (!fingerprint.is_empty()).then(|| fingerprint.to_owned())
}

/// Writes the exact manifest fingerprint that failed, replacing the marker atomically.
pub fn write_partial_marker(cache: &Path, fingerprint: &str) -> io::Result<()> {
    let path = partial_marker_path(cache);
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the marker has no parent"))?;
    fs::create_dir_all(parent)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(
        ".prebuild-partial-{}-{nanos}.tmp",
        std::process::id()
    ));
    let write_result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(fingerprint.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp, &path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

/// Removes the partial-prebuild marker if it exists. A missing marker is already clear.
pub fn clear_partial_marker(cache: &Path) -> io::Result<()> {
    let path = partial_marker_path(cache);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn is_symbolic_link(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            other => output.push(other.as_os_str()),
        }
    }
    output
}

fn resolve(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize_lexical(path))
}

/// Finds the original dump's `shaders.rpf`: a regular, non-symlink archive at the dump root or
/// under `Game/`. A symlinked root, executable, `Game` folder or archive is rejected, and a
/// canonical-folder check keeps a symlinked ancestor from making an outside archive look local.
pub fn pack_root(source: &Path) -> Option<PathBuf> {
    let folder = source.parent()?;
    if is_symbolic_link(folder) || is_symbolic_link(source) {
        return None;
    }
    let game = folder.join("Game");
    if is_symbolic_link(&game) {
        return None;
    }
    let resolved_source = resolve(folder);
    let resolved_game = resolve(&game);
    for archive in [folder.join("shaders.rpf"), game.join("shaders.rpf")] {
        let Ok(metadata) = fs::symlink_metadata(&archive) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        let size = metadata.len();
        if size == 0 || size > PACK_MAX_BYTES {
            continue;
        }
        let Some(archive_folder) = archive.parent() else {
            continue;
        };
        let resolved_archive = resolve(archive_folder);
        if resolved_archive == resolved_source || resolved_archive == resolved_game {
            return Some(archive);
        }
    }
    None
}

/// Validates the exact manifest, its selection text and the one selected pack archive before a
/// runtime process starts. Returns the pack size in bytes.
pub fn validate(request: &ValidateRequest) -> Result<i64, ValidateError> {
    check_manifest_fields(request, true).map_err(|error| match error {
        ManifestFieldError::VersionUnsupported(version) => {
            ValidateError::ManifestVersionUnsupported(version)
        }
        ManifestFieldError::Truncated => ValidateError::ManifestTruncated,
        ManifestFieldError::IdentityMismatch => ValidateError::ManifestIdentityMismatch,
        ManifestFieldError::ModeMismatch(recorded, requested) => {
            ValidateError::ManifestModeMismatch(recorded, requested)
        }
        ManifestFieldError::BuildMismatch(recorded, current) => {
            ValidateError::ManifestBuildMismatch(recorded, current)
        }
        ManifestFieldError::TextMismatch => ValidateError::TextMismatch,
    })?;
    if request.keys.is_empty() {
        return Err(ValidateError::Empty);
    }
    let pack = Path::new(&request.pack_root);
    let pack_text = request.pack_root.clone();
    // Old Swift checked `isRegularFile` first, which is false for a symlink on macOS, so a
    // symlinked pack stays classified as not regular.
    let pack_metadata = match fs::symlink_metadata(pack) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => metadata,
        _ => return Err(ValidateError::PackNotRegular(pack_text)),
    };
    let bytes = pack_metadata.len();
    if bytes == 0 {
        return Err(ValidateError::PackEmpty(pack_text));
    }
    if bytes > PACK_MAX_BYTES {
        return Err(ValidateError::PackTooLarge(bytes, PACK_MAX_BYTES));
    }
    let source = Path::new(&request.source);
    let source_folder = source.parent().unwrap_or(Path::new(""));
    let archive_folder = pack.parent().unwrap_or(Path::new(""));
    let game_folder = source_folder.join("Game");
    if is_symbolic_link(source)
        || is_symbolic_link(source_folder)
        || is_symbolic_link(archive_folder)
        || is_symbolic_link(&game_folder)
    {
        return Err(ValidateError::PackSymlinkDirectory(pack_text));
    }
    let resolved_source = resolve(source_folder);
    let resolved_archive = resolve(archive_folder);
    let resolved_game = resolve(&game_folder);
    if resolved_archive != resolved_source && resolved_archive != resolved_game {
        return Err(ValidateError::PackOutsideSource(pack_text));
    }
    Ok(i64::try_from(bytes).unwrap_or(i64::MAX))
}

/// Checks the runtime's host-pipeline library seal and FNV-1a checksum.
///
/// `VPL1` stores the checksum at bytes 4..12 and hashes from byte 12. `VPL2` stores it at bytes
/// 8..16 and hashes from byte 16. A missing, empty, non-regular or oversized file is invalid.
pub fn verify_library(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > LIBRARY_MAX_BYTES {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0_u8; 16];
    let mut count = 0_usize;
    while count < header.len() {
        match file.read(&mut header[count..]) {
            Ok(0) => break,
            Ok(read) => count += read,
            Err(_) => return false,
        }
    }
    if count < 12 {
        return false;
    }
    let (data_start, stored) = if &header[..4] == b"VPL2" && count >= 16 {
        let mut bytes = [0_u8; 8];
        bytes.copy_from_slice(&header[8..16]);
        (16_u64, u64::from_le_bytes(bytes))
    } else if &header[..4] == b"VPL1" {
        let mut bytes = [0_u8; 8];
        bytes.copy_from_slice(&header[4..12]);
        (12_u64, u64::from_le_bytes(bytes))
    } else {
        return false;
    };
    if file.seek(SeekFrom::Start(data_start)).is_err() {
        return false;
    }
    let mut remaining = metadata.len() - data_start;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut buffer = vec![0_u8; 1 << 20];
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        match file.read(&mut buffer[..want]) {
            Ok(0) => return false,
            Ok(read) => {
                for &byte in &buffer[..read] {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
                }
                remaining -= read as u64;
            }
            Err(_) => return false,
        }
    }
    hash == stored
}

/// Copies the four app-owned pipeline files into `folder`, hashes each copy twice and returns the
/// verified paths, sizes and SHA-256 digests. Missing sources are skipped; the originals are never
/// changed or deleted.
pub fn backup(cache: &Path, folder: &Path) -> Result<PrebuildBackup, BackupError> {
    fs::create_dir_all(folder).map_err(|error| BackupError::Failed(error.to_string()))?;
    let pipelines = cache.join("pipelines");
    let mut backup = PrebuildBackup::default();
    for name in BACKUP_NAMES {
        let source = pipelines.join(name);
        let cap = if name == "host-pipelines.bin" {
            LIBRARY_MAX_BYTES
        } else {
            INDEX_MAX_BYTES
        };
        let metadata = match fs::symlink_metadata(&source) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(BackupError::Failed(error.to_string())),
        };
        // A symlink is never a regular app-owned file, even when its target is one.
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.len() > cap
            || (name == "host-pipelines.bin" && metadata.len() == 0)
        {
            return Err(BackupError::Failed(format!(
                "{name} is not a regular file within {cap} bytes"
            )));
        }
        let destination = folder.join(name);
        let mut input =
            File::open(&source).map_err(|error| BackupError::Failed(error.to_string()))?;
        // `create_new` refuses an existing file or symlink, so a backup can never overwrite a
        // previous copy or follow a planted link outside the backup folder.
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
            .map_err(|error| BackupError::Failed(error.to_string()))?;
        if let Err(error) = io::copy(&mut input, &mut output) {
            let _ = fs::remove_file(&destination);
            return Err(BackupError::Failed(error.to_string()));
        }
        drop(output);
        if let Err(error) = fs::set_permissions(&destination, metadata.permissions()) {
            let _ = fs::remove_file(&destination);
            return Err(BackupError::Failed(error.to_string()));
        }
        let destination_text = destination.to_string_lossy().into_owned();
        let (bytes, digest) = file_size_and_sha256(&destination)
            .map_err(|_| BackupError::Failed(format!("cannot read {destination_text}")))?;
        let (bytes_again, digest_again) = file_size_and_sha256(&destination)
            .map_err(|_| BackupError::Failed(format!("cannot read {destination_text}")))?;
        if bytes != bytes_again || digest != digest_again {
            return Err(BackupError::VerificationFailed(destination_text));
        }
        let entry = BackupFile {
            path: destination_text,
            bytes,
            sha256: digest,
        };
        match name {
            "host-pipelines.bin" => backup.host_library = Some(entry),
            "prebuilt-pipelines.txt" => backup.prebuilt_index = Some(entry),
            "early-pipelines.txt" => backup.early_pipelines = Some(entry),
            _ => backup.pending_next = Some(entry),
        }
    }
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_folder(name: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "elvora-prebuild-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn sealed(version: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &byte in payload {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
        let mut bytes = Vec::new();
        bytes.extend_from_slice(version);
        if version == b"VPL2" {
            bytes.extend_from_slice(&[0_u8; 4]);
        }
        bytes.extend_from_slice(&hash.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn validate_request(source: &Path, pack: &Path, manifest_url: &Path) -> ValidateRequest {
        let first = "a".repeat(32);
        let second = "b".repeat(32);
        ValidateRequest {
            version: 1,
            truncated: false,
            title_id: "XBXF944C".into(),
            build: "1.0".into(),
            identity: "identity".into(),
            mode: "checkout".into(),
            keys: vec![first.clone(), second.clone()],
            text: format!("{first}\n{second}\n"),
            manifest_url: manifest_url.to_string_lossy().into_owned(),
            pack_root: pack.to_string_lossy().into_owned(),
            source: source.to_string_lossy().into_owned(),
            cache_identity: "identity".into(),
            cache_title_id: "XBXF944C".into(),
            cache_build: "1.0".into(),
            requested_mode: "checkout".into(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn pack_root_prefers_a_real_game_archive_and_rejects_symlinks() {
        use std::os::unix::fs::symlink;

        let folder = temp_folder("pack-root");
        let source = folder.join("game.exe");
        let game = folder.join("Game");
        let real = game.join("shaders.rpf");
        let stage = folder.join("shaders.rpf");
        fs::write(&source, b"exe").unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(&real, b"pack").unwrap();
        symlink(&real, &stage).unwrap();
        assert_eq!(pack_root(&source), Some(real.clone()));
        fs::remove_file(&stage).unwrap();
        fs::write(&stage, b"pack").unwrap();
        assert_eq!(pack_root(&source), Some(stage.clone()));
        fs::remove_file(&stage).unwrap();

        let outside = temp_folder("pack-outside");
        let outside_pack = outside.join("shaders.rpf");
        fs::write(&outside_pack, b"pack").unwrap();
        fs::remove_dir_all(&game).unwrap();
        symlink(&outside, &game).unwrap();
        assert_eq!(pack_root(&source), None);
        fs::remove_file(&game).unwrap();
        fs::create_dir(&game).unwrap();
        symlink(&outside_pack, game.join("shaders.rpf")).unwrap();
        assert_eq!(pack_root(&source), None);
        let _ = fs::remove_dir_all(&folder);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn validate_requires_the_exact_manifest_and_a_bounded_pack() {
        let folder = temp_folder("validate");
        let source = folder.join("game.exe");
        let pack = folder.join("shaders.rpf");
        let game = folder.join("Game");
        let game_pack = game.join("shaders.rpf");
        let manifest_url = folder.join("manifest.txt");
        fs::write(&source, b"exe").unwrap();
        fs::write(&pack, b"pack").unwrap();
        fs::create_dir(&game).unwrap();
        fs::write(&game_pack, b"pack").unwrap();
        let request = validate_request(&source, &pack, &manifest_url);
        fs::write(&manifest_url, &request.text).unwrap();
        assert_eq!(validate(&request), Ok(4));
        let game_request = validate_request(&source, &game_pack, &manifest_url);
        assert_eq!(validate(&game_request), Ok(4));

        let mut wrong = validate_request(&source, &pack, &manifest_url);
        wrong.identity = "other".into();
        assert_eq!(
            validate(&wrong),
            Err(ValidateError::ManifestIdentityMismatch)
        );
        let mut wrong = validate_request(&source, &pack, &manifest_url);
        wrong.mode = "optimised".into();
        assert_eq!(
            validate(&wrong),
            Err(ValidateError::ManifestModeMismatch(
                "optimised".into(),
                "checkout".into()
            ))
        );
        let mut wrong = validate_request(&source, &pack, &manifest_url);
        wrong.truncated = true;
        assert_eq!(validate(&wrong), Err(ValidateError::ManifestTruncated));
        let mut wrong = validate_request(&source, &pack, &manifest_url);
        wrong.version = 99;
        assert_eq!(
            validate(&wrong),
            Err(ValidateError::ManifestVersionUnsupported(99))
        );
        let mut wrong = validate_request(&source, &pack, &manifest_url);
        wrong.text = "other\n".into();
        assert_eq!(validate(&wrong), Err(ValidateError::TextMismatch));
        let mut wrong = validate_request(&source, &pack, &manifest_url);
        wrong.keys.clear();
        assert_eq!(validate(&wrong), Err(ValidateError::Empty));
        let mut wrong = validate_request(&source, &folder, &manifest_url);
        wrong.pack_root = folder.to_string_lossy().into_owned();
        assert!(matches!(
            validate(&wrong),
            Err(ValidateError::PackNotRegular(_))
        ));
        fs::write(folder.join("empty.rpf"), b"").unwrap();
        let empty_request = validate_request(&source, &folder.join("empty.rpf"), &manifest_url);
        assert!(matches!(
            validate(&empty_request),
            Err(ValidateError::PackEmpty(_))
        ));
        let huge = folder.join("huge.rpf");
        File::create(&huge)
            .unwrap()
            .set_len(PACK_MAX_BYTES + 1)
            .unwrap();
        let huge_request = validate_request(&source, &huge, &manifest_url);
        assert_eq!(
            validate(&huge_request),
            Err(ValidateError::PackTooLarge(
                PACK_MAX_BYTES + 1,
                PACK_MAX_BYTES
            ))
        );
        let outside = temp_folder("validate-outside");
        let outside_pack = outside.join("shaders.rpf");
        fs::write(&outside_pack, b"pack").unwrap();
        let outside_request = validate_request(&source, &outside_pack, &manifest_url);
        assert!(matches!(
            validate(&outside_request),
            Err(ValidateError::PackOutsideSource(_))
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let linked = folder.join("link.rpf");
            symlink(&pack, &linked).unwrap();
            let link_request = validate_request(&source, &linked, &manifest_url);
            assert!(matches!(
                validate(&link_request),
                Err(ValidateError::PackNotRegular(_))
            ));
        }
        let _ = fs::remove_dir_all(&folder);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn warm_validation_requires_two_hundred_keys_and_allows_truncation() {
        let folder = temp_folder("warm-validate");
        let manifest_url = folder.join("manifest.txt");
        let mut request =
            validate_request(&folder.join("exe"), &folder.join("pack"), &manifest_url);
        assert_eq!(
            validate_warm(&request),
            Err(WarmValidateError::TooFewKeys(2))
        );
        request.keys.clear();
        assert_eq!(validate_warm(&request), Err(WarmValidateError::Empty));

        request.keys = (0..200).map(|index| format!("{index:032x}")).collect();
        request.text = format!("{}\n", request.keys.join("\n"));
        fs::write(&manifest_url, &request.text).unwrap();
        assert_eq!(validate_warm(&request), Ok(()));
        request.truncated = true;
        assert_eq!(validate_warm(&request), Ok(()));
        request.version = 2;
        assert_eq!(
            validate_warm(&request),
            Err(WarmValidateError::UnsupportedVersion(2))
        );
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn partial_marker_round_trips_and_rejects_symlinks() {
        let folder = temp_folder("marker");
        let cache = folder.join("cache");
        assert_eq!(read_partial_marker(&cache), None);
        write_partial_marker(&cache, "fingerprint-1").unwrap();
        assert_eq!(read_partial_marker(&cache), Some("fingerprint-1".into()));
        assert!(cache.join("pipelines/prebuild-partial.txt").is_file());
        clear_partial_marker(&cache).unwrap();
        assert_eq!(read_partial_marker(&cache), None);
        clear_partial_marker(&cache).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = folder.join("outside.txt");
            fs::write(&outside, "fingerprint-2\n").unwrap();
            fs::create_dir_all(cache.join("pipelines")).unwrap();
            symlink(&outside, cache.join("pipelines/prebuild-partial.txt")).unwrap();
            assert_eq!(read_partial_marker(&cache), None);
            clear_partial_marker(&cache).unwrap();
            assert!(outside.is_file());
        }
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn verifies_vpl1_and_vpl2_and_rejects_damage() {
        let folder = temp_folder("verify");
        let vpl1 = folder.join("vpl1.bin");
        let vpl2 = folder.join("vpl2.bin");
        let data = sealed(b"VPL1", b"a small library");
        fs::write(&vpl1, &data).unwrap();
        assert!(verify_library(&vpl1));
        let mut damaged = data.clone();
        *damaged.last_mut().unwrap() ^= 0xff;
        fs::write(&vpl1, damaged).unwrap();
        assert!(!verify_library(&vpl1));

        let data = sealed(b"VPL2", b"another library");
        fs::write(&vpl2, &data).unwrap();
        assert!(verify_library(&vpl2));
        fs::write(&vpl2, b"VPL2").unwrap();
        assert!(!verify_library(&vpl2));
        assert!(!verify_library(&folder.join("missing.bin")));
        assert!(!verify_library(&folder));
        let empty = folder.join("empty.bin");
        fs::write(&empty, b"").unwrap();
        assert!(!verify_library(&empty));
        let huge = folder.join("huge.bin");
        File::create(&huge)
            .unwrap()
            .set_len(LIBRARY_MAX_BYTES + 1)
            .unwrap();
        assert!(!verify_library(&huge));
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn backup_copies_hashes_and_keeps_originals() {
        let folder = temp_folder("backup");
        let cache = folder.join("cache");
        let pipelines = cache.join("pipelines");
        let destination = folder.join("backup");
        fs::create_dir_all(&pipelines).unwrap();
        fs::write(pipelines.join("host-pipelines.bin"), b"host-library").unwrap();
        fs::write(pipelines.join("prebuilt-pipelines.txt"), b"index").unwrap();
        fs::write(pipelines.join("host-pipelines.next"), b"pending").unwrap();
        fs::write(pipelines.join("early-pipelines.txt"), b"early-selection").unwrap();
        let backup = backup(&cache, &destination).unwrap();
        let host = backup.host_library.unwrap();
        assert_eq!(host.bytes, 12);
        assert_eq!(host.sha256, crate::hash::sha256_bytes(b"host-library"));
        assert_eq!(backup.prebuilt_index.unwrap().bytes, 5);
        assert_eq!(backup.pending_next.unwrap().bytes, 7);
        assert_eq!(backup.early_pipelines.unwrap().bytes, 15);
        assert!(Path::new(&host.path).exists());
        assert!(pipelines.join("host-pipelines.bin").exists());
        assert!(pipelines.join("prebuilt-pipelines.txt").exists());
        assert!(pipelines.join("early-pipelines.txt").exists());
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn backup_rejects_empty_host_library_and_non_regular_index() {
        let folder = temp_folder("reject");
        let cache = folder.join("cache");
        let pipelines = cache.join("pipelines");
        let destination = folder.join("backup");
        fs::create_dir_all(&pipelines).unwrap();
        fs::write(pipelines.join("host-pipelines.bin"), b"").unwrap();
        assert!(matches!(
            backup(&cache, &destination),
            Err(BackupError::Failed(message)) if message.contains("host-pipelines.bin")
        ));
        fs::remove_file(pipelines.join("host-pipelines.bin")).unwrap();
        fs::create_dir(pipelines.join("prebuilt-pipelines.txt")).unwrap();
        assert!(matches!(
            backup(&cache, &destination),
            Err(BackupError::Failed(message)) if message.contains("prebuilt-pipelines.txt")
        ));
        let _ = fs::remove_dir_all(&folder);
    }

    #[cfg(unix)]
    #[test]
    fn backup_rejects_source_and_destination_symlinks_and_collisions() {
        use std::os::unix::fs::symlink;

        let folder = temp_folder("links");
        let cache = folder.join("cache");
        let pipelines = cache.join("pipelines");
        let destination = folder.join("backup");
        let outside = folder.join("outside.bin");
        fs::create_dir_all(&pipelines).unwrap();
        fs::write(&outside, b"outside").unwrap();

        // A symlinked source is rejected and the target is untouched.
        symlink(&outside, pipelines.join("host-pipelines.bin")).unwrap();
        assert!(matches!(
            backup(&cache, &destination),
            Err(BackupError::Failed(message)) if message.contains("host-pipelines.bin")
        ));
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        fs::remove_file(pipelines.join("host-pipelines.bin")).unwrap();

        // A symlinked destination is rejected and the target is untouched.
        fs::write(pipelines.join("host-pipelines.bin"), b"host-library").unwrap();
        fs::create_dir_all(&destination).unwrap();
        symlink(&outside, destination.join("host-pipelines.bin")).unwrap();
        assert!(matches!(
            backup(&cache, &destination),
            Err(BackupError::Failed(_))
        ));
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        fs::remove_file(destination.join("host-pipelines.bin")).unwrap();

        // An existing destination file is never overwritten.
        fs::write(destination.join("host-pipelines.bin"), b"existing").unwrap();
        assert!(matches!(
            backup(&cache, &destination),
            Err(BackupError::Failed(_))
        ));
        assert_eq!(
            fs::read(destination.join("host-pipelines.bin")).unwrap(),
            b"existing"
        );
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn backup_serializes_camel_case_fields() {
        let value = serde_json::to_value(PrebuildBackup {
            host_library: Some(BackupFile {
                path: "/tmp/host".into(),
                bytes: 12,
                sha256: "abc".into(),
            }),
            ..PrebuildBackup::default()
        })
        .unwrap();
        assert_eq!(value["hostLibrary"]["bytes"], 12);
        assert!(value["prebuiltIndex"].is_null());
    }
}
