//! A platform-neutral, content-addressed cache for compiled shader artifacts.
//!
//! The cache stores bytes only. It does not know how to compile a shader and it never executes
//! bytes. The Metal backend uses it for translated MSL because the current macOS
//! `MTLBinaryArchive` writer crashes this host at process exit. A future safe archive path can use
//! the same API. Every lookup validates the full identity, metadata checksum and artifact hash
//! before returning a path.
//!
//! The cache is deliberately outside the game root. It writes only its own `<key>.meta` and
//! `<key>.artifact` files in a dedicated directory.

use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Version of the on-disk metadata and identity encoding. Bump this when either changes.
pub const SHADER_CACHE_FORMAT_VERSION: u32 = 1;
/// Version of the Metal compiler assumptions in an identity. Bump on a compiler workflow change.
pub const SHADER_COMPILER_VERSION: u32 = 1;
/// Version of the shader translation assumptions in an identity. Bump on a translator change.
pub const SHADER_TRANSLATION_VERSION: u32 = 1;

const MAGIC: &[u8; 8] = b"ELVSHA10";
const MAX_IDENTITY_STRING: usize = 1024 * 1024;
const TEMP_PREFIX: &str = ".elvora-shader-tmp-";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Compute,
    Render,
}

impl ShaderStage {
    fn to_byte(self) -> u8 {
        match self {
            Self::Compute => 1,
            Self::Render => 2,
        }
    }

