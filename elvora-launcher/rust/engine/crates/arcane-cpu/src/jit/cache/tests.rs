//! Persistent cache tests. These do not execute ARM64, so they run without the JIT execution
//! gate.

use super::{
    source_sha256, CacheEntry, CacheError, CacheIdentity, CacheLimits, InstructionBoundary,
    TranslationCache, CACHE_FORMAT_VERSION, JIT_ABI_VERSION, JIT_TRANSLATION_VERSION,
};
use crate::arm64::BlockEnd;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let unique = format!(
            "elvora-jit-cache-{name}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test cache directory");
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

fn identity() -> CacheIdentity {
    CacheIdentity::new(
        CACHE_FORMAT_VERSION,
        JIT_TRANSLATION_VERSION,
        JIT_ABI_VERSION,
        [0x11; 32],
        [0x22; 32],
    )
}

fn code() -> Vec<u8> {
    let mut code = Vec::new();
    code.extend_from_slice(&0xD101_83FF_u32.to_le_bytes());
    code.extend_from_slice(&0xF900_03F3_u32.to_le_bytes());
    code.extend_from_slice(&0xD65F_03C0_u32.to_le_bytes());
    code
}

fn entry(start: u64) -> CacheEntry {
    let source = format!("source-{start}").into_bytes();
    let code = code();
    CacheEntry {
        source_start: start,
        source_bytes: source.len() as u32,
        validation_bytes: source.len() as u32,
        guest_bytes: source.len() as u32,
        instruction_count: 1,
        end: BlockEnd::Return,
        boundaries: vec![InstructionBoundary {
            offset: 0,
            length: source.len() as u8,
        }],
        code: code.clone(),
        source_sha256: source_sha256(&source),
        code_sha256: source_sha256(&code),
        created_unix_ms: 1,
        last_used_unix_ms: 1,
        access_count: 0,
    }
}

fn limits() -> CacheLimits {
    CacheLimits {
        max_entries: 16,
        max_bytes: 1024 * 1024,
    }
}

fn files(path: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(path)
        .expect("read cache directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("arcjit"))
        .collect();
    files.sort();
    files
}

#[test]
fn inserts_looks_up_and_restores_an_entry() {
    let temp = TempDir::new("roundtrip");
    {
        let cache = TranslationCache::open(temp.path(), identity(), limits()).expect("open");
        cache.insert(entry(0x1000)).expect("insert");
        let stats = cache.stats();
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.stores, 1);
        assert_eq!(stats.code_bytes, code().len());
        assert!(stats.disk_bytes > stats.code_bytes);

        let hit = cache.lookup(0x1000).expect("lookup");
        assert_eq!(hit.entry.source_start, 0x1000);
        assert_eq!(hit.entry.code, code());
        assert_eq!(hit.entry.end, BlockEnd::Return);
        assert_eq!(hit.access_count, 1);
        assert_eq!(cache.stats().hits, 1);
        assert!(cache.lookup(0x2000).is_none());
        assert_eq!(cache.stats().misses, 1);
    }

    let reopened = TranslationCache::open(temp.path(), identity(), limits()).expect("reopen");
    let stats = reopened.stats();
    assert_eq!(stats.entries, 1);
    assert_eq!(
        stats.disk_bytes,
        files(temp.path())[0].metadata().unwrap().len() as usize
    );
    let hit = reopened.lookup(0x1000).expect("restored lookup");
    assert_eq!(hit.entry.code, code());
}

#[test]
fn rejects_version_and_configuration_mismatches() {
    let temp = TempDir::new("versions");
    {
        let cache = TranslationCache::open(temp.path(), identity(), limits()).expect("open");
        cache.insert(entry(0x1000)).expect("insert");
    }
    assert_eq!(files(temp.path()).len(), 1);

    let mut changed = identity();
    changed.translation_version = changed.translation_version.saturating_add(1);
    let cache = TranslationCache::open(temp.path(), changed, limits()).expect("version open");
    assert_eq!(cache.stats().entries, 0);
    assert!(cache.lookup(0x1000).is_none());
    assert_eq!(cache.stats().invalid_files, 1);
    assert!(files(temp.path()).is_empty());

    let temp = TempDir::new("config");
    {
        let cache = TranslationCache::open(temp.path(), identity(), limits()).expect("open");
        cache.insert(entry(0x1000)).expect("insert");
    }
    let mut changed = identity();
    changed.config_hash = [0x33; 32];
    let cache = TranslationCache::open(temp.path(), changed, limits()).expect("config open");
    assert_eq!(cache.stats().entries, 0);
    assert_eq!(cache.stats().invalid_files, 1);
}

