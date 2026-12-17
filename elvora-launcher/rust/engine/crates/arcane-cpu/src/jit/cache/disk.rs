//! Cache-directory I/O. Only files owned by this cache are removed.

use super::{CacheError, TEMP_PREFIX};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn create_dir(path: &Path) -> Result<(), CacheError> {
    #[cfg(unix)]
    let result = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let result = fs::create_dir_all(path);
    result.map_err(|source| CacheError::Io {
        operation: "create directory",
        path: path.to_path_buf(),
        source,
    })
}

pub(crate) fn list_entries(path: &Path) -> Result<Vec<PathBuf>, CacheError> {
    let mut entries = Vec::new();
    let directory = fs::read_dir(path).map_err(|source| CacheError::Io {
        operation: "read directory",
        path: path.to_path_buf(),
        source,
    })?;
    for entry in directory {
        let entry = entry.map_err(|source| CacheError::Io {
            operation: "read directory",
            path: path.to_path_buf(),
            source,
        })?;
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("arcjit") {
            entries.push(path);
        }
    }
    entries.sort();
    Ok(entries)
}

/// Write a complete file, close it, then rename it over the destination.
pub(crate) fn write_atomic(destination: &Path, bytes: &[u8]) -> Result<(), CacheError> {
    let parent = destination
        .parent()
        .ok_or_else(|| CacheError::InvalidEntry {
            detail: "cache path has no parent".to_string(),
        })?;
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| CacheError::InvalidEntry {
            detail: "cache file name is not UTF-8".to_string(),
        })?;
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        "{TEMP_PREFIX}{name}.{}.{}.{}.tmp",
        std::process::id(),
        sequence,
        bytes.len()
    ));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file: File = options.open(&temp).map_err(|source| CacheError::Io {
        operation: "create temporary cache file",
        path: temp.clone(),
        source,
    })?;
    let result = (|| {
        file.write_all(bytes).map_err(|source| CacheError::Io {
            operation: "write temporary cache file",
            path: temp.clone(),
            source,
        })?;
        // Close before rename. This is an atomic publication for a normal process restart. We do
        // not fsync every translated block: a crash may lose the newest entry, but the loader
        // rejects a missing, partial or stale file and falls back to a fresh compilation. The
        // alternative, a synchronous fsync per block, measured milliseconds on APFS and would
        // make cache stores the dominant compile cost.
        drop(file);
        fs::rename(&temp, destination).map_err(|source| CacheError::Io {
            operation: "publish cache file",
            path: destination.to_path_buf(),
            source,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub(crate) fn remove_file(path: &Path) -> Result<(), CacheError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(CacheError::Io {
            operation: "remove cache file",
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Remove only temporary files created by this cache. Published `.arcjit` files are removed by
/// the cache index, so an unrelated file in a shared directory is never deleted blindly.
pub(crate) fn remove_temps(path: &Path) -> Result<usize, CacheError> {
    let directory = fs::read_dir(path).map_err(|source| CacheError::Io {
        operation: "read cache directory",
        path: path.to_path_buf(),
        source,
    })?;
    let mut removed = 0_usize;
    for entry in directory {
        let entry = entry.map_err(|source| CacheError::Io {
            operation: "read cache directory",
            path: path.to_path_buf(),
            source,
        })?;
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if file_name.starts_with(TEMP_PREFIX) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}
