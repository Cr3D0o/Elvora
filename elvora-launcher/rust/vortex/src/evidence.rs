//! Bounded parsing of the runtime's pipeline evidence files: the prebuilt index and the warm
//! done/bad ledgers. Swift keeps the models and the UI; the byte-level rules live here.

use serde::Serialize;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::Path;

/// The index is a tag plus one key per prebuilt pipeline; a larger app-owned file is refused.
pub const INDEX_MAX_BYTES: u64 = 16 << 20;
/// Two text ledgers cannot legitimately exceed this; a larger app-owned file is refused.
pub const LEDGER_MAX_BYTES: u64 = 16 << 20;

/// The verified keys of `prebuilt-pipelines.txt`. `verified` is true when the whole file is valid
/// UTF-8 and at least one key follows the tag line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrebuildIndex {
    pub verified: bool,
    pub keys: Vec<String>,
}

/// The runtime's `warm-done.txt` and `warm-bad.txt` records, filtered to one exact runtime
/// fingerprint. A legacy or foreign line is evidence, never a reason to call this cache warm.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmLedger {
    pub current_done: usize,
    pub current_bad: usize,
    pub foreign: usize,
    pub malformed: usize,
    /// A ledger exists but could not be read as text. This is corrupt state, not an empty one.
    pub unreadable: bool,
    pub bad_keys: Vec<String>,
}

