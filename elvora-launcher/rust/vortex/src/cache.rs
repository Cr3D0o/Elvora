use crate::hash::{file_size_and_sha256, normalize_sha256, sha256_bytes, sha256_file, FileError};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// One cache identity input, with the launcher's defaults applied by [`compute_identity`].
#[derive(Debug, Clone)]
pub struct CacheIdentityRequest<'a> {
    pub title_id: &'a str,
    pub build: Option<&'a str>,
    pub game: &'a Path,
    pub runtime: &'a Path,
    pub runtime_hash: Option<&'a str>,
    pub host: &'a str,
    pub d3d_metal_version: Option<&'a str>,
    pub profile: &'a Path,
    pub executable_name: Option<&'a str>,
}

/// The identity fields computed from the request. The digest is the cache path component; the
/// individual fields explain why a cache is cold after a runtime, profile or host change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheIdentity {
    #[serde(rename = "titleID")]
    pub title_id: String,
    pub build: String,
    pub game_bytes: i64,
    pub game_hash: String,
    pub runtime_hash: String,
    pub host: String,
    #[serde(rename = "d3dMetalVersion")]
    pub d3d_metal_version: String,
    pub profile_hash: String,
    pub executable_name: String,
    pub digest: String,
    pub driver_identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheIdentityError {
    MissingTitle,
    Unreadable(PathBuf),
    NotAFile(PathBuf),
}

impl From<FileError> for CacheIdentityError {
    fn from(error: FileError) -> Self {
        match error {
            FileError::Unreadable(path) => Self::Unreadable(path),
            FileError::NotAFile(path) => Self::NotAFile(path),
        }
    }
}

fn trimmed_or(value: Option<&str>, fallback: &str) -> String {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

fn validate_regular(path: &Path) -> Result<(), CacheIdentityError> {
    crate::hash::validate_regular_file(path).map_err(Into::into)
}

/// Hashes the title executable, runtime executable and selected profile, then derives the stable
/// cache digest and driver identity. A valid verified runtime SHA-256 skips re-reading that
/// executable, but the runtime path must still name a readable regular file.
pub fn compute_identity(
    request: &CacheIdentityRequest<'_>,
) -> Result<CacheIdentity, CacheIdentityError> {
    let title = request.title_id.trim();
    if title.is_empty() {
        return Err(CacheIdentityError::MissingTitle);
    }

    let (game_bytes, game_hash) = file_size_and_sha256(request.game)?;
    let runtime_hash = match request.runtime_hash.and_then(normalize_sha256) {
        Some(verified) => {
            validate_regular(request.runtime)?;
            verified
        }
        None => sha256_file(request.runtime)?,
    };
    let profile_hash = sha256_file(request.profile)?;

    let build = trimmed_or(request.build, "unknown");
    let host = trimmed_or(Some(request.host), "unknown");
    let d3d_metal_version = trimmed_or(request.d3d_metal_version, "unknown");
    let executable_name = trimmed_or(request.executable_name, "victory.exe");

    let canonical = [
        title.to_owned(),
        build.clone(),
        game_bytes.to_string(),
        game_hash.clone(),
        runtime_hash.clone(),
        host.clone(),
        d3d_metal_version.clone(),
        profile_hash.clone(),
        executable_name.clone(),
    ];
    let digest = sha256_bytes(canonical.join("\0").as_bytes());
    let driver_identity = sha256_bytes(
        [
            host.clone(),
            d3d_metal_version.clone(),
            executable_name.clone(),
        ]
        .join("\0")
        .as_bytes(),
    );

    Ok(CacheIdentity {
        title_id: title.to_owned(),
        build,
        game_bytes,
        game_hash,
        runtime_hash,
        host,
        d3d_metal_version,
        profile_hash,
        executable_name,
        digest,
        driver_identity,
    })
}

/// A display-safe path component: non-alphanumeric characters become `-`, leading and trailing
/// `.`/`-` are removed, and the result is cut to 64 characters. Empty results become `unknown`.
pub fn safe_component(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = mapped.trim_matches(|character| character == '.' || character == '-');
    if trimmed.is_empty() {
        "unknown".to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuarantineError {
    OutsideCacheRoot,
    SymbolicLink,
    Io(String),
}

fn is_symbolic_link(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !cleaned.pop() {
                    cleaned.push(component.as_os_str());
                }
            }
            other => cleaned.push(other.as_os_str()),
        }
    }
    cleaned
}