    fn from_byte(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Compute),
            2 => Some(Self::Render),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderDeviceIdentity {
    pub registry_id: u64,
    pub name: String,
    pub unified_memory: bool,
    pub max_buffer_length: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderIdentity {
    pub source_sha256: [u8; 32],
    pub entry: String,
    pub stage: ShaderStage,
    pub device: ShaderDeviceIdentity,
    pub compiler_version: u32,
    pub translation_version: u32,
    pub pipeline_config: String,
    pub format_version: u32,
}

impl ShaderIdentity {
    pub fn new(
        source: &[u8],
        entry: &str,
        stage: ShaderStage,
        device: ShaderDeviceIdentity,
        pipeline_config: &str,
    ) -> Result<Self, ShaderCacheError> {
        if source.is_empty() {
            return Err(ShaderCacheError::InvalidIdentity(
                "shader source is empty".to_owned(),
            ));
        }
        if entry.is_empty() {
            return Err(ShaderCacheError::InvalidIdentity(
                "shader entry point is empty".to_owned(),
            ));
        }
        if pipeline_config.is_empty() {
            return Err(ShaderCacheError::InvalidIdentity(
                "shader pipeline configuration is empty".to_owned(),
            ));
        }
        if device.name.is_empty() {
            return Err(ShaderCacheError::InvalidIdentity(
                "shader device name is empty".to_owned(),
            ));
        }
        let source_sha256: [u8; 32] = Sha256::digest(source).into();
        Ok(Self {
            source_sha256,
            entry: entry.to_owned(),
            stage,
            device,
            compiler_version: SHADER_COMPILER_VERSION,
            translation_version: SHADER_TRANSLATION_VERSION,
            pipeline_config: pipeline_config.to_owned(),
            format_version: SHADER_CACHE_FORMAT_VERSION,
        })
    }

    /// Stable key over every identity field. Length prefixes make the encoding unambiguous.
    pub fn key(&self) -> ShaderCacheKey {
        let mut bytes = Vec::with_capacity(256);
        bytes.extend_from_slice(b"elvora.shader.identity");
        bytes.extend_from_slice(&self.format_version.to_le_bytes());
        bytes.extend_from_slice(&self.source_sha256);
        put_string(&mut bytes, &self.entry);
        bytes.push(self.stage.to_byte());
        bytes.extend_from_slice(&self.device.registry_id.to_le_bytes());
        put_string(&mut bytes, &self.device.name);
        bytes.push(u8::from(self.device.unified_memory));
        bytes.extend_from_slice(&self.device.max_buffer_length.to_le_bytes());
        bytes.extend_from_slice(&self.compiler_version.to_le_bytes());
        bytes.extend_from_slice(&self.translation_version.to_le_bytes());
        put_string(&mut bytes, &self.pipeline_config);
        ShaderCacheKey(Sha256::digest(&bytes).into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShaderCacheKey([u8; 32]);

impl ShaderCacheKey {
    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderCacheConfig {
    pub directory: PathBuf,
    pub max_entries: usize,
    pub max_bytes: u64,
}

impl ShaderCacheConfig {
    pub fn new(directory: impl Into<PathBuf>, max_entries: usize, max_bytes: u64) -> Self {
        Self {
            directory: directory.into(),
            max_entries,
            max_bytes,
        }
    }

    /// The production cache lives under the user's Library cache, never under a game root.
    pub fn default_engine() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        Self::new(
            home.join("Library/Caches/Elvora/Arcane/shaders"),
            256,
            256 * 1024 * 1024,
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShaderCacheStats {
    pub lookups: u64,
    pub archive_hits: u64,
    pub archive_misses: u64,
    pub stores: u64,
    pub evictions: u64,
    pub invalid_files: u64,
    pub store_errors: u64,
    pub entries: u64,
    pub disk_bytes: u64,
}

#[derive(Debug)]
pub enum ShaderCacheError {
    InvalidConfig(String),
    InvalidIdentity(String),
    Io(String),
    EntryTooLarge { length: u64, maximum: u64 },
    Encode(String),
}

impl fmt::Display for ShaderCacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(message)
            | Self::InvalidIdentity(message)
            | Self::Io(message)
            | Self::Encode(message) => f.write_str(message),
            Self::EntryTooLarge { length, maximum } => write!(
                f,
                "shader artifact of {length} bytes does not fit the {maximum}-byte cache limit"
            ),
        }
    }
}

impl std::error::Error for ShaderCacheError {}

pub struct ShaderCache {
    config: ShaderCacheConfig,
    stats: Mutex<ShaderCacheStats>,
}

impl ShaderCache {
    pub fn open(config: ShaderCacheConfig) -> Result<Self, ShaderCacheError> {
        if config.directory.as_os_str().is_empty() {
            return Err(ShaderCacheError::InvalidConfig(
                "shader cache directory is empty".to_owned(),
            ));
        }
        if config.max_entries == 0 {
            return Err(ShaderCacheError::InvalidConfig(
                "shader cache max_entries must be positive".to_owned(),
            ));
        }
        if config.max_bytes == 0 {
            return Err(ShaderCacheError::InvalidConfig(
                "shader cache max_bytes must be positive".to_owned(),
            ));
        }
        fs::create_dir_all(&config.directory)
            .map_err(|error| ShaderCacheError::Io(format!("create shader cache: {error}")))?;
        if !config.directory.is_dir() {
            return Err(ShaderCacheError::InvalidConfig(format!(
                "{} is not a directory",
                config.directory.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&config.directory, fs::Permissions::from_mode(0o700))
                .map_err(|error| ShaderCacheError::Io(format!("protect shader cache: {error}")))?;
        }
        let cache = Self {
            config,
            stats: Mutex::new(ShaderCacheStats::default()),
        };
        cache.cleanup_stale_files();
        let _ = cache.evict();
        cache.refresh_usage();
        Ok(cache)
    }

    /// Validate an entry and return its artifact path. Missing is a normal miss. Corruption is
    /// removed so a later store can replace it.
    pub fn lookup(&self, identity: &ShaderIdentity) -> Option<PathBuf> {
        let key = identity.key();
        let meta_path = self.meta_path(&key);
        let artifact_path = self.artifact_path(&key);
        let mut stats = self.stats.lock().ok()?;
        stats.lookups = stats.lookups.saturating_add(1);
        let meta = match fs::read(&meta_path) {
            Ok(bytes) => bytes,
            Err(_) => {
                stats.archive_misses = stats.archive_misses.saturating_add(1);
                return None;
            }
        };
        let Some(metadata) = Metadata::decode(&meta) else {
            drop(stats);
            self.remove_pair(&meta_path, &artifact_path);
            self.record_invalid();
            self.refresh_usage();
            return None;
        };
        if metadata.identity.key() != key || metadata.identity != *identity {
            drop(stats);
            self.remove_pair(&meta_path, &artifact_path);
            self.record_invalid();
            self.refresh_usage();
            return None;
        }
        // Check the declared size before reading. A corrupted length must not allocate an
        // attacker-controlled buffer just to discover that the artifact is invalid.
        let artifact_len = match fs::metadata(&artifact_path) {
            Ok(meta) => meta.len(),
            Err(_) => {
                drop(stats);
                self.remove_pair(&meta_path, &artifact_path);
                self.record_invalid();
                self.refresh_usage();
                return None;
            }
        };
        if artifact_len != metadata.artifact_len {
            drop(stats);
            self.remove_pair(&meta_path, &artifact_path);
            self.record_invalid();
            self.refresh_usage();
            return None;
        }
        let artifact = match fs::read(&artifact_path) {
            Ok(bytes) => bytes,
            Err(_) => {
                drop(stats);
                self.remove_pair(&meta_path, &artifact_path);
                self.record_invalid();
                self.refresh_usage();
                return None;
            }
        };
        if artifact.len() as u64 != metadata.artifact_len
            || Sha256::digest(&artifact)[..] != metadata.artifact_sha256[..]
        {
            drop(stats);
            self.remove_pair(&meta_path, &artifact_path);
            self.record_invalid();
            self.refresh_usage();
            return None;
        }
        stats.archive_hits = stats.archive_hits.saturating_add(1);
        Some(artifact_path)
    }

    /// Write a complete, checksummed entry. The caller should treat a store error as a cache miss;
    /// it must not fail the render path.
    pub fn store(
        &self,
        identity: &ShaderIdentity,
        artifact: &[u8],
    ) -> Result<PathBuf, ShaderCacheError> {
        let result = self.store_inner(identity, artifact);
        if result.is_err() {
            self.record_store_error();
        }
        result
    }

    fn store_inner(
        &self,
        identity: &ShaderIdentity,
        artifact: &[u8],
    ) -> Result<PathBuf, ShaderCacheError> {
        if identity.format_version != SHADER_CACHE_FORMAT_VERSION {
            return Err(ShaderCacheError::InvalidIdentity(format!(
                "shader identity format {} is not {}",
                identity.format_version, SHADER_CACHE_FORMAT_VERSION
            )));
        }
        if artifact.is_empty() {
            return Err(ShaderCacheError::InvalidIdentity(
                "shader artifact is empty".to_owned(),
            ));
        }
        let meta = Metadata::encode(identity, artifact);
        let total = (artifact.len() as u64)
            .checked_add(meta.len() as u64)
            .ok_or_else(|| ShaderCacheError::Encode("shader cache size overflowed".to_owned()))?;
        if total > self.config.max_bytes {
            return Err(ShaderCacheError::EntryTooLarge {
                length: total,
                maximum: self.config.max_bytes,
            });
        }
        let key = identity.key();
        let meta_path = self.meta_path(&key);
        let artifact_path = self.artifact_path(&key);
        atomic_write(&artifact_path, artifact)?;
        if let Err(error) = atomic_write(&meta_path, &meta) {
            let _ = fs::remove_file(&artifact_path);
            return Err(error);
        }
        {
            if let Ok(mut stats) = self.stats.lock() {
                stats.stores = stats.stores.saturating_add(1);
            }
        }
        self.evict()?;
        self.refresh_usage();
        Ok(artifact_path)
    }

    /// Remove exactly this identity's entry. Unrelated files are untouched.
    pub fn invalidate(&self, identity: &ShaderIdentity) {
        let key = identity.key();
        self.remove_pair(&self.meta_path(&key), &self.artifact_path(&key));
        self.refresh_usage();
    }

    pub fn stats(&self) -> ShaderCacheStats {
        self.stats.lock().map(|stats| *stats).unwrap_or_default()
    }

    pub fn directory(&self) -> &Path {
        &self.config.directory
    }

    fn meta_path(&self, key: &ShaderCacheKey) -> PathBuf {
        self.config.directory.join(format!("{}.meta", key.to_hex()))
    }

    fn artifact_path(&self, key: &ShaderCacheKey) -> PathBuf {
        self.config
            .directory
            .join(format!("{}.artifact", key.to_hex()))
    }

    fn remove_pair(&self, meta: &Path, artifact: &Path) {
        let _ = fs::remove_file(meta);
        let _ = fs::remove_file(artifact);
    }

    fn record_invalid(&self) {
        if let Ok(mut stats) = self.stats.lock() {
            stats.invalid_files = stats.invalid_files.saturating_add(1);
            stats.archive_misses = stats.archive_misses.saturating_add(1);
        }
    }

    fn record_store_error(&self) {
        if let Ok(mut stats) = self.stats.lock() {
            stats.store_errors = stats.store_errors.saturating_add(1);
        }
    }

    fn cleanup_stale_files(&self) {
        let Ok(read_dir) = fs::read_dir(&self.config.directory) else {
            return;
        };
        let now = SystemTime::now();
        let stale_age = Duration::from_secs(60 * 60);
        for item in read_dir.flatten() {
            let path = item.path();
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if name.starts_with(TEMP_PREFIX) {
                if older_than(&path, now, stale_age) {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            match path.extension().and_then(|value| value.to_str()) {
                Some("meta") => {
                    let Some(stem) = cache_stem(&path) else {
                        continue;
                    };
                    let valid = fs::read(&path)
                        .ok()
                        .and_then(|bytes| Metadata::decode(&bytes))
                        .is_some_and(|metadata| {
                            let key = metadata.identity.key();
                            key.to_hex() == stem
                                && fs::metadata(self.artifact_path(&key))
                                    .is_ok_and(|artifact| artifact.len() == metadata.artifact_len)
                        });
                    if !valid {
                        let artifact = self.config.directory.join(format!("{stem}.artifact"));
                        self.remove_pair(&path, &artifact);
                    }
                }
                Some("artifact") => {
                    let Some(stem) = cache_stem(&path) else {
                        continue;
                    };
                    let meta = self.config.directory.join(format!("{stem}.meta"));
                    if !meta.exists() && older_than(&path, now, stale_age) {
                        let _ = fs::remove_file(&path);
                    }
                }
                _ => {}
            }
        }
    }

    fn refresh_usage(&self) {
        let (entries, bytes) = self.scan_usage();
        if let Ok(mut stats) = self.stats.lock() {
            stats.entries = entries;
            stats.disk_bytes = bytes;
        }
    }

    fn scan_usage(&self) -> (u64, u64) {
        let mut entries = 0_u64;
        let mut bytes = 0_u64;
        let Ok(read_dir) = fs::read_dir(&self.config.directory) else {
            return (0, 0);
        };
        for item in read_dir.flatten() {
            let path = item.path();
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            let is_temp = name.starts_with(TEMP_PREFIX);
            let extension = path.extension().and_then(|value| value.to_str());
            let own_key =
                cache_stem(&path).is_some() && matches!(extension, Some("meta") | Some("artifact"));
            if !is_temp && !own_key {
                continue;
            }
            if let Ok(meta) = fs::metadata(&path) {
                bytes = bytes.saturating_add(meta.len());
            }
            if extension != Some("meta") {
                continue;
            }
            let Some(stem) = cache_stem(&path) else {
                continue;
            };
            let Ok(meta_bytes) = fs::read(&path) else {
                continue;
            };
            let Some(metadata) = Metadata::decode(&meta_bytes) else {
                continue;
            };
            let key = metadata.identity.key();
            if key.to_hex() != stem {
                continue;
            }
            let artifact_path = self.artifact_path(&key);
            let Ok(artifact_meta) = fs::metadata(&artifact_path) else {
                continue;
            };
            if artifact_meta.len() != metadata.artifact_len {
                continue;
            }
            entries = entries.saturating_add(1);
        }
        (entries, bytes)
    }

    fn evict(&self) -> Result<(), ShaderCacheError> {
        let mut entries = self.scan_entries();
        entries.sort_by_key(|entry| entry.modified);
        let mut count = entries.len() as u64;
        let mut bytes = entries.iter().map(|entry| entry.bytes).sum::<u64>();
        let mut removed = 0_u64;
        for entry in entries {
            if count <= self.config.max_entries as u64 && bytes <= self.config.max_bytes {
                break;
            }
            fs::remove_file(&entry.meta)
                .map_err(|error| ShaderCacheError::Io(format!("evict shader meta: {error}")))?;
            fs::remove_file(&entry.artifact)
                .map_err(|error| ShaderCacheError::Io(format!("evict shader artifact: {error}")))?;
            count = count.saturating_sub(1);
            bytes = bytes.saturating_sub(entry.bytes);
            removed = removed.saturating_add(1);
        }
        if removed != 0 {
            if let Ok(mut stats) = self.stats.lock() {
                stats.evictions = stats.evictions.saturating_add(removed);
            }
        }
        Ok(())
    }

    fn scan_entries(&self) -> Vec<EvictionEntry> {
        let mut entries = Vec::new();
        let Ok(read_dir) = fs::read_dir(&self.config.directory) else {
            return entries;
        };
        for item in read_dir.flatten() {
            let meta_path = item.path();
            if meta_path.extension().and_then(|value| value.to_str()) != Some("meta") {
                continue;
            }
            let Ok(meta_bytes) = fs::read(&meta_path) else {
                continue;
            };
            let Some(metadata) = Metadata::decode(&meta_bytes) else {
                // An unrelated or corrupt file is not ours to delete during eviction.
                continue;
            };
            let key = metadata.identity.key();
            let expected = key.to_hex();
            if meta_path.file_stem().and_then(|value| value.to_str()) != Some(expected.as_str()) {
                continue;
            }
            let artifact_path = self.artifact_path(&key);
            let Ok(artifact_meta) = fs::metadata(&artifact_path) else {
                continue;
            };
            if artifact_meta.len() != metadata.artifact_len {
                continue;
            }
            let modified = meta_path
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(UNIX_EPOCH);
            entries.push(EvictionEntry {
                meta: meta_path,
                artifact: artifact_path,
                bytes: (meta_bytes.len() as u64).saturating_add(artifact_meta.len()),
                modified,
            });
        }
        entries
    }
}

fn cache_stem(path: &Path) -> Option<&str> {
    let stem = path.file_stem()?.to_str()?;
    if stem.len() == 64
        && stem
            .bytes()
            .all(|value| matches!(value, b'0'..=b'9' | b'a'..=b'f'))
    {
        Some(stem)
    } else {
        None
    }
}

fn older_than(path: &Path, now: SystemTime, minimum: Duration) -> bool {
    path.metadata()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= minimum)
}

struct EvictionEntry {
    meta: PathBuf,
    artifact: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

#[derive(Clone)]
struct Metadata {
    identity: ShaderIdentity,
    artifact_len: u64,
    artifact_sha256: [u8; 32],
}

impl Metadata {
    fn encode(identity: &ShaderIdentity, artifact: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(MAGIC);
        body.extend_from_slice(&SHADER_CACHE_FORMAT_VERSION.to_le_bytes());
        body.extend_from_slice(identity.key().as_bytes());
        body.extend_from_slice(&identity.source_sha256);
        put_string(&mut body, &identity.entry);
        body.push(identity.stage.to_byte());
        body.extend_from_slice(&identity.device.registry_id.to_le_bytes());
        put_string(&mut body, &identity.device.name);
        body.push(u8::from(identity.device.unified_memory));
        body.extend_from_slice(&identity.device.max_buffer_length.to_le_bytes());
        body.extend_from_slice(&identity.compiler_version.to_le_bytes());
        body.extend_from_slice(&identity.translation_version.to_le_bytes());
        put_string(&mut body, &identity.pipeline_config);
        body.extend_from_slice(&identity.format_version.to_le_bytes());
        body.extend_from_slice(&(artifact.len() as u64).to_le_bytes());
        body.extend_from_slice(&Sha256::digest(artifact));
        body.extend_from_slice(&Sha256::digest(&body));
        body
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 8 + 4 + 32 + 32 {
            return None;
        }
        let body_len = bytes.len().checked_sub(32)?;
        let (body, checksum) = bytes.split_at(body_len);
        if Sha256::digest(body)[..] != checksum[..] {
            return None;
        }
        let mut reader = Reader::new(body);
        if reader.take(8)? != MAGIC {
            return None;
        }
        if reader.u32()? != SHADER_CACHE_FORMAT_VERSION {
            return None;
        }
        let metadata_key = reader.take(32)?;
        let mut source_sha256 = [0_u8; 32];
        source_sha256.copy_from_slice(reader.take(32)?);
        let entry = reader.string()?;
        let stage = ShaderStage::from_byte(reader.u8()?)?;
        let registry_id = reader.u64()?;
        let name = reader.string()?;
        let unified_memory = match reader.u8()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let max_buffer_length = reader.u64()?;
        let compiler_version = reader.u32()?;
        let translation_version = reader.u32()?;
        let pipeline_config = reader.string()?;
        let format_version = reader.u32()?;
        let artifact_len = reader.u64()?;
        let mut artifact_sha256 = [0_u8; 32];
        artifact_sha256.copy_from_slice(reader.take(32)?);
        if reader.remaining() != 0 {
            return None;
        }
        let identity = ShaderIdentity {
            source_sha256,
            entry,
            stage,
            device: ShaderDeviceIdentity {
                registry_id,
                name,
                unified_memory,
                max_buffer_length,
            },
            compiler_version,
            translation_version,
            pipeline_config,
            format_version,
        };
        if identity.key().as_bytes()[..] != metadata_key[..] {
            return None;
        }
        Some(Self {
            identity,
            artifact_len,
            artifact_sha256,
        })
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(*self.take(1)?.first()?)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let len = usize::try_from(self.u32()?).ok()?;
        if len > MAX_IDENTITY_STRING {
            return None;
        }
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.at)
    }
}

fn put_string(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), ShaderCacheError> {
    let directory = path.parent().ok_or_else(|| {
        ShaderCacheError::Io(format!("{} has no parent directory", path.display()))
    })?;
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| ShaderCacheError::Io(format!("{} has no file name", path.display())))?;
    let temp = directory.join(format!(
        "{TEMP_PREFIX}{}-{}-{}-{file_name}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    let open_result = {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&temp)
    };
    let mut file = open_result.map_err(|error| {
        ShaderCacheError::Io(format!(
            "create temporary shader file {}: {error}",
            temp.display()
        ))
    })?;
    let result = (|| -> Result<(), ShaderCacheError> {
        file.write_all(bytes)
            .map_err(|error| ShaderCacheError::Io(format!("write shader cache file: {error}")))?;
        file.sync_all()
            .map_err(|error| ShaderCacheError::Io(format!("sync shader cache file: {error}")))?;
        drop(file);
        fs::rename(&temp, path)
            .map_err(|error| ShaderCacheError::Io(format!("publish shader cache file: {error}")))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(name: &str) -> TestDir {
        let path = std::env::temp_dir().join(format!(
            "arcane-shader-cache-{}-{}-{}",
            name,
            std::process::id(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("temp cache directory");
        TestDir(path)
    }

    fn device() -> ShaderDeviceIdentity {
        ShaderDeviceIdentity {
            registry_id: 42,
            name: "Test Metal Device".to_owned(),
            unified_memory: true,
            max_buffer_length: 4 * 1024 * 1024 * 1024,
        }
    }

    fn identity(source: &str, entry: &str) -> ShaderIdentity {
        ShaderIdentity::new(
            source.as_bytes(),
            entry,
            ShaderStage::Compute,
            device(),
            "compute:default",
        )
        .expect("identity")
    }

    #[test]
    fn identity_is_stable_and_changes_with_every_field() {
        let base = identity("kernel void a() {}", "a");
        assert_eq!(base.key(), base.clone().key());
        let mut changed = base.clone();
        changed.source_sha256[0] ^= 1;
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.entry = "b".to_owned();
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.stage = ShaderStage::Render;
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.device.registry_id += 1;
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.device.name = "Other".to_owned();
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.device.unified_memory = false;
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.device.max_buffer_length /= 2;
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.compiler_version += 1;
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.translation_version += 1;
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.pipeline_config = "compute:other".to_owned();
        assert_ne!(base.key(), changed.key());
        let mut changed = base.clone();
        changed.format_version += 1;
        assert_ne!(base.key(), changed.key());
        assert_eq!(base.key().to_hex().len(), 64);
    }

    #[test]
    fn rejects_empty_identity_fields() {
        assert!(matches!(
            ShaderIdentity::new(b"", "a", ShaderStage::Compute, device(), "c"),
            Err(ShaderCacheError::InvalidIdentity(_))
        ));
        assert!(matches!(
            ShaderIdentity::new(b"x", "", ShaderStage::Compute, device(), "c"),
            Err(ShaderCacheError::InvalidIdentity(_))
        ));
        assert!(matches!(
            ShaderIdentity::new(b"x", "a", ShaderStage::Compute, device(), ""),
            Err(ShaderCacheError::InvalidIdentity(_))
        ));
    }

    #[test]
    fn stores_and_restores_artifact_bytes() {
        let dir = temp_dir("roundtrip");
        let config = ShaderCacheConfig::new(&dir.0, 4, 64 * 1024);
        let cache = ShaderCache::open(config.clone()).expect("cache");
        let id = identity("kernel void a() {}", "a");
        let artifact = b"\x01\x02real archive bytes\xff".to_vec();
        let path = cache.store(&id, &artifact).expect("store");
        assert_eq!(fs::read(&path).expect("artifact"), artifact);
        assert_eq!(cache.stats().stores, 1);
        assert_eq!(cache.stats().entries, 1);
        drop(cache);

        let cache = ShaderCache::open(config).expect("reopened cache");
        let found = cache.lookup(&id).expect("restored hit");
        assert_eq!(fs::read(found).expect("restored artifact"), artifact);
        let stats = cache.stats();
        assert_eq!(stats.lookups, 1);
        assert_eq!(stats.archive_hits, 1);
        assert_eq!(stats.archive_misses, 0);
        assert_eq!(stats.entries, 1);
        assert!(stats.disk_bytes > artifact.len() as u64);
    }

    #[test]
    fn missing_entry_is_a_miss() {
        let dir = temp_dir("miss");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 64 * 1024)).expect("cache");
        assert!(cache.lookup(&identity("kernel void a() {}", "a")).is_none());
        let stats = cache.stats();
        assert_eq!(stats.lookups, 1);
        assert_eq!(stats.archive_misses, 1);
    }

    #[test]
    fn corrupt_artifact_is_removed_and_reported() {
        let dir = temp_dir("corrupt-artifact");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 64 * 1024)).expect("cache");
        let id = identity("kernel void a() {}", "a");
        let path = cache.store(&id, b"good").expect("store");
        fs::write(&path, b"bad").expect("corrupt artifact");
        assert!(cache.lookup(&id).is_none());
        assert!(!path.exists());
        let stats = cache.stats();
        assert_eq!(stats.invalid_files, 1);
        assert_eq!(stats.archive_misses, 1);
        assert_eq!(stats.entries, 0);
    }

    #[test]
    fn corrupt_metadata_is_removed_and_reported() {
        let dir = temp_dir("corrupt-meta");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 64 * 1024)).expect("cache");
        let id = identity("kernel void a() {}", "a");
        let artifact_path = cache.store(&id, b"good").expect("store");
        let meta_path = dir.0.join(format!("{}.meta", id.key().to_hex()));
        fs::write(&meta_path, b"not metadata").expect("corrupt meta");
        assert!(cache.lookup(&id).is_none());
        assert!(!artifact_path.exists());
        assert!(!meta_path.exists());
        assert_eq!(cache.stats().invalid_files, 1);
    }

    #[test]
    fn lookup_rejects_an_artifact_longer_than_its_metadata() {
        let dir = temp_dir("oversized-artifact");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 64 * 1024)).expect("cache");
        let id = identity("kernel void a() {}", "a");
        let path = cache.store(&id, b"small").expect("store");
        fs::write(&path, vec![0_u8; 4096]).expect("oversized artifact");
        assert!(cache.lookup(&id).is_none());
        assert!(!path.exists());
        assert_eq!(cache.stats().invalid_files, 1);
    }

    #[test]
    fn reopen_cleans_a_corrupt_metadata_pair() {
        let dir = temp_dir("reopen-corrupt");
        let config = ShaderCacheConfig::new(&dir.0, 4, 64 * 1024);
        let cache = ShaderCache::open(config.clone()).expect("cache");
        let id = identity("kernel void a() {}", "a");
        let artifact = cache.store(&id, b"good").expect("store");
        let meta = dir.0.join(format!("{}.meta", id.key().to_hex()));
        drop(cache);
        fs::write(&meta, b"not metadata").expect("corrupt metadata");
        let cache = ShaderCache::open(config).expect("reopened cache");
        assert!(!meta.exists());
        assert!(!artifact.exists());
        assert_eq!(cache.stats().entries, 0);
    }

    #[test]
    fn reopen_enforces_a_lower_entry_limit() {
        let dir = temp_dir("reopen-limit");
        let config = ShaderCacheConfig::new(&dir.0, 4, 64 * 1024);
        let cache = ShaderCache::open(config).expect("cache");
        cache
            .store(&identity("kernel void a() {}", "a"), b"first")
            .expect("first");
        cache
            .store(&identity("kernel void b() {}", "b"), b"second")
            .expect("second");
        drop(cache);
        let reopened = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 1, 64 * 1024))
            .expect("reopened cache");
        assert_eq!(reopened.stats().entries, 1);
        assert!(reopened.stats().evictions >= 1);
    }

    #[test]
    fn wrong_identity_does_not_reuse_an_entry() {
        let dir = temp_dir("wrong-identity");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 64 * 1024)).expect("cache");
        let id = identity("kernel void a() {}", "a");
        cache.store(&id, b"artifact").expect("store");
        assert!(cache
            .lookup(&identity("kernel void a() {} // other", "a"))
            .is_none());
    }

    #[test]
    fn incompatible_format_is_rejected_at_store() {
        let dir = temp_dir("format");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 64 * 1024)).expect("cache");
        let mut id = identity("kernel void a() {}", "a");
        id.format_version += 1;
        assert!(matches!(
            cache.store(&id, b"artifact"),
            Err(ShaderCacheError::InvalidIdentity(_))
        ));
    }

    #[test]
    fn oversized_artifact_is_rejected_without_a_file() {
        let dir = temp_dir("oversized");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 64)).expect("cache");
        let id = identity("kernel void a() {}", "a");
        assert!(matches!(
            cache.store(&id, &[0_u8; 128]),
            Err(ShaderCacheError::EntryTooLarge { .. })
        ));
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.stats().store_errors, 1);
    }

    #[test]
    fn invalid_config_is_explicit() {
        let dir = temp_dir("config");
        assert!(matches!(
            ShaderCache::open(ShaderCacheConfig::new(&dir.0, 0, 1024)),
            Err(ShaderCacheError::InvalidConfig(_))
        ));
        assert!(matches!(
            ShaderCache::open(ShaderCacheConfig::new(&dir.0, 1, 0)),
            Err(ShaderCacheError::InvalidConfig(_))
        ));
    }

    #[test]
    fn evicts_the_oldest_entry_when_the_count_is_full() {
        let dir = temp_dir("evict-count");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 1, 64 * 1024)).expect("cache");
        let first = identity("kernel void a() {}", "a");
        let second = identity("kernel void b() {}", "b");
        cache.store(&first, b"first").expect("first");
        cache.store(&second, b"second").expect("second");
        assert!(cache.lookup(&first).is_none());
        assert!(cache.lookup(&second).is_some());
        assert_eq!(cache.stats().evictions, 1);
        assert_eq!(cache.stats().entries, 1);
    }

    #[test]
    fn evicts_by_bytes_without_deleting_unrelated_files() {
        let dir = temp_dir("evict-bytes");
        fs::write(dir.0.join("keep.txt"), b"do not delete").expect("unrelated file");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 3000)).expect("cache");
        let first = identity("kernel void a() {}", "a");
        let second = identity("kernel void b() {}", "b");
        cache.store(&first, &[1_u8; 1500]).expect("first");
        cache.store(&second, &[2_u8; 1500]).expect("second");
        assert_eq!(cache.stats().entries, 1);
        assert!(cache.stats().evictions >= 1);
        assert!(dir.0.join("keep.txt").exists());
    }

    #[test]
    fn invalidate_removes_only_the_named_entry() {
        let dir = temp_dir("invalidate");
        let cache = ShaderCache::open(ShaderCacheConfig::new(&dir.0, 4, 64 * 1024)).expect("cache");
        let first = identity("kernel void a() {}", "a");
        let second = identity("kernel void b() {}", "b");
        cache.store(&first, b"first").expect("first");
        cache.store(&second, b"second").expect("second");
        cache.invalidate(&first);
        assert!(cache.lookup(&first).is_none());
        assert!(cache.lookup(&second).is_some());
        assert_eq!(cache.stats().entries, 1);
    }
}
