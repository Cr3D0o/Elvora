//! Persistent translation cache (Part 5).
//!
//! Layer 1 is the JIT engine's live block map. Layer 2 is this module's in-memory index of
//! verified disk entries. Layer 3 is validation, versioning, eviction and statistics.
//!
//! The cache never owns executable memory. A hit returns immutable code bytes and metadata. The
//! JIT must still validate the Part 3 block shape and publish the bytes through its RX page
//! path before anything runs.

mod disk;
mod format;

#[cfg(test)]
mod tests;

use crate::arm64::BlockEnd;
use crate::x86::MAX_INSTRUCTION_LEN;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// On-disk format version. Bump this for any incompatible header change.
pub const CACHE_FORMAT_VERSION: u16 = 1;
/// Part 2/Part 3 lowering, generated-code ABI and JIT block-shape version. Bump this for any
/// change that can change generated ARM64 for the same source bytes.
pub const JIT_TRANSLATION_VERSION: u32 = 5;
/// ABI version for the `GuestContext` function signature, vector register mapping and page-shape
/// contract.
pub const JIT_ABI_VERSION: u32 = 3;

/// Maximum generated code bytes accepted from disk before the JIT page check. This is a cache
/// sanity bound, not a host-page size; the RX publication still enforces the real page limit.
const MAX_CACHE_CODE_BYTES: usize = 64 * 1024;
const ENTRY_EXTENSION: &str = "arcjit";
const TEMP_PREFIX: &str = ".elvjitc-";

/// Stable identity of one cache namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheIdentity {
    pub format_version: u16,
    pub translation_version: u32,
    pub abi_version: u32,
    /// SHA-256 of only the configuration inputs that change generated code or block boundaries.
    pub config_hash: [u8; 32],
    /// SHA-256 of the loaded guest image. Use `[0; 32]` only for tests or an unversioned probe.
    pub image_sha256: [u8; 32],
}

impl CacheIdentity {
    pub const fn new(
        format_version: u16,
        translation_version: u32,
        abi_version: u32,
        config_hash: [u8; 32],
        image_sha256: [u8; 32],
    ) -> Self {
        Self {
            format_version,
            translation_version,
            abi_version,
            config_hash,
            image_sha256,
        }
    }
}

/// Bounded persistent cache capacity. Limits apply to verified entries, their code and metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheLimits {
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_entries: 4096,
            max_bytes: 16 * 1024 * 1024,
        }
    }
}

impl CacheLimits {
    pub fn validate(self) -> Result<Self, CacheError> {
        if self.max_entries == 0 || self.max_bytes < format::HEADER_FIXED {
            return Err(CacheError::InvalidLimits);
        }
        Ok(self)
    }
}

/// One decoded guest instruction boundary, relative to the block's source start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstructionBoundary {
    pub offset: u32,
    pub length: u8,
}

/// A verified translation. Bytes are immutable and are published to RX only by the JIT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheEntry {
    pub source_start: u64,
    pub source_bytes: u32,
    pub validation_bytes: u32,
    pub guest_bytes: u32,
    pub instruction_count: u32,
    pub end: BlockEnd,
    pub boundaries: Vec<InstructionBoundary>,
    pub code: Vec<u8>,
    pub source_sha256: [u8; 32],
    pub code_sha256: [u8; 32],
    pub created_unix_ms: u64,
    pub last_used_unix_ms: u64,
    pub access_count: u64,
}

impl CacheEntry {
    /// The file length this entry will occupy. It includes the header, boundaries and code.
    pub fn encoded_len(&self) -> usize {
        format::HEADER_FIXED + self.boundaries.len() * format::BOUNDARY_BYTES + self.code.len()
    }
}

/// A cache lookup result. The access count is current at the time of lookup.
#[derive(Clone, Debug)]
pub struct CacheHit {
    pub entry: Arc<CacheEntry>,
    pub access_count: u64,
}

/// Cache management counters. `entries`, `code_bytes` and `disk_bytes` are current values; the
/// other fields are cumulative for this cache object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheStats {
    pub entries: usize,
    pub code_bytes: usize,
    pub disk_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub invalidations: u64,
    pub evictions: u64,
    pub invalid_files: u64,
    pub load_errors: u64,
    pub stores: u64,
    pub store_errors: u64,
    pub limits: CacheLimits,
    pub identity: CacheIdentity,
}

