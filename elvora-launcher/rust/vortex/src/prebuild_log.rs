//! Bounded parsing of the runtime's prebuild ledger output. Swift keeps the model and the UI;
//! the line grammar and UTF-8 rules live here.

use serde::Serialize;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// The runtime's two prebuild summary forms:
/// `selection    N requested keys, M matched keys, U unmatched keys`
/// `pipelines    R records, D s: ...; A already prebuilt, L loaded, N newly built, F refused`
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrebuildOutput {
    pub ledger_version: Option<i64>,
    pub requested: Option<i64>,
    pub matched: Option<i64>,
    pub unmatched: Option<i64>,
    pub records: Option<i64>,
    pub already_prebuilt: Option<i64>,
    pub loaded: Option<i64>,
    pub newly_built: Option<i64>,
    pub refused: Option<i64>,
    pub excluded: Option<i64>,
    pub duplicates: Option<i64>,
    pub unkeyable: Option<i64>,
    pub duration_seconds: Option<f64>,
}

impl PrebuildOutput {
    pub fn completed(&self) -> bool {
        self.requested.is_some() && self.matched.is_some() && self.newly_built.is_some()
    }
}

fn take_digits(text: &str) -> Option<(&str, &str)> {
    let end = text
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if end == 0 {
        return None;
    }
    Some((&text[..end], &text[end..]))
}

/// Swift's `Int(...)` is a 64-bit signed value on macOS. A captured count above `i64::MAX`
/// matches the grammar but becomes `nil`, so the field is cleared without failing the line.
fn swift_int(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok()
}

fn skip_whitespace(text: &str) -> Option<&str> {
    let trimmed = text.trim_start_matches(char::is_whitespace);
    if trimmed.len() == text.len() {
        None
    } else {
        Some(trimmed)
    }
}

fn parse_ledger(line: &str) -> Option<Option<i64>> {
    let rest = line.strip_prefix("prebuild-ledger v")?;
    let (version, rest) = take_digits(rest)?;
    rest.is_empty().then(|| swift_int(version))
}

fn parse_selection(line: &str) -> Option<(Option<i64>, Option<i64>, Option<i64>)> {
    let rest = skip_whitespace(line.strip_prefix("selection")?)?;
    let (requested, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" requested keys, ")?;
    let (matched, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" matched keys, ")?;
    let (unmatched, rest) = take_digits(rest)?;
    rest.strip_prefix(" unmatched keys")
        .is_some_and(str::is_empty)
        .then(|| {
            (
                swift_int(requested),
                swift_int(matched),
                swift_int(unmatched),
            )
        })
}

fn take_duration(text: &str) -> Option<(Option<f64>, &str)> {
    let end = text
        .bytes()
        .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
        .count();
    if end == 0 {
        return None;
    }
    let raw = &text[..end];
    Some((raw.parse::<f64>().ok(), &text[end..]))
}