/// Resolves every existing symlink in the path, then appends the parts that do not exist yet.
/// Foundation leaves a missing trailing component unresolved; this keeps containment checks on
/// one resolved base instead of mixing lexical and resolved paths.
fn canonical_partial(path: &Path) -> std::io::Result<PathBuf> {
    let mut missing: Vec<OsString> = Vec::new();
    let mut current = lexical_normalize(path);
    while !current.exists() {
        let parent = match current.parent() {
            Some(parent) => parent.to_path_buf(),
            None => break,
        };
        if parent == current {
            break;
        }
        if let Some(name) = current.file_name() {
            missing.push(name.to_os_string());
        }
        current = parent;
    }
    let mut resolved = fs::canonicalize(&current)?;
    for component in missing.into_iter().rev() {
        resolved.push(component);
    }
    Ok(lexical_normalize(&resolved))
}

fn is_contained(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

fn safe_path_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('\0')
}

/// Moves one identity directory aside under `<title>/quarantine`. It never deletes and never
/// touches the Wine prefix or the shared driver cache. Returns `None` when the identity directory
/// does not exist. Every path in the chain is resolved so a symlinked root cannot redirect the
/// move outside Elvora's cache.
pub fn quarantine(
    home: &Path,
    safe_title: &str,
    digest: &str,
    short: &str,
    reason: &str,
    now_seconds: i64,
) -> Result<Option<PathBuf>, QuarantineError> {
    if !safe_path_segment(safe_title) || !safe_path_segment(digest) || !safe_path_segment(short) {
        return Err(QuarantineError::OutsideCacheRoot);
    }
    let cache_root = home.join("Library/Caches/Elvora/Victory");
    let title_root = cache_root.join(safe_title);
    let source = title_root.join(digest);
    if is_symbolic_link(&cache_root) || is_symbolic_link(&title_root) {
        return Err(QuarantineError::SymbolicLink);
    }
    match fs::symlink_metadata(&source) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(QuarantineError::Io(error.to_string())),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(QuarantineError::SymbolicLink)
        }
        Ok(_) => {}
    }

    let cache_root_resolved =
        canonical_partial(&cache_root).map_err(|error| QuarantineError::Io(error.to_string()))?;
    let title_root_resolved =
        canonical_partial(&title_root).map_err(|error| QuarantineError::Io(error.to_string()))?;
    let source_resolved =
        canonical_partial(&source).map_err(|error| QuarantineError::Io(error.to_string()))?;
    if !is_contained(&title_root_resolved, &cache_root_resolved)
        || !is_contained(&source_resolved, &title_root_resolved)
    {
        return Err(QuarantineError::OutsideCacheRoot);
    }

    let quarantine_root = title_root.join("quarantine");
    if is_symbolic_link(&quarantine_root) {
        return Err(QuarantineError::SymbolicLink);
    }
    let quarantine_resolved = canonical_partial(&quarantine_root)
        .map_err(|error| QuarantineError::Io(error.to_string()))?;
    if !is_contained(&quarantine_resolved, &title_root_resolved) {
        return Err(QuarantineError::OutsideCacheRoot);
    }

    let stamp = utc_timestamp(now_seconds);
    let reason = safe_component(reason);
    let name = format!("{stamp}-{reason}-{short}");
    fs::create_dir_all(&quarantine_root).map_err(|error| QuarantineError::Io(error.to_string()))?;

    let mut destination = quarantine_root.join(&name);
    let mut suffix = 2;
    while destination.exists() {
        destination = quarantine_root.join(format!("{name}-{suffix}"));
        suffix += 1;
    }
    let destination_resolved =
        canonical_partial(&destination).map_err(|error| QuarantineError::Io(error.to_string()))?;
    if !is_contained(&destination_resolved, &quarantine_resolved)
        || !is_contained(&destination_resolved, &cache_root_resolved)
    {
        return Err(QuarantineError::OutsideCacheRoot);
    }
    fs::rename(&source, &destination).map_err(|error| QuarantineError::Io(error.to_string()))?;
    Ok(Some(destination))
}

/// The app-owned layout for one cache identity. All paths are resolved here so Swift keeps
/// only the value object and the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheLayout {
    pub home: String,
    #[serde(rename = "titleID")]
    pub title_id: String,
    #[serde(rename = "safeTitleID")]
    pub safe_title_id: String,
    pub title_root: String,
    pub identity_root: String,
    #[serde(rename = "cacheURL")]
    pub cache_url: String,
    pub quarantine_root: String,
    #[serde(rename = "driverCacheURL")]
    pub driver_cache_url: String,
    pub windows_cache_path: String,
}