#[derive(Debug)]
pub enum CacheError {
    Io {
        operation: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    Corrupt {
        path: PathBuf,
        detail: String,
    },
    InvalidEntry {
        detail: String,
    },
    InvalidLimits,
    EntryTooLarge,
    IdentityMismatch {
        detail: &'static str,
    },
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                operation,
                path,
                source,
            } => write!(
                f,
                "cache {operation} failed at {}: {source}",
                path.display()
            ),
            Self::Corrupt { path, detail } => {
                write!(f, "corrupt cache file {}: {detail}", path.display())
            }
            Self::InvalidEntry { detail } => write!(f, "invalid cache entry: {detail}"),
            Self::InvalidLimits => write!(f, "cache limits must be non-zero and fit a header"),
            Self::EntryTooLarge => write!(f, "cache entry exceeds the configured byte limit"),
            Self::IdentityMismatch { detail } => write!(f, "cache identity mismatch: {detail}"),
        }
    }
}

impl std::error::Error for CacheError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct CachedRecord {
    entry: Arc<CacheEntry>,
    file_path: PathBuf,
    file_len: usize,
    last_used_ms: u64,
    access_count: u64,
}

impl Default for CacheStats {
    fn default() -> Self {
        Self {
            entries: 0,
            code_bytes: 0,
            disk_bytes: 0,
            hits: 0,
            misses: 0,
            invalidations: 0,
            evictions: 0,
            invalid_files: 0,
            load_errors: 0,
            stores: 0,
            store_errors: 0,
            limits: CacheLimits::default(),
            identity: CacheIdentity::new(0, 0, 0, [0; 32], [0; 32]),
        }
    }
}

#[derive(Default)]
struct CacheInner {
    entries: HashMap<u64, CachedRecord>,
    stats: CacheStats,
}

/// Thread-safe, bounded persistent translation cache.
///
/// Clones share one mutex-protected index and cache directory. A lookup returns an `Arc` and
/// releases the lock before the caller maps or executes code. Inserts serialise disk writes with
/// the same lock. Multiple processes use atomic rename and last-writer-wins; the cache does not
/// provide a cross-process lock.
#[derive(Clone)]
pub struct TranslationCache {
    path: PathBuf,
    identity: CacheIdentity,
    limits: CacheLimits,
    /// Serialises disk writers without blocking in-memory lookups. Writers take this lock before
    /// the index lock; readers only take the index lock.
    write_lock: Arc<Mutex<()>>,
    inner: Arc<Mutex<CacheInner>>,
}

impl TranslationCache {
    /// Open or create a cache directory and load every valid entry.
    ///
    /// Invalid, incomplete and incompatible `.arcjit` files are removed from this directory and
    /// counted. Unrelated files and symlinks are left alone.
    pub fn open(
        path: impl AsRef<Path>,
        identity: CacheIdentity,
        limits: CacheLimits,
    ) -> Result<Self, CacheError> {
        let path = path.as_ref().to_path_buf();
        let limits = limits.validate()?;
        crate::jit::cache::disk::create_dir(&path)?;

        let inner = CacheInner {
            entries: HashMap::new(),
            stats: CacheStats {
                limits,
                identity,
                ..CacheStats::default()
            },
        };
        let cache = Self {
            path,
            identity,
            limits,
            write_lock: Arc::new(Mutex::new(())),
            inner: Arc::new(Mutex::new(inner)),
        };
        cache.load_dir()?;
        Ok(cache)
    }

    pub fn identity(&self) -> CacheIdentity {
        self.identity
    }

    pub fn limits(&self) -> CacheLimits {
        self.limits
    }

    pub fn lookup(&self, source_start: u64) -> Option<CacheHit> {
        let mut inner = self.lock();
        let now = now_ms();
        if inner.entries.contains_key(&source_start) {
            inner.stats.hits = inner.stats.hits.saturating_add(1);
            let record = inner
                .entries
                .get_mut(&source_start)
                .expect("lookup checked the key");
            record.last_used_ms = now;
            record.access_count = record.access_count.saturating_add(1);
            Some(CacheHit {
                entry: Arc::clone(&record.entry),
                access_count: record.access_count,
            })
        } else {
            inner.stats.misses = inner.stats.misses.saturating_add(1);
            None
        }
    }

