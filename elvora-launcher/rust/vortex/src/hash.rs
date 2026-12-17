use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Lowercase hexadecimal SHA-256 of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Lowercase hexadecimal SHA-256 of `bytes`.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Only a complete 64-character hexadecimal digest is accepted. Whitespace is trimmed and
/// upper-case hex is lowered; anything else returns `None` so callers fall back to hashing.
pub fn normalize_sha256(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

/// A readable regular file is required. A missing or unreadable path is `Unreadable`; an
/// existing path that is not a regular file (for example a directory) is `NotAFile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileError {
    Unreadable(PathBuf),
    NotAFile(PathBuf),
}

fn open_regular(path: &Path) -> Result<(File, u64), FileError> {
    match fs::metadata(path) {
        Err(_) => Err(FileError::Unreadable(path.to_path_buf())),
        Ok(metadata) if !metadata.is_file() => Err(FileError::NotAFile(path.to_path_buf())),
        Ok(metadata) => match File::open(path) {
            Ok(file) => Ok((file, metadata.len())),
            Err(_) => Err(FileError::Unreadable(path.to_path_buf())),
        },
    }
}

pub fn validate_regular_file(path: &Path) -> Result<(), FileError> {
    open_regular(path).map(|_| ())
}

/// Streams a file in 1 MiB chunks so a multi-gigabyte title executable never becomes one
/// allocation. The file must be a readable regular file.
pub fn file_size_and_sha256(path: &Path) -> Result<(i64, String), FileError> {
    let (mut file, len) = open_regular(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| FileError::Unreadable(path.to_path_buf()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok((
        i64::try_from(len).unwrap_or(i64::MAX),
        hex(&hasher.finalize()),
    ))
}

pub fn sha256_file(path: &Path) -> Result<String, FileError> {
    file_size_and_sha256(path).map(|(_, hash)| hash)
}