fn is_key(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Swift's `.whitespaces` excludes the newline-class characters that `char::is_whitespace`
/// includes, so trimming uses the same set as the old parser.
pub(crate) fn is_swift_whitespace(character: char) -> bool {
    character.is_whitespace()
        && !matches!(
            character,
            '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        )
}

fn index_key(line: &str) -> Option<String> {
    let key = line.trim_matches(is_swift_whitespace);
    if is_key(key) {
        Some(key.to_ascii_lowercase())
    } else {
        None
    }
}

/// Reads `prebuilt-pipelines.txt`: the first non-empty line is the library tag, every following
/// non-empty line is one successfully stored key. Invalid UTF-8, a missing file, a non-regular
/// file or an oversized file is unverified rather than guessed. When `matching` is supplied, only
/// selected keys are returned; `verified` still reflects the whole index.
pub fn read_prebuild_index(path: &Path, matching: Option<&[String]>) -> PrebuildIndex {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return PrebuildIndex::default();
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > INDEX_MAX_BYTES
    {
        return PrebuildIndex::default();
    }
    let Ok(bytes) = fs::read(path) else {
        return PrebuildIndex::default();
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return PrebuildIndex::default();
    };
    let selected: Option<HashSet<&str>> =
        matching.map(|values| values.iter().map(String::as_str).collect());
    let mut keys = Vec::new();
    let mut first = true;
    let mut found = false;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() {
            continue;
        }
        if first {
            first = false;
            continue;
        }
        if let Some(key) = index_key(line) {
            found = true;
            if let Some(selected) = &selected {
                if !selected.contains(key.as_str()) {
                    continue;
                }
            }
            keys.push(key);
        }
    }
    PrebuildIndex {
        verified: found,
        keys,
    }
}

fn is_newline(character: char) -> bool {
    matches!(
        character,
        '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

/// Splits on the same newline set as Swift's `Character.isNewline`, treating CRLF as one break.
pub(crate) fn split_newlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0_usize;
    let mut characters = text.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if !is_newline(character) {
            continue;
        }
        lines.push(&text[start..index]);
        if character == '\r' {
            if let Some(&(next_index, '\n')) = characters.peek() {
                characters.next();
                start = next_index + 1;
                continue;
            }
        }
        start = index + character.len_utf8();
    }
    if start <= text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Parses the runtime's warm ledgers for one exact fingerprint. A missing ledger is empty; an
/// existing ledger that is not a bounded regular UTF-8 file sets `unreadable`.
pub fn parse_warm_ledger(done: &Path, bad: &Path, fingerprint: &str) -> WarmLedger {
    let mut ledger = WarmLedger::default();
    let mut bad_keys = BTreeSet::new();
    for (path, is_bad) in [(done, false), (bad, true)] {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                ledger.unreadable = true;
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            // A broken symlink looks missing to Swift's fileExists; a live symlink is not a
            // regular ledger and makes the ledger unreadable.
            if fs::metadata(path).is_ok() {
                ledger.unreadable = true;
            }
            continue;
        }
        if !metadata.is_file() || metadata.len() > LEDGER_MAX_BYTES {
            ledger.unreadable = true;
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            ledger.unreadable = true;
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            ledger.unreadable = true;
            continue;
        };
        for line in split_newlines(text) {
            let trimmed = line.trim_matches(is_swift_whitespace);
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if is_bad {
                if parts.len() >= 3 && parts[0] == fingerprint && is_key(parts[1]) {
                    ledger.current_bad += 1;
                    bad_keys.insert(parts[1].to_ascii_lowercase());
                } else if parts.len() >= 2 && is_key(parts[0]) {
                    // The old two-token form has no fingerprint. It belongs to no trustworthy
                    // runtime boundary and is never skipped as current.
                    ledger.foreign += 1;
                } else if parts.len() >= 2 && parts[0] == fingerprint {
                    ledger.malformed += 1;
                } else {
                    ledger.foreign += 1;
                }
            } else if parts.len() == 2 && parts[0] == fingerprint && is_key(parts[1]) {
                ledger.current_done += 1;
            } else {
                ledger.foreign += 1;
            }
        }
    }
    ledger.bad_keys = bad_keys.into_iter().collect();
    ledger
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
            "elvora-evidence-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn key(value: u32) -> String {
        format!("{value:032x}")
    }

    #[test]
    fn index_reads_keys_and_filters_selected_ones() {
        let folder = temp_folder("index");
        let index = folder.join("prebuilt-pipelines.txt");
        let first = key(1);
        let second = key(2);
        fs::write(
            &index,
            format!("{}\n{first}\n{second}\nnot-a-key\n", "f".repeat(64)),
        )
        .unwrap();
        let all = read_prebuild_index(&index, None);
        assert!(all.verified);
        assert_eq!(all.keys, vec![first.clone(), second.clone()]);
        let selected = read_prebuild_index(&index, Some(std::slice::from_ref(&second)));
        assert!(selected.verified);
        assert_eq!(selected.keys, vec![second]);
        let none = read_prebuild_index(&index, Some(&[key(3)]));
        assert!(none.verified);
        assert!(none.keys.is_empty());

        let tag_only = folder.join("tag-only.txt");
        fs::write(&tag_only, "tag\n").unwrap();
        assert_eq!(
            read_prebuild_index(&tag_only, None),
            PrebuildIndex::default()
        );

        let leading_blank = folder.join("leading-blank.txt");
        fs::write(&leading_blank, format!("\ntag\n{first}\n")).unwrap();
        let read = read_prebuild_index(&leading_blank, None);
        assert!(read.verified);
        assert_eq!(read.keys, vec![first.clone()]);

        let malformed = folder.join("malformed.txt");
        fs::write(
            &malformed,
            [format!("tag\n{first}\n").as_bytes(), &[0xff]].concat(),
        )
        .unwrap();
        assert_eq!(
            read_prebuild_index(&malformed, None),
            PrebuildIndex::default()
        );
        assert_eq!(
            read_prebuild_index(&malformed, Some(&[first])),
            PrebuildIndex::default()
        );
        assert_eq!(
            read_prebuild_index(&folder.join("missing.txt"), None),
            PrebuildIndex::default()
        );
        assert_eq!(read_prebuild_index(&folder, None), PrebuildIndex::default());
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn ledger_scopes_current_entries_and_preserves_legacy_evidence() {
        let folder = temp_folder("ledger");
        let fingerprint = "0123456789abcdef";
        let done = folder.join("warm-done.txt");
        let bad = folder.join("warm-bad.txt");
        fs::write(
            &bad,
            format!(
                "otherfingerprint {}\n{fingerprint} {} crashed\n{} legacy-failure\n{fingerprint} malformed\n",
                key(2),
                key(3),
                key(4)
            ),
        )
        .unwrap();
        fs::write(
            &done,
            format!("{fingerprint} {}\notherfingerprint {}\n", key(1), key(2)),
        )
        .unwrap();
        let ledger = parse_warm_ledger(&done, &bad, fingerprint);
        assert_eq!(ledger.current_done, 1);
        assert_eq!(ledger.current_bad, 1);
        assert_eq!(ledger.foreign, 3);
        assert_eq!(ledger.malformed, 1);
        assert_eq!(ledger.bad_keys, vec![key(3)]);
        assert!(!ledger.unreadable);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn ledger_handles_crlf_unicode_newlines_and_unreadable_files() {
        let folder = temp_folder("ledger-lines");
        let fingerprint = "fp";
        let done = folder.join("warm-done.txt");
        let bad = folder.join("warm-bad.txt");
        fs::write(
            &done,
            format!(
                "{fingerprint} {}\r\n{fingerprint} {}\u{2028}",
                key(1),
                key(2)
            ),
        )
        .unwrap();
        fs::write(&bad, format!("{fingerprint} {} crashed\r", key(3))).unwrap();
        let ledger = parse_warm_ledger(&done, &bad, fingerprint);
        assert_eq!(ledger.current_done, 2);
        assert_eq!(ledger.current_bad, 1);
        assert_eq!(ledger.bad_keys, vec![key(3)]);
        assert!(!ledger.unreadable);

        let missing = folder.join("missing.txt");
        let empty = parse_warm_ledger(&missing, &missing, fingerprint);
        assert!(!empty.unreadable);
        assert_eq!(empty.current_done + empty.current_bad + empty.foreign, 0);

        let directory = parse_warm_ledger(&folder, &missing, fingerprint);
        assert!(directory.unreadable);

        let invalid = folder.join("invalid.txt");
        fs::write(&invalid, [0xff_u8, 0xfe]).unwrap();
        assert!(parse_warm_ledger(&invalid, &missing, fingerprint).unreadable);

        let huge = folder.join("huge.txt");
        fs::File::create(&huge)
            .unwrap()
            .set_len(LEDGER_MAX_BYTES + 1)
            .unwrap();
        assert!(parse_warm_ledger(&huge, &missing, fingerprint).unreadable);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn index_does_not_trim_newline_class_whitespace() {
        let folder = temp_folder("whitespace");
        let index = folder.join("prebuilt-pipelines.txt");
        fs::write(&index, format!("tag\n\u{000B}{}\n", key(1))).unwrap();
        assert_eq!(read_prebuild_index(&index, None), PrebuildIndex::default());
        let _ = fs::remove_dir_all(&folder);
    }

    #[cfg(unix)]
    #[test]
    fn index_and_ledger_reject_symlinks() {
        use std::os::unix::fs::symlink;

        let folder = temp_folder("symlinks");
        let real_index = folder.join("real-index.txt");
        let link_index = folder.join("link-index.txt");
        fs::write(&real_index, format!("tag\n{}\n", key(1))).unwrap();
        symlink(&real_index, &link_index).unwrap();
        assert_eq!(
            read_prebuild_index(&link_index, None),
            PrebuildIndex::default()
        );

        let real_done = folder.join("real-done.txt");
        let link_done = folder.join("link-done.txt");
        let missing = folder.join("missing.txt");
        fs::write(&real_done, format!("fp {}\n", key(1))).unwrap();
        symlink(&real_done, &link_done).unwrap();
        let ledger = parse_warm_ledger(&link_done, &missing, "fp");
        assert!(ledger.unreadable);
        assert_eq!(ledger.current_done, 0);

        let broken = folder.join("broken.txt");
        symlink(folder.join("nowhere.txt"), &broken).unwrap();
        assert_eq!(read_prebuild_index(&broken, None), PrebuildIndex::default());
        assert!(!parse_warm_ledger(&broken, &missing, "fp").unreadable);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn evidence_serializes_camel_case_fields() {
        let index = serde_json::to_value(PrebuildIndex {
            verified: true,
            keys: vec!["a".repeat(32)],
        })
        .unwrap();
        assert_eq!(index["verified"], true);
        assert_eq!(index["keys"].as_array().map(Vec::len), Some(1));
        let ledger = serde_json::to_value(WarmLedger {
            current_done: 1,
            current_bad: 2,
            foreign: 3,
            malformed: 4,
            unreadable: true,
            bad_keys: vec!["b".repeat(32)],
        })
        .unwrap();
        assert_eq!(ledger["currentDone"], 1);
        assert_eq!(ledger["currentBad"], 2);
        assert_eq!(ledger["badKeys"].as_array().map(Vec::len), Some(1));
    }
}