    /// Insert a verified entry and atomically publish its file.
    pub fn insert(&self, entry: CacheEntry) -> Result<(), CacheError> {
        validate_entry(&entry)?;
        let encoded = format::encode(self.identity, &entry)?;
        if encoded.len() > self.limits.max_bytes {
            return Err(CacheError::EntryTooLarge);
        }
        let path = self.entry_path(&entry);
        let source_start = entry.source_start;
        let _write = self.write_lock();
        // Publish the file before touching the index. A concurrent lookup can continue using the
        // old entry or miss and compile; it does not wait for file I/O.
        if let Err(error) = disk::write_atomic(&path, &encoded) {
            let mut inner = self.lock();
            inner.stats.store_errors = inner.stats.store_errors.saturating_add(1);
            return Err(error);
        }
        let mut inner = self.lock();
        let old = inner.entries.get(&source_start).cloned();
        inner.entries.insert(
            source_start,
            CachedRecord {
                entry: Arc::new(entry),
                file_path: path.clone(),
                file_len: encoded.len(),
                last_used_ms: now_ms(),
                access_count: 0,
            },
        );
        inner.stats.stores = inner.stats.stores.saturating_add(1);
        self.evict_locked(&mut inner, Some(source_start));
        if let Some(old) = old {
            if old.file_path != path {
                let _ = disk::remove_file(&old.file_path);
            }
        }
        Ok(())
    }

    /// Remove one address from both the index and disk. Returns true if an entry existed.
    pub fn remove(&self, source_start: u64) -> bool {
        let _write = self.write_lock();
        let (removed, file_path) = {
            let mut inner = self.lock();
            match inner.entries.remove(&source_start) {
                Some(record) => {
                    inner.stats.invalidations = inner.stats.invalidations.saturating_add(1);
                    (true, Some(record.file_path))
                }
                None => (false, None),
            }
        };
        if let Some(path) = file_path {
            let _ = disk::remove_file(&path);
        }
        removed
    }

    /// Remove this cache's indexed files and its temporary files. Unrelated files, including
    /// another translation namespace in the same directory, are preserved.
    pub fn clear(&self) -> Result<(), CacheError> {
        let _write = self.write_lock();
        let mut inner = self.lock();
        let paths: Vec<_> = inner
            .entries
            .values()
            .map(|record| record.file_path.clone())
            .collect();
        let removed = paths.len();
        inner.entries.clear();
        for path in paths {
            let _ = disk::remove_file(&path);
        }
        let _ = disk::remove_temps(&self.path)?;
        inner.stats.invalidations = inner.stats.invalidations.saturating_add(removed as u64);
        Ok(())
    }

    pub fn stats(&self) -> CacheStats {
        let inner = self.lock();
        let mut stats = inner.stats;
        stats.entries = inner.entries.len();
        stats.code_bytes = inner
            .entries
            .values()
            .map(|record| record.entry.code.len())
            .sum();
        stats.disk_bytes = inner.entries.values().map(|record| record.file_len).sum();
        stats
    }