fn parse_pipelines(line: &str) -> Option<PrebuildOutput> {
    let rest = skip_whitespace(line.strip_prefix("pipelines")?)?;
    let (records, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" records, ")?;
    let (duration, rest) = take_duration(rest)?;
    let rest = rest.strip_prefix(" s: ")?;
    let (excluded, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" excluded, ")?;
    let (duplicates, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" duplicates, ")?;
    let (unkeyable, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" without a key; ")?;
    let (already_prebuilt, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" already prebuilt, ")?;
    let (loaded, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" loaded, ")?;
    let (newly_built, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(" newly built, ")?;
    let (refused, rest) = take_digits(rest)?;
    if !rest.strip_prefix(" refused").is_some_and(str::is_empty) {
        return None;
    }
    Some(PrebuildOutput {
        records: swift_int(records),
        duration_seconds: duration,
        excluded: swift_int(excluded),
        duplicates: swift_int(duplicates),
        unkeyable: swift_int(unkeyable),
        already_prebuilt: swift_int(already_prebuilt),
        loaded: swift_int(loaded),
        newly_built: swift_int(newly_built),
        refused: swift_int(refused),
        ..PrebuildOutput::default()
    })
}

fn consume(line: &str, output: &mut PrebuildOutput) {
    if line.starts_with("prebuild-ledger ") {
        if let Some(version) = parse_ledger(line) {
            output.ledger_version = version;
        }
    } else if line.starts_with("selection ") {
        if let Some((requested, matched, unmatched)) = parse_selection(line) {
            output.requested = requested;
            output.matched = matched;
            output.unmatched = unmatched;
        }
    } else if line.starts_with("pipelines ") {
        if let Some(parsed) = parse_pipelines(line) {
            output.records = parsed.records;
            output.duration_seconds = parsed.duration_seconds;
            output.excluded = parsed.excluded;
            output.duplicates = parsed.duplicates;
            output.unkeyable = parsed.unkeyable;
            output.already_prebuilt = parsed.already_prebuilt;
            output.loaded = parsed.loaded;
            output.newly_built = parsed.newly_built;
            output.refused = parsed.refused;
        }
    }
}

/// Parses an in-memory runtime log. A newline is LF, CR, CRLF or the Unicode line separators.
pub fn parse_prebuild_output(text: &str) -> Option<PrebuildOutput> {
    let mut output = PrebuildOutput::default();
    for line in text.split([
        '\n', '\u{000B}', '\u{000C}', '\r', '\u{0085}', '\u{2028}', '\u{2029}',
    ]) {
        consume(line, &mut output);
    }
    output.completed().then_some(output)
}

/// Streams a runtime log one line at a time so peak memory stays at the read buffer plus the
/// longest line. Invalid UTF-8, a missing or unreadable file and an incomplete summary return
/// `None`.
pub fn parse_prebuild_log(path: &Path) -> Option<PrebuildOutput> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut output = PrebuildOutput::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).ok()?;
        if read == 0 {
            break;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let text = std::str::from_utf8(&line).ok()?;
        consume(text, &mut output);
    }
    output.completed().then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "elvora-prebuild-log-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn parses_the_two_summary_forms_and_requires_the_full_ledger() {
        let text = "prebuild-ledger v2\n\
            selection    962 requested keys, 849 matched keys, 113 unmatched keys\n\
            pipelines    28164 records, 6.8 s: 27140 excluded, 0 duplicates, 1019 without a key; 0 already prebuilt, 0 loaded, 849 newly built, 0 refused\n";
        let parsed = parse_prebuild_output(text).unwrap();
        assert_eq!(parsed.ledger_version, Some(2));
        assert_eq!(parsed.requested, Some(962));
        assert_eq!(parsed.matched, Some(849));
        assert_eq!(parsed.unmatched, Some(113));
        assert_eq!(parsed.records, Some(28_164));
        assert_eq!(parsed.duration_seconds, Some(6.8));
        assert_eq!(parsed.excluded, Some(27_140));
        assert_eq!(parsed.unkeyable, Some(1_019));
        assert_eq!(parsed.newly_built, Some(849));
        assert_eq!(parsed.refused, Some(0));
        assert!(parse_prebuild_output(
            "selection 1 requested keys, 1 matched keys, 0 unmatched keys\n\
             pipelines 1 records, 1.0 s: 0 excluded, 0 duplicates, 0 without a key; 0 already prebuilt, 0 loaded, 1 newly built, 0 refused\n"
        )
        .is_some());
        assert!(parse_prebuild_output(
            "selection 1 requested keys, 1 matched keys, 0 unmatched keys"
        )
        .is_none());
        assert!(parse_prebuild_output("pipelines 1 records, 1.0 s: 0 excluded").is_none());
    }

    #[test]
    fn streams_crlf_files_without_a_final_newline_and_rejects_bad_utf8() {
        let folder = temp_folder("stream");
        let log = folder.join("prebuild.log");
        let text = "noise\r\nprebuild-ledger v2\r\nselection    2 requested keys, 1 matched keys, 1 unmatched keys\r\n\
            pipelines    4 records, 1.5 s: 2 excluded, 0 duplicates, 0 without a key; 0 already prebuilt, 0 loaded, 1 newly built, 0 refused";
        fs::write(&log, text).unwrap();
        let streamed = parse_prebuild_log(&log).unwrap();
        let in_memory = parse_prebuild_output(text).unwrap();
        assert_eq!(streamed, in_memory);

        let invalid = folder.join("invalid.log");
        let mut bytes = vec![0xFF, 0x0A];
        bytes.extend_from_slice(text.as_bytes());
        fs::write(&invalid, bytes).unwrap();
        assert!(parse_prebuild_log(&invalid).is_none());
        assert!(parse_prebuild_log(&folder.join("missing.log")).is_none());
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn splits_vertical_tab_and_form_feed_and_clears_overflowing_counts() {
        let text = "selection 1 requested keys, 1 matched keys, 0 unmatched keys\u{000B}\
            pipelines 18446744073709551615 records, . s: 0 excluded, 0 duplicates, 0 without a key; 0 already prebuilt, 0 loaded, 1 newly built, 0 refused\u{000C}";
        let parsed = parse_prebuild_output(text).unwrap();
        assert_eq!(parsed.records, None);
        assert_eq!(parsed.newly_built, Some(1));
        let huge_selection = "selection 18446744073709551615 requested keys, 1 matched keys, 0 unmatched keys\n\
            pipelines 1 records, 1.0 s: 0 excluded, 0 duplicates, 0 without a key; 0 already prebuilt, 0 loaded, 1 newly built, 0 refused\n";
        assert!(parse_prebuild_output(huge_selection).is_none());
    }

    #[test]
    fn accepts_a_malformed_duration_without_dropping_the_other_counts() {
        let text = "selection 1 requested keys, 1 matched keys, 0 unmatched keys\n\
            pipelines 1 records, . s: 0 excluded, 0 duplicates, 0 without a key; 0 already prebuilt, 0 loaded, 1 newly built, 0 refused\n";
        let parsed = parse_prebuild_output(text).unwrap();
        assert_eq!(parsed.duration_seconds, None);
        assert_eq!(parsed.newly_built, Some(1));
    }
}