#[test]
fn rejects_corrupt_truncated_and_malformed_files() {
    for kind in ["code", "boundary", "truncated", "trailing", "magic"] {
        let temp = TempDir::new(kind);
        {
            let cache = TranslationCache::open(temp.path(), identity(), limits()).expect("open");
            cache.insert(entry(0x1000)).expect("insert");
        }
        let path = files(temp.path()).remove(0);
        let mut bytes = fs::read(&path).expect("read cache file");
        match kind {
            "code" => {
                let last = bytes.len() - 1;
                bytes[last] ^= 0xff;
            }
            "boundary" => {
                bytes[262] ^= 0x01;
            }
            "truncated" => {
                bytes.truncate(bytes.len() - 1);
            }
            "trailing" => bytes.push(0xff),
            "magic" => bytes[0] ^= 0xff,
            _ => unreachable!(),
        }
        fs::write(&path, bytes).expect("write corrupt file");
        let cache =
            TranslationCache::open(temp.path(), identity(), limits()).expect("open corrupt");
        assert_eq!(cache.stats().entries, 0, "{kind}");
        assert!(cache.lookup(0x1000).is_none(), "{kind}");
        assert!(cache.stats().invalid_files >= 1, "{kind}");
    }
}

#[test]
fn rejects_invalid_entry_metadata() {
    let temp = TempDir::new("invalid");
    let cache = TranslationCache::open(temp.path(), identity(), limits()).expect("open");

    let mut bad = entry(0x1000);
    bad.code_sha256 = [0; 32];
    assert!(matches!(
        cache.insert(bad),
        Err(CacheError::InvalidEntry { .. })
    ));

    let mut bad = entry(0x1000);
    bad.boundaries[0].length = 0;
    assert!(matches!(
        cache.insert(bad),
        Err(CacheError::InvalidEntry { .. })
    ));

    let mut bad = entry(0x1000);
    bad.code.clear();
    assert!(matches!(
        cache.insert(bad),
        Err(CacheError::InvalidEntry { .. })
    ));
    assert_eq!(cache.stats().entries, 0);
}

#[test]
fn evicts_least_recently_used_entries_and_removes_files() {
    let temp = TempDir::new("eviction");
    let cache = TranslationCache::open(
        temp.path(),
        identity(),
        CacheLimits {
            max_entries: 2,
            max_bytes: 1024 * 1024,
        },
    )
    .expect("open");
    cache.insert(entry(0x1000)).expect("first");
    cache.insert(entry(0x2000)).expect("second");
    assert_eq!(cache.stats().entries, 2);
    assert!(cache.lookup(0x1000).is_some());
    cache.insert(entry(0x3000)).expect("third");
    assert_eq!(cache.stats().entries, 2);
    assert!(cache.lookup(0x1000).is_some());
    assert!(cache.lookup(0x2000).is_none());
    assert!(cache.lookup(0x3000).is_some());
    assert_eq!(files(temp.path()).len(), 2);
    assert!(cache.stats().evictions >= 1);
}

#[test]
fn byte_limit_evicts_and_identical_code_keeps_one_file_per_address() {
    let temp = TempDir::new("bytes");
    let cache = TranslationCache::open(
        temp.path(),
        identity(),
        CacheLimits {
            max_entries: 16,
            max_bytes: 300,
        },
    )
    .expect("open");
    let first = entry(0x1000);
    let source_sha256 = first.source_sha256;
    let mut second = entry(0x2000);
    second.source_sha256 = source_sha256;
    cache.insert(first).expect("first");
    assert_eq!(cache.stats().entries, 1);
    cache.insert(second).expect("second");
    let stats = cache.stats();
    assert_eq!(stats.entries, 1);
    assert!(stats.evictions >= 1);
    assert_eq!(files(temp.path()).len(), 1);

    drop(cache);
    let reopened = TranslationCache::open(temp.path(), identity(), limits()).expect("reopen");
    assert_eq!(reopened.stats().entries, 1);
}

#[test]
fn clear_removes_only_owned_files() {
    let temp = TempDir::new("clear");
    let keep = temp.path().join("keep.txt");
    let other_namespace = temp.path().join("other.arcjit");
    fs::write(&keep, b"unrelated").expect("write unrelated");
    let cache = TranslationCache::open(temp.path(), identity(), limits()).expect("open");
    cache.insert(entry(0x1000)).expect("insert");
    fs::write(&other_namespace, b"another namespace").expect("write other namespace");
    cache.clear().expect("clear");
    assert_eq!(cache.stats().entries, 0);
    assert!(keep.exists());
    assert!(other_namespace.exists());
    assert_eq!(files(temp.path()).len(), 1);
}

#[test]
fn concurrent_insert_and_lookup_are_serialised() {
    let temp = TempDir::new("concurrent");
    let cache = Arc::new(TranslationCache::open(temp.path(), identity(), limits()).expect("open"));
    let mut threads = Vec::new();
    for index in 0..8_u64 {
        let cache = Arc::clone(&cache);
        threads.push(thread::spawn(move || {
            cache.insert(entry(0x1000 + index)).expect("insert");
            assert!(cache.lookup(0x1000 + index).is_some());
        }));
    }
    for thread in threads {
        thread.join().expect("cache thread");
    }
    assert_eq!(cache.stats().entries, 8);
    assert_eq!(files(temp.path()).len(), 8);
}

#[test]
fn rejects_an_entry_larger_than_the_byte_limit() {
    let temp = TempDir::new("large");
    let cache = TranslationCache::open(
        temp.path(),
        identity(),
        CacheLimits {
            max_entries: 4,
            max_bytes: 270,
        },
    )
    .expect("open");
    assert!(matches!(
        cache.insert(entry(0x1000)),
        Err(CacheError::EntryTooLarge)
    ));
}