    fn lock(&self) -> MutexGuard<'_, CacheInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_lock(&self) -> MutexGuard<'_, ()> {
        self.write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn load_dir(&self) -> Result<(), CacheError> {
        let mut inner = self.lock();
        let paths = disk::list_entries(&self.path)?;
        for path in paths {
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_error) => {
                    inner.stats.load_errors = inner.stats.load_errors.saturating_add(1);
                    continue;
                }
            };
            if !metadata.file_type().is_file() {
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(_) => {
                    inner.stats.load_errors = inner.stats.load_errors.saturating_add(1);
                    continue;
                }
            };
            if bytes.len() > self.limits.max_bytes {
                inner.stats.invalid_files = inner.stats.invalid_files.saturating_add(1);
                let _ = disk::remove_file(&path);
                continue;
            }
            match format::decode(self.identity, &path, &bytes, self.limits) {
                Ok(entry) => {
                    let record = CachedRecord {
                        last_used_ms: entry.last_used_unix_ms,
                        access_count: entry.access_count,
                        file_len: bytes.len(),
                        file_path: path.clone(),
                        entry: Arc::new(entry),
                    };
                    if let Some(existing) = inner.entries.get(&record.entry.source_start) {
                        if existing.entry.created_unix_ms >= record.entry.created_unix_ms {
                            let _ = disk::remove_file(&path);
                            continue;
                        }
                        let old_path = existing.file_path.clone();
                        inner.entries.insert(record.entry.source_start, record);
                        if old_path != path {
                            let _ = disk::remove_file(&old_path);
                        }
                    } else {
                        inner.entries.insert(record.entry.source_start, record);
                    }
                }
                Err(error) => {
                    inner.stats.invalid_files = inner.stats.invalid_files.saturating_add(1);
                    if let CacheError::Corrupt { .. } = error {
                        inner.stats.load_errors = inner.stats.load_errors.saturating_add(1);
                    }
                    let _ = disk::remove_file(&path);
                }
            }
        }
        self.evict_locked(&mut inner, None);
        Ok(())
    }

    fn evict_locked(&self, inner: &mut CacheInner, protected: Option<u64>) {
        while inner.entries.len() > self.limits.max_entries
            || inner
                .entries
                .values()
                .map(|record| record.file_len)
                .sum::<usize>()
                > self.limits.max_bytes
        {
            let victim = inner
                .entries
                .iter()
                .filter(|(address, _)| Some(**address) != protected)
                .min_by_key(|(address, record)| {
                    (
                        record.last_used_ms,
                        record.access_count,
                        record.entry.created_unix_ms,
                        **address,
                    )
                })
                .map(|(address, _)| *address);
            let Some(address) = victim else {
                break;
            };
            if let Some(record) = inner.entries.remove(&address) {
                let _ = disk::remove_file(&record.file_path);
                inner.stats.evictions = inner.stats.evictions.saturating_add(1);
            }
        }
    }

    fn entry_path(&self, entry: &CacheEntry) -> PathBuf {
        let hash = hex(&entry.source_sha256);
        self.path.join(format!(
            "{:016x}-{hash}.{ENTRY_EXTENSION}",
            entry.source_start
        ))
    }
}

fn validate_entry(entry: &CacheEntry) -> Result<(), CacheError> {
    if entry.source_bytes == 0 {
        return Err(CacheError::InvalidEntry {
            detail: "source length is zero".to_string(),
        });
    }
    if entry.validation_bytes < entry.source_bytes
        || entry.validation_bytes as usize > entry.source_bytes as usize + MAX_INSTRUCTION_LEN
    {
        return Err(CacheError::InvalidEntry {
            detail: "validation window is outside its bound".to_string(),
        });
    }
    if entry.guest_bytes == 0 || entry.guest_bytes > entry.source_bytes {
        return Err(CacheError::InvalidEntry {
            detail: "guest byte count is invalid".to_string(),
        });
    }
    if entry.instruction_count == 0 || entry.boundaries.len() != entry.instruction_count as usize {
        return Err(CacheError::InvalidEntry {
            detail: "instruction boundary count is invalid".to_string(),
        });
    }
    let mut next = 0_u32;
    for boundary in &entry.boundaries {
        if boundary.offset != next
            || boundary.length == 0
            || usize::from(boundary.length) > MAX_INSTRUCTION_LEN
        {
            return Err(CacheError::InvalidEntry {
                detail: "instruction boundaries are not sequential".to_string(),
            });
        }
        next = next
            .checked_add(u32::from(boundary.length))
            .ok_or(CacheError::InvalidEntry {
                detail: "instruction boundary overflow".to_string(),
            })?;
    }
    if next != entry.source_bytes {
        return Err(CacheError::InvalidEntry {
            detail: "instruction boundaries do not cover the block".to_string(),
        });
    }
    if entry.code.is_empty()
        || !entry.code.len().is_multiple_of(4)
        || entry.code.len() > MAX_CACHE_CODE_BYTES
    {
        return Err(CacheError::InvalidEntry {
            detail: "generated code length is invalid".to_string(),
        });
    }
    if sha256(&entry.code) != entry.code_sha256 {
        return Err(CacheError::InvalidEntry {
            detail: "code checksum does not match".to_string(),
        });
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

pub(crate) fn source_sha256(bytes: &[u8]) -> [u8; 32] {
    sha256(bytes)
}
