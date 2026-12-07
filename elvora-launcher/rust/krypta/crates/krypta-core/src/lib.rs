//! KRYPTA's shared foundation.
//!
//! The crate deliberately keeps the surface small: it reuses Elvora's bounded read-only
//! `binary-reader`, adds streaming hashing, and provides an ordered thread-scoped map for
//! independent file processing. Platform crates own format knowledge; this crate owns no game
//! format and never writes to an input.

pub use binary_reader::{BinaryReader, ReadError};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// The KRYPTA library version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Errors raised by the shared processing layer.
#[derive(Debug)]
pub enum Failure {
    /// A bounded read rejected an offset or failed while reading.
    Read(ReadError),
    /// A filesystem operation failed.
    Io(io::Error),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Read(error) => error.fmt(f),
            Failure::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Failure::Read(error) => Some(error),
            Failure::Io(error) => Some(error),
        }
    }
}

impl From<ReadError> for Failure {
    fn from(error: ReadError) -> Self {
        Failure::Read(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Failure::Io(error)
    }
}

/// Hash a file without loading it into memory.
pub fn hash_file(path: &Path) -> Result<String, Failure> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_digest(hasher.finalize()))
}

/// Hash an in-memory byte slice.
pub fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_digest(hasher.finalize())
}

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let mut text = String::with_capacity(digest.as_ref().len() * 2);
    for byte in digest.as_ref() {
        use std::fmt::Write as _;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Format a byte count with binary units.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Apply `work` to every item using at most `jobs` scoped workers.
///
/// Each worker owns a contiguous chunk, so results keep the input order without a shared
/// result lock. A job count of zero is treated as one. Panics in a worker propagate from the
/// scope, matching normal thread semantics.
pub fn parallel_map_ordered<T, R, F>(items: &[T], jobs: usize, work: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let workers = jobs.max(1).min(items.len());
    let chunk_size = items.len().div_ceil(workers);
    let mut results = Vec::with_capacity(items.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in items.chunks(chunk_size) {
            handles.push(scope.spawn(|| chunk.iter().map(&work).collect::<Vec<R>>()));
        }
        for handle in handles {
            results.extend(
                handle
                    .join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload)),
            );
        }
    });
    results
}

/// A neutral, deterministic filesystem walk shared by platform crates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walk {
    /// Regular files, sorted by path.
    pub files: Vec<PathBuf>,
    /// The root directory plus every subdirectory reached.
    pub directories: usize,
    pub sidecars: usize,
    pub other_skipped: usize,
    /// Directories or entries that could not be read; a non-empty list means the walk is partial.
    pub problems: Vec<String>,
}

/// Walk a file or directory read-only, skipping AppleDouble sidecars, `.DS_Store`, symlinks and
/// other non-regular entries. A single regular file is returned as a one-item walk; a symlink or
/// special file at the root is counted as `other_skipped` and returns no files.
pub fn walk(path: &Path) -> io::Result<Walk> {
    let metadata = fs::symlink_metadata(path)?;
    let mut result = Walk {
        files: Vec::new(),
        directories: 0,
        sidecars: 0,
        other_skipped: 0,
        problems: Vec::new(),
    };
    if metadata.file_type().is_symlink() {
        result.other_skipped = 1;
        return Ok(result);
    }
    if !metadata.is_dir() {
        if metadata.is_file() {
            result.files.push(path.to_path_buf());
        } else {
            result.other_skipped = 1;
        }
        return Ok(result);
    }

    result.directories = 1;
    let mut stack = vec![path.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let read = match fs::read_dir(&directory) {
            Ok(read) => read,
            Err(error) => {
                result
                    .problems
                    .push(format!("{}: {error}", directory.display()));
                continue;
            }
        };
        let mut children = Vec::new();
        for child in read {
            match child {
                Ok(child) => children.push(child),
                Err(error) => result
                    .problems
                    .push(format!("{}: {error}", directory.display())),
            }
        }
        children.sort_by_key(|child| child.file_name());
        for child in children {
            let name = child.file_name();
            let text = name.to_string_lossy();
            if text == ".DS_Store" {
                result.other_skipped += 1;
                continue;
            }
            if text.starts_with("._") {
                result.sidecars += 1;
                continue;
            }
            let file_type = match child.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    result
                        .problems
                        .push(format!("{}: {error}", child.path().display()));
                    continue;
                }
            };
            if file_type.is_dir() {
                result.directories += 1;
                stack.push(child.path());
            } else if file_type.is_symlink() || !file_type.is_file() {
                result.other_skipped += 1;
            } else {
                result.files.push(child.path());
            }
        }
    }
    result.files.sort();
    Ok(result)
}

/// Open a file through the bounded reader.
pub fn open(path: &Path) -> Result<BinaryReader<File>, ReadError> {
    BinaryReader::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn scratch(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("krypta-core-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn hashes_bytes_and_files() {
        assert_eq!(
            hash_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let dir = scratch("hash");
        let path = dir.join("input.bin");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"abc").unwrap();
        drop(file);
        assert_eq!(hash_file(&path).unwrap(), hash_bytes(b"abc"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parallel_results_keep_input_order() {
        let items: Vec<u32> = (0..100).collect();
        let result = parallel_map_ordered(&items, 8, |value| value * 2);
        assert_eq!(result, (0..100).map(|value| value * 2).collect::<Vec<_>>());
        assert!(parallel_map_ordered::<u32, u32, _>(&[], 8, |_| 0).is_empty());
    }

    #[test]
    fn formats_binary_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(2 << 20), "2.0 MiB");
    }

    #[test]
    fn bounded_reader_rejects_a_range_past_the_end() {
        let dir = scratch("bounds");
        let path = dir.join("small.bin");
        std::fs::write(&path, [1u8; 4]).unwrap();
        let mut reader = open(&path).unwrap();
        assert!(reader.read_exact_at(3, &mut [0u8; 2]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