/// The identity and its placement, carried by the launcher plan and the panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheState {
    pub identity: CacheIdentity,
    pub layout: CacheLayout,
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn standardize_absolute(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    lexical_normalize(&absolute)
}

/// Resolves an existing path's symlinks. On macOS Foundation keeps the `/var`, `/tmp` and `/etc`
/// spellings rather than exposing `/private/...`; strip that prefix to match the launcher.
pub(crate) fn resolve_symlinks_path(path: &Path) -> PathBuf {
    let standardized = standardize_absolute(path);
    let Ok(canonical) = fs::canonicalize(&standardized) else {
        return standardized;
    };
    let canonical_text = path_text(&canonical);
    let original_text = path_text(&standardized);
    if !original_text.starts_with("/private/") {
        if let Some(stripped) = canonical_text.strip_prefix("/private") {
            if stripped.starts_with('/') {
                return PathBuf::from(stripped);
            }
        }
    }
    canonical
}

pub(crate) fn standardize_path(path: &Path) -> PathBuf {
    standardize_absolute(path)
}

fn darwin_user_cache_directory(fallback_home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        // _CS_DARWIN_USER_CACHE_DIR is 65538 on macOS.
        const CS_DARWIN_USER_CACHE_DIR: libc::c_int = 65538;
        let size = unsafe { libc::confstr(CS_DARWIN_USER_CACHE_DIR, std::ptr::null_mut(), 0) };
        if size > 0 {
            let mut buffer = vec![0_u8; size];
            let written = unsafe {
                libc::confstr(
                    CS_DARWIN_USER_CACHE_DIR,
                    buffer.as_mut_ptr().cast::<libc::c_char>(),
                    buffer.len(),
                )
            };
            if written > 0 {
                if let Ok(text) = std::str::from_utf8(&buffer[..written.saturating_sub(1)]) {
                    if !text.is_empty() {
                        return PathBuf::from(text);
                    }
                }
            }
        }
    }
    fallback_home.join("Library/Caches")
}

pub fn cache_layout(
    home: &Path,
    title_id: &str,
    identity: &CacheIdentity,
    driver_cache_override: Option<&str>,
) -> CacheLayout {
    let home_path = standardize_absolute(home);
    let safe_title_id = safe_component(title_id);
    let title_root = home_path
        .join("Library/Caches/Elvora/Victory")
        .join(&safe_title_id);
    let identity_root = title_root.join(&identity.digest);
    let cache_url = identity_root.join("cache");
    let quarantine_root = title_root.join("quarantine");
    let driver_cache = match driver_cache_override.filter(|value| !value.is_empty()) {
        Some(value) => standardize_absolute(Path::new(value)),
        None => darwin_user_cache_directory(&home_path)
            .join("d3dm")
            .join(&identity.executable_name),
    };
    let standardized_cache = standardize_absolute(&cache_url);
    let windows_cache_path = format!("Z:{}", path_text(&standardized_cache).replace('/', "\\"));
    CacheLayout {
        home: path_text(&home_path),
        title_id: title_id.to_owned(),
        safe_title_id,
        title_root: path_text(&title_root),
        identity_root: path_text(&identity_root),
        cache_url: path_text(&cache_url),
        quarantine_root: path_text(&quarantine_root),
        driver_cache_url: path_text(&driver_cache),
        windows_cache_path,
    }
}

/// Builds the cache state from the original game executable. The title falls back to the source
/// folder name when the caller has no real identifier.
#[allow(clippy::too_many_arguments)]
pub fn cache_state(
    title_id: Option<&str>,
    build: Option<&str>,
    source: &Path,
    runtime: &Path,
    runtime_hash: Option<&str>,
    host: &str,
    d3d_metal_version: Option<&str>,
    profile: &Path,
    executable_name: Option<&str>,
    home: &Path,
    driver_cache_override: Option<&str>,
) -> Result<CacheState, CacheIdentityError> {
    let resolved_source = resolve_symlinks_path(source);
    let resolved_runtime = resolve_symlinks_path(runtime);
    let resolved_profile = resolve_symlinks_path(profile);
    let requested = title_id.unwrap_or("").trim().to_owned();
    let fallback = resolved_source
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_owned();
    let title = if requested.is_empty() {
        if fallback.is_empty() {
            "unknown".to_owned()
        } else {
            fallback
        }
    } else {
        requested
    };
    let identity = compute_identity(&CacheIdentityRequest {
        title_id: &title,
        build,
        game: &resolved_source,
        runtime: &resolved_runtime,
        runtime_hash,
        host,
        d3d_metal_version,
        profile: &resolved_profile,
        executable_name,
    })?;
    let layout = cache_layout(home, &title, &identity, driver_cache_override);
    Ok(CacheState { identity, layout })
}

