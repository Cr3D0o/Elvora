//! The small, cross-platform part of `victory warm`: fingerprints, the
//! `warm-done.txt`/`warm-bad.txt` ledgers, selection-file validation and the
//! ordered early-pipeline list. Keeping this separate from `known.rs` means
//! its tests run on every host, not only where the D3D12 host exists.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Write};
use std::path::Path;

/// A manifest is at most a few hundred KiB; a selection larger than this is
/// not one Elvora wrote and is refused before workers start.
pub const MAX_SELECTION_BYTES: u64 = 8 << 20;
pub const MAX_SELECTION_LINES: usize = 100_000;
pub const MAX_LEDGER_BYTES: u64 = 16 << 20;

/// Read a warm ledger or early-pipeline list with a hard a-priori size bound. A missing file is
/// an empty list; a larger or non-regular file is an error, never silently treated as empty.
pub fn read_text(path: &Path) -> io::Result<String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_file() || metadata.len() > MAX_LEDGER_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} is not a regular file within {MAX_LEDGER_BYTES} bytes",
                        path.display()
                    ),
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error),
    }
    std::fs::read_to_string(path)
}

/// What the two ledgers say about one runtime fingerprint. Foreign entries
/// (another fingerprint, or a legacy two-token bad line) are kept for
/// diagnostics but never decide what this run skips.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ledger {
    pub current_done: HashSet<String>,
    pub current_bad: HashMap<String, String>,
    pub foreign: usize,
    pub malformed: usize,
}

impl Ledger {
    pub fn current_bad_keys(&self) -> HashSet<&str> {
        self.current_bad.keys().map(String::as_str).collect()
    }
}

/// The runtime fingerprint: the translator's identity plus the launcher's
/// driver identity. A bare host driver number is not a D3DMetal identity: under
/// Wine it is always zero, so it must not be the only driver input. When no
/// launcher identity is supplied the marker is explicit and a warning is
/// printed by `known::fingerprint`.
pub fn fingerprint(translation: &[u8], driver: Option<&str>) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"victory-warm-v2\0");
    h.update(translation);
    h.update(b"\0driver\0");
    match driver.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => h.update(value.as_bytes()),
        None => h.update(b"driver-unknown"),
    };
    h.finalize().to_hex()[..16].to_owned()
}

pub fn is_key(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A line is current only when it starts with this run's fingerprint and has a
/// key. A two-token line is the legacy `<key> <why>` form and is foreign. A
/// line with the current fingerprint but no key/reason is malformed.
fn current_bad<'a>(line: &'a str, fingerprint: &str) -> Option<(&'a str, &'a str)> {
    let mut parts = line.splitn(3, ' ');
    let first = parts.next()?;
    if first != fingerprint {
        return None;
    }
    let key = parts.next()?;
    let why = parts.next()?;
    if !is_key(key) || why.trim().is_empty() {
        return None;
    }
    Some((key, why))
}

fn current_done<'a>(line: &'a str, fingerprint: &str) -> Option<&'a str> {
    let mut parts = line.split_whitespace();
    let first = parts.next()?;
    let key = parts.next()?;
    if first != fingerprint || parts.next().is_some() || !is_key(key) {
        return None;
    }
    Some(key)
}

pub fn parse_done(text: &str, fingerprint: &str) -> Ledger {
    let mut ledger = Ledger::default();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(key) = current_done(line, fingerprint) {
            ledger.current_done.insert(key.to_ascii_lowercase());
            continue;
        }
        let mut parts = line.split_whitespace();
        let first = parts.next().unwrap_or_default();
        if is_key(first) && parts.next().is_some_and(is_key) {
            ledger.foreign += 1;
        } else {
            ledger.malformed += 1;
        }
    }
    ledger
}

pub fn parse_bad(text: &str, fingerprint: &str) -> Ledger {
    let mut ledger = Ledger::default();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some((key, why)) = current_bad(line, fingerprint) {
            ledger
                .current_bad
                .insert(key.to_ascii_lowercase(), why.to_owned());
            continue;
        }
        let mut parts = line.split_whitespace();
        let first = parts.next().unwrap_or_default();
        // The legacy form is `<32-hex key> <why>`; a future or current form has
        // a fingerprint first and is foreign to this run, not malformed.
        let second = parts.next().unwrap_or_default();
        if first == fingerprint {
            ledger.malformed += 1;
        } else if is_key(second) || is_key(first) {
            ledger.foreign += 1;
        } else {
            ledger.malformed += 1;
        }
    }
    ledger
}