/// Formats Unix seconds as UTC `yyyyMMdd-HHmmss`, matching the launcher's quarantine stamp.
pub fn utc_timestamp(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        day_seconds / 3_600,
        (day_seconds % 3_600) / 60,
        day_seconds % 60
    )
}

/// Howard Hinnant's civil-from-days algorithm, with day 0 at 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        year + i64::from(month <= 2),
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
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
                "elvora-vortex-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create temp folder");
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

    fn ident_paths(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let game = root.join("game/game_scarlett_master.exe");
        let runtime = root.join("checkout/target/release/victory.exe");
        let profile = root.join("checkout/tools/macos/sets/16gb.txt");
        fs::create_dir_all(game.parent().unwrap()).unwrap();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::create_dir_all(profile.parent().unwrap()).unwrap();
        fs::write(&game, b"MZ-title").unwrap();
        fs::write(&runtime, b"MZ-runtime").unwrap();
        fs::write(&profile, b"VICTORY_OUTPUT=1280x720\n").unwrap();
        (game, runtime, profile)
    }

    #[test]
    fn identity_matches_the_canonical_swift_digest() {
        let temp = TempDir::new("identity");
        let (game, runtime, profile) = ident_paths(temp.path());
        let identity = compute_identity(&CacheIdentityRequest {
            title_id: " PPSA01234 ",
            build: Some(" 01.002.000 "),
            game: &game,
            runtime: &runtime,
            runtime_hash: None,
            host: "d3d12",
            d3d_metal_version: Some("4.0b3"),
            profile: &profile,
            executable_name: None,
        })
        .expect("identity");
        assert_eq!(identity.title_id, "PPSA01234");
        assert_eq!(identity.build, "01.002.000");
        assert_eq!(identity.game_bytes, 8);
        assert_eq!(
            identity.game_hash,
            "1e3807560325e31800a6b5f2dc5b4f7d0446031f3cacda779b82ca67789efb89"
        );
        assert_eq!(
            identity.runtime_hash,
            "8003ab3337ce43ed2da80d9d9de2ad816f1f7e3ec4a3e94cbd2e1dcb2dd60e1a"
        );
        assert_eq!(
            identity.profile_hash,
            "c6327262cb796624b4a940704bcf4f7af81ffa41c832acf36826ab21ac96c996"
        );
        assert_eq!(identity.executable_name, "victory.exe");
        assert_eq!(
            identity.digest,
            "f367de7d50bd66f6c9f3453cfbf634e996d9ea4b713e2564f1d85519bd102281"
        );
        assert_eq!(
            identity.driver_identity,
            "6a3d990f95d975a2086c70a97d0c471df6a0bd984b4b8568609fa055f1bff989"
        );
    }

    #[test]
    fn valid_verified_hash_is_reused_case_insensitively_and_invalid_falls_back() {
        let temp = TempDir::new("verified");
        let (game, runtime, profile) = ident_paths(temp.path());
        let hash = "8003AB3337CE43ED2DA80D9D9DE2AD816F1F7E3EC4A3E94CBD2E1DCB2DD60E1A";
        let verified = compute_identity(&CacheIdentityRequest {
            title_id: "PPSA01234",
            build: None,
            game: &game,
            runtime: &runtime,
            runtime_hash: Some(hash),
            host: "d3d12",
            d3d_metal_version: None,
            profile: &profile,
            executable_name: None,
        })
        .unwrap();
        assert_eq!(verified.runtime_hash, hash.to_ascii_lowercase());
        assert_eq!(verified.build, "unknown");
        assert_eq!(verified.d3d_metal_version, "unknown");

        let fallback = compute_identity(&CacheIdentityRequest {
            title_id: "PPSA01234",
            build: None,
            game: &game,
            runtime: &runtime,
            runtime_hash: Some("not-a-sha256"),
            host: "d3d12",
            d3d_metal_version: None,
            profile: &profile,
            executable_name: None,
        })
        .unwrap();
        assert_eq!(fallback.runtime_hash, verified.runtime_hash);

        fs::remove_file(&runtime).unwrap();
        assert_eq!(
            compute_identity(&CacheIdentityRequest {
                title_id: "PPSA01234",
                build: None,
                game: &game,
                runtime: &runtime,
                runtime_hash: Some(hash),
                host: "d3d12",
                d3d_metal_version: None,
                profile: &profile,
                executable_name: None,
            }),
            Err(CacheIdentityError::Unreadable(runtime.clone()))
        );
    }

    #[test]
    fn missing_title_and_directory_inputs_are_reported() {
        let temp = TempDir::new("errors");
        let (game, runtime, profile) = ident_paths(temp.path());
        let request = CacheIdentityRequest {
            title_id: "   ",
            build: None,
            game: &game,
            runtime: &runtime,
            runtime_hash: None,
            host: "d3d12",
            d3d_metal_version: None,
            profile: &profile,
            executable_name: None,
        };
        assert_eq!(
            compute_identity(&request),
            Err(CacheIdentityError::MissingTitle)
        );
        assert_eq!(
            compute_identity(&CacheIdentityRequest {
                title_id: "PPSA01234",
                game: temp.path(),
                ..request
            }),
            Err(CacheIdentityError::NotAFile(temp.path().to_path_buf()))
        );
    }

    #[test]
    fn sha256_file_streams_large_files() {
        let temp = TempDir::new("hash");
        let big = temp.path().join("big.bin");
        let bytes: Vec<u8> = (0..2_500_000_u32)
            .map(|value| (value % 251) as u8)
            .collect();
        fs::write(&big, &bytes).unwrap();
        assert_eq!(sha256_file(&big).unwrap(), sha256_bytes(&bytes));
        assert_eq!(normalize_sha256(" ABCD "), None);
        assert_eq!(normalize_sha256(&"AB".repeat(32)), Some("ab".repeat(32)));
    }

    #[test]
    fn utc_timestamp_matches_known_dates() {
        assert_eq!(utc_timestamp(0), "19700101-000000");
        assert_eq!(utc_timestamp(1_700_000_000), "20231114-221320");
        assert_eq!(utc_timestamp(951_782_400), "20000229-000000");
    }

    #[test]
    fn quarantine_moves_only_the_identity_directory_and_keeps_its_bytes() {
        let temp = TempDir::new("quarantine");
        let home = temp.path();
        let digest = "a".repeat(64);
        let source = home
            .join("Library/Caches/Elvora/Victory/PPSA01234")
            .join(&digest);
        let cache_file = source.join("cache/pipelines/host-pipelines.bin");
        fs::create_dir_all(cache_file.parent().unwrap()).unwrap();
        fs::write(&cache_file, [7_u8; 4_096]).unwrap();
        let prefix_file = home.join("prefix/drive_c/save.dat");
        fs::create_dir_all(prefix_file.parent().unwrap()).unwrap();
        fs::write(&prefix_file, b"save").unwrap();

        let destination = quarantine(
            home,
            "PPSA01234",
            &digest,
            "aaaaaaaaaaaaaaaa",
            "test reason",
            1_700_000_000,
        )
        .unwrap()
        .expect("moved");
        assert_eq!(
            destination.file_name().unwrap().to_string_lossy(),
            "20231114-221320-test-reason-aaaaaaaaaaaaaaaa"
        );
        assert!(destination
            .starts_with(home.join("Library/Caches/Elvora/Victory/PPSA01234/quarantine")));
        assert!(!source.exists());
        assert_eq!(
            fs::read(destination.join("cache/pipelines/host-pipelines.bin")).unwrap(),
            vec![7_u8; 4_096]
        );
        assert_eq!(fs::read(prefix_file).unwrap(), b"save");
    }

    #[test]
    fn quarantine_without_a_cache_does_nothing_and_collisions_get_a_suffix() {
        let temp = TempDir::new("collision");
        let home = temp.path();
        assert_eq!(
            quarantine(
                home,
                "PPSA01234",
                &"a".repeat(64),
                "aaaaaaaaaaaaaaaa",
                "user",
                1_700_000_000
            ),
            Ok(None)
        );
        assert!(!home
            .join("Library/Caches/Elvora/Victory/PPSA01234/quarantine")
            .exists());

        let source = home
            .join("Library/Caches/Elvora/Victory/PPSA01234")
            .join("a".repeat(64));
        let quarantine_root = source.parent().unwrap().join("quarantine");
        let existing = quarantine_root.join("20231114-221320-user-aaaaaaaaaaaaaaaa");
        fs::create_dir_all(&existing).unwrap();
        fs::create_dir_all(source.join("cache")).unwrap();
        fs::write(source.join("cache/keep.bin"), b"keep").unwrap();
        let destination = quarantine(
            home,
            "PPSA01234",
            &"a".repeat(64),
            "aaaaaaaaaaaaaaaa",
            "user",
            1_700_000_000,
        )
        .unwrap()
        .expect("moved");
        assert_eq!(
            destination.file_name().unwrap().to_string_lossy(),
            "20231114-221320-user-aaaaaaaaaaaaaaaa-2"
        );
        assert_eq!(
            fs::read(destination.join("cache/keep.bin")).unwrap(),
            b"keep"
        );
    }

    #[cfg(unix)]
    #[test]
    fn quarantine_allows_a_linked_home_but_refuses_symlinked_cache_parts() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("links");
        let real_home = temp.path().join("real-home");
        let linked_home = temp.path().join("linked-home");
        fs::create_dir_all(&real_home).unwrap();
        symlink(&real_home, &linked_home).unwrap();
        let digest = "b".repeat(64);
        let source = real_home
            .join("Library/Caches/Elvora/Victory/PPSA01234")
            .join(&digest);
        fs::create_dir_all(source.join("cache")).unwrap();
        fs::write(source.join("cache/keep.bin"), b"linked").unwrap();
        let moved = quarantine(
            &linked_home,
            "PPSA01234",
            &digest,
            "bbbbbbbbbbbbbbbb",
            "linked home",
            1_700_000_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(fs::read(moved.join("cache/keep.bin")).unwrap(), b"linked");

        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"outside").unwrap();
        let title_root = real_home.join("Library/Caches/Elvora/Victory/PPSA01234");
        fs::remove_dir_all(&title_root).unwrap();
        symlink(&outside, &title_root).unwrap();
        assert_eq!(
            quarantine(
                &real_home,
                "PPSA01234",
                &digest,
                "bbbbbbbbbbbbbbbb",
                "user",
                1_700_000_000
            ),
            Err(QuarantineError::SymbolicLink)
        );
        assert!(outside.join("keep.txt").exists());

        fs::remove_file(&title_root).unwrap();
        let identity_root = title_root.join(&digest);
        fs::create_dir_all(&title_root).unwrap();
        symlink(&outside, &identity_root).unwrap();
        assert_eq!(
            quarantine(
                &real_home,
                "PPSA01234",
                &digest,
                "bbbbbbbbbbbbbbbb",
                "user",
                1_700_000_000
            ),
            Err(QuarantineError::SymbolicLink)
        );
        assert!(outside.join("keep.txt").exists());
    }

    #[test]
    fn quarantine_refuses_unsafe_digest_and_symlinked_quarantine_root() {
        let temp = TempDir::new("safe");
        let home = temp.path();
        assert_eq!(
            quarantine(home, "PPSA01234", "../escape", "x", "user", 0),
            Err(QuarantineError::OutsideCacheRoot)
        );
        assert_eq!(
            quarantine(home, "PPSA01234", &"a".repeat(64), "../escape", "user", 0),
            Err(QuarantineError::OutsideCacheRoot)
        );
        assert_eq!(
            quarantine(home, "../escape", &"a".repeat(64), "x", "user", 0),
            Err(QuarantineError::OutsideCacheRoot)
        );
        assert_eq!(safe_component("test reason"), "test-reason");
        assert_eq!(safe_component("../.."), "unknown");
        assert_eq!(safe_component(&"a".repeat(80)).len(), 64);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let digest = "c".repeat(64);
            let title_root = home.join("Library/Caches/Elvora/Victory/PPSA01234");
            let source = title_root.join(&digest);
            fs::create_dir_all(&source).unwrap();
            let outside = home.join("outside-quarantine");
            fs::create_dir_all(&outside).unwrap();
            symlink(&outside, title_root.join("quarantine")).unwrap();
            assert_eq!(
                quarantine(home, "PPSA01234", &digest, "cccccccccccccccc", "user", 0),
                Err(QuarantineError::SymbolicLink)
            );
            assert!(source.exists());
        }
    }
}