/// Keep every current done entry, remove duplicate current keys, and preserve
/// foreign/malformed lines byte-for-byte. A retry rewrites the key once.
pub fn compact_done(text: &str, fingerprint: &str) -> String {
    let mut seen = HashSet::new();
    let mut out = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(key) = current_done(line, fingerprint) {
            if seen.insert(key.to_ascii_lowercase()) {
                out.push_str(line);
                out.push('\n');
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Remove current bad entries for keys that succeeded on this run. Foreign and
/// malformed lines are retained as diagnostics; current entries for keys that
/// were not selected or failed again stay.
pub fn compact_bad(text: &str, fingerprint: &str, succeeded: &HashSet<String>) -> String {
    let mut seen = HashSet::new();
    let mut out = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some((key, _)) = current_bad(line, fingerprint) {
            let key = key.to_ascii_lowercase();
            if succeeded.contains(&key) || !seen.insert(key) {
                continue;
            }
            out.push_str(line);
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// One current-format bad line.
pub fn bad_line(fingerprint: &str, key: &str, why: &str) -> String {
    let why = why.replace(['\r', '\n'], " ");
    format!("{fingerprint} {key} {why}\n")
}

/// Replace a ledger without exposing a half-written file to the next run.
pub fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

pub fn compact_file(
    path: &Path,
    fingerprint: &str,
    succeeded: &HashSet<String>,
    bad: bool,
) -> io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let rewritten = if bad {
        compact_bad(&text, fingerprint, succeeded)
    } else {
        compact_done(&text, fingerprint)
    };
    if rewritten != text {
        write_atomic(path, &rewritten)?;
    }
    Ok(())
}

/// The first-occurrence order of the keys in `early-pipelines.txt`, as indices
/// into the known key list. Unknown and malformed entries are ignored; the
/// caller applies `--limit` after this and after done/bad filtering.
pub fn ordered_keys(keys: &[String], early: &str) -> Vec<usize> {
    let index: HashMap<&str, usize> = keys
        .iter()
        .enumerate()
        .map(|(at, key)| (key.as_str(), at))
        .collect();
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    for line in early.lines() {
        let key = line.trim().to_ascii_lowercase();
        if !is_key(&key) || !seen.insert(key.clone()) {
            continue;
        }
        if let Some(&at) = index.get(key.as_str()) {
            ordered.push(at);
        }
    }
    ordered
}

#[derive(Debug, PartialEq, Eq)]
pub enum SelectionError {
    TooLarge(u64),
    TooManyLines(usize),
    InvalidKey(String),
    Empty,
}

impl fmt::Display for SelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SelectionError::TooLarge(bytes) => write!(
                f,
                "the pipeline selection is {bytes} bytes; the limit is {MAX_SELECTION_BYTES}"
            ),
            SelectionError::TooManyLines(lines) => write!(
                f,
                "the pipeline selection has {lines} lines; the limit is {MAX_SELECTION_LINES}"
            ),
            SelectionError::InvalidKey(value) => {
                write!(
                    f,
                    "the pipeline selection contains an invalid key: {value:?}"
                )
            }
            SelectionError::Empty => write!(f, "the pipeline selection is empty"),
        }
    }
}

impl std::error::Error for SelectionError {}

/// Read and validate the selection file before any worker is started. Blank
/// lines are allowed; every non-blank line must be one 32-hex key.
pub fn read_selection(path: &Path) -> Result<String, SelectionError> {
    let bytes = std::fs::metadata(path)
        .map_err(|_| SelectionError::Empty)
        .map(|metadata| metadata.len())?;
    if bytes == 0 {
        return Err(SelectionError::Empty);
    }
    if bytes > MAX_SELECTION_BYTES {
        return Err(SelectionError::TooLarge(bytes));
    }
    let text = std::fs::read_to_string(path).map_err(|_| SelectionError::Empty)?;
    let mut lines = 0usize;
    let mut keys = Vec::new();
    for line in text.lines() {
        let key = line.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        lines += 1;
        if lines > MAX_SELECTION_LINES {
            return Err(SelectionError::TooManyLines(lines));
        }
        if !is_key(&key) {
            return Err(SelectionError::InvalidKey(line.to_owned()));
        }
        keys.push(key);
    }
    if keys.is_empty() {
        return Err(SelectionError::Empty);
    }
    Ok(keys.join("\n") + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "0123456789abcdef";
    const KEY: &str = "00112233445566778899aabbccddeeff";
    const KEY2: &str = "ffeeddccbbaa99887766554433221100";

    #[test]
    fn bad_entries_are_scoped_to_the_current_fingerprint() {
        let text = format!("{FP} {KEY} hung\notherfingerprint {KEY2} old\n{KEY} legacy\n");
        let ledger = parse_bad(&text, FP);
        assert_eq!(ledger.current_bad.len(), 1);
        assert_eq!(
            ledger.current_bad.get(KEY).map(String::as_str),
            Some("hung")
        );
        assert_eq!(ledger.foreign, 2);
        assert_eq!(ledger.malformed, 0);
    }

    #[test]
    fn compaction_removes_only_successful_current_bad_entries() {
        let text = format!(
            "{FP} {KEY} hung\n{FP} {KEY2} crashed\notherfingerprint {KEY} old\n{KEY} legacy\n"
        );
        let succeeded = HashSet::from([KEY.to_owned()]);
        let compacted = compact_bad(&text, FP, &succeeded);
        assert!(!compacted.contains(&format!("{FP} {KEY}")));
        assert!(compacted.contains(KEY2));
        assert!(compacted.contains("otherfingerprint"));
        assert!(compacted.contains("legacy"));
        let ledger = parse_bad(&compacted, FP);
        assert_eq!(ledger.current_bad.len(), 1);
        assert_eq!(ledger.foreign, 2);
    }

    #[test]
    fn done_compaction_deduplicates_without_dropping_foreign_lines() {
        let text = format!("{FP} {KEY}\n{FP} {KEY}\notherfingerprint {KEY2}\n");
        let compacted = compact_done(&text, FP);
        assert_eq!(compacted.matches(KEY).count(), 1);
        assert!(compacted.contains("otherfingerprint"));
    }

    #[test]
    fn ordered_used_preserves_first_occurrence_not_lexical_order() {
        let keys = vec![KEY.to_owned(), KEY2.to_owned()];
        let early = format!("{KEY2}\n{KEY}\n{KEY2}\nunknown\n");
        assert_eq!(ordered_keys(&keys, &early), vec![1, 0]);
    }

    #[test]
    fn selection_refuses_empty_invalid_and_oversized_files() {
        let dir = std::env::temp_dir().join(format!("warm-ledger-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.txt");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(read_selection(&empty), Err(SelectionError::Empty));
        let bad = dir.join("bad.txt");
        std::fs::write(&bad, "not-a-key\n").unwrap();
        assert!(matches!(
            read_selection(&bad),
            Err(SelectionError::InvalidKey(_))
        ));
        let good = dir.join("good.txt");
        std::fs::write(&good, format!("{KEY}\n{KEY2}\n")).unwrap();
        assert_eq!(read_selection(&good).unwrap().lines().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fingerprint_changes_with_driver_and_translation() {
        let translation = [7u8; 32];
        let a = fingerprint(&translation, Some("d3dm-3.0"));
        let b = fingerprint(&translation, Some("d3dm-3.1"));
        let c = fingerprint(&translation, None);
        assert_eq!(a.len(), 16);
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_eq!(c, fingerprint(&translation, Some("  ")));
    }

    #[test]
    fn ledger_reads_are_bounded_and_a_missing_file_is_empty() {
        let dir = std::env::temp_dir().join(format!("warm-ledger-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.txt");
        assert_eq!(read_text(&missing).unwrap(), "");
        let oversized = dir.join("oversized.txt");
        std::fs::write(&oversized, "x").unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&oversized)
            .unwrap();
        file.set_len(MAX_LEDGER_BYTES + 1).unwrap();
        assert!(read_text(&oversized).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
