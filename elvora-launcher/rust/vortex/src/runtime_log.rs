//! Bounded parsing of the runtime log evidence: pipeline counters, the pipeline-ahead summary
//! and the first frame timestamps. Swift keeps the models and the UI; the log grammar lives here.

use crate::evidence::{is_swift_whitespace, split_newlines};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// Counters from the runtime's last `pipeline ahead summary` line. Missing or malformed values
/// become zero, matching the older Swift parser; a missing line yields no object at all.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineAheadEvidence {
    pub admitted: i64,
    pub started: i64,
    pub completed: i64,
    pub failed: i64,
    pub reused: i64,
    pub skipped: i64,
    pub paused: i64,
    pub pending: i64,
    #[serde(rename = "queueLimit")]
    pub queue_limit: i64,
    pub first_use_cold: i64,
    pub first_use_waits: i64,
    #[serde(rename = "firstUseWaitMS")]
    pub first_use_wait_ms: f64,
    pub ahead_ready_first_use: i64,
    pub ahead_waits: i64,
    #[serde(rename = "aheadWaitMS")]
    pub ahead_wait_ms: f64,
}

/// The last occurrence of each runtime pipeline counter line plus the ahead counters. Every
/// optional field stays absent when the log never printed it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineEvidence {
    pub host_pipelines_loaded: Option<i64>,
    pub host_pipelines_made: Option<i64>,
    pub host_pipelines_started_early: Option<i64>,
    pub host_pipelines_started_when_set: Option<i64>,
    pub host_pipelines_admitted_when_set: Option<i64>,
    pub title_pipelines_known: Option<i64>,
    pub title_shaders_known: Option<i64>,
    pub host_library_loaded_bytes: Option<i64>,
    #[serde(rename = "hostLibraryLoadMS")]
    pub host_library_load_ms: Option<f64>,
    pub host_library_mapped: Option<bool>,
    pub host_library_saved_bytes: Option<i64>,
    pub host_library_created: Option<i64>,
    pub host_library_distinct: Option<i64>,
    pub shader_cache_hits: Option<i64>,
    pub shader_cache_misses: Option<i64>,
    pub first_use_cold: Option<i64>,
    pub first_use_waits: Option<i64>,
    #[serde(rename = "firstUseWaitMS")]
    pub first_use_wait_ms: Option<f64>,
    pub ahead_started: Option<i64>,
    pub ahead_completed: Option<i64>,
    pub ahead_reused: Option<i64>,
    pub ahead_skipped: Option<i64>,
    pub ahead_pending: Option<i64>,
    pub ahead_queue_limit: Option<i64>,
    pub ahead_ready_first_use: Option<i64>,
    pub ahead_waits: Option<i64>,
    #[serde(rename = "aheadWaitMS")]
    pub ahead_wait_ms: Option<f64>,
}

/// Time-to-first-frame from the runtime's own timestamped `frame presented` lines.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupEvidence {
    pub time_to_first_frame_seconds: f64,
    #[serde(rename = "firstFrameTimesMS")]
    pub first_frame_times_ms: Vec<f64>,
    pub first_frame_at_epoch_seconds: f64,
}

/// The GPU failure line the runtime printed, if any. The out-of-memory cause wins over the later
/// stopped-queue consequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuFailure {
    OutOfMemory,
    StoppedQueue,
}

/// Classifies one line or a whole log for the runtime's host-GPU failure markers.
pub fn classify_gpu_failure(text: &str) -> Option<GpuFailure> {
    if text.contains("kIOGPUCommandBufferCallbackErrorOutOfMemory")
        || (text.contains("MTL4CommandQueueErrorDomain") && text.contains("Insufficient Memory"))
    {
        Some(GpuFailure::OutOfMemory)
    } else if text.contains("host GPU failure") || text.contains("host queue stopped running work")
    {
        Some(GpuFailure::StoppedQueue)
    } else {
        None
    }
}

/// What the runtime log says about a finished or live run. A title allocator failure alone is not
/// a GPU failure, and a crash marker is separate from a GPU stop.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSignals {
    pub out_of_memory: bool,
    pub stopped_queue: bool,
    pub crashed: bool,
    pub gpu_failure: Option<GpuFailure>,
}

/// Classifies the full log once. The rules match the old Swift `VXRunSignals` and `VXGPUFailure`
/// substring checks exactly.
pub fn parse_run_signals(text: &str) -> RunSignals {
    let gpu = classify_gpu_failure(text);
    RunSignals {
        out_of_memory: text.contains("OutOfMemory")
            || text.contains("out of memory")
            || text.contains("out-of-memory")
            || gpu == Some(GpuFailure::OutOfMemory),
        stopped_queue: text.contains("host queue stopped running work")
            || gpu == Some(GpuFailure::StoppedQueue),
        crashed: text.contains("unhandled exception") || text.contains("fatal error"),
        gpu_failure: gpu,
    }
}

/// All runtime log evidence for one finished run, parsed in one pass over the log lines.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEvidence {
    pub pipeline: Option<PipelineEvidence>,
    pub pipeline_ahead: Option<PipelineAheadEvidence>,
    pub startup: Option<StartupEvidence>,
    pub signals: RunSignals,
}

/// The runtime's own status markers for the live panel and finished run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayStatus {
    pub build: Option<String>,
    pub console: Option<String>,
    pub host: Option<String>,
    #[serde(rename = "titleDLLs")]
    pub title_dlls: Vec<String>,
    #[serde(rename = "missingDLLs")]
    pub missing_dlls: Vec<String>,
    pub title_exit: Option<String>,
    pub gpu_failure: Option<GpuFailure>,
    pub tail: Vec<String>,
}

/// A request to parse either a log file or a memoized head plus incremental tail.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusRequest {
    pub path: Option<String>,
    pub head: Option<String>,
    pub tail: Option<Vec<String>>,
    pub tail_lines: Option<i64>,
}

/// Reads one log with the same bounded head and tail window as the old Swift reader.
pub fn read_status_file(path: &str) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(end) = file.metadata().map(|metadata| metadata.len()) else {
        return String::new();
    };
    if end <= (128 << 10) {
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return String::new();
        }
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    let head_length = (128 << 10) as usize;
    let mut head = vec![0_u8; head_length];
    if file.read_exact(&mut head).is_err() {
        return String::new();
    }
    let start = end.saturating_sub(256 << 10);
    let tail_length = (end - start) as usize;
    let mut tail = vec![0_u8; tail_length];
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut tail).is_err() {
        return String::new();
    }
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&head),
        String::from_utf8_lossy(&tail)
    )
}

fn split_lf_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    }
}

fn exit_code(line: &str) -> Option<String> {
    let marker = "exiting with ";
    let index = line.find(marker)?;
    let value: String = line[index + marker.len()..]
        .chars()
        .take_while(|character| character.is_numeric() || *character == '-')
        .collect();
    (!value.is_empty()).then_some(value)
}

fn host_backend(line: &str) -> Option<String> {
    if !line.contains("selected host GPU backend") {
        return None;
    }
    let marker = "backend=\"";
    let start = line.find(marker)? + marker.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    let value = &rest[..end];
    (!value.is_empty()).then(|| value.to_string())
}

fn parse_status_line(line: &str, status: &mut PlayStatus) {
    let trimmed = line.trim_matches(is_swift_whitespace);
    if let Some(value) = trimmed.strip_prefix("build          ") {
        status.build = Some(value.to_string());
    } else if let Some(value) = trimmed.strip_prefix("console        ") {
        status.console = Some(value.to_string());
    } else if let Some(value) = trimmed.strip_prefix("title dll      ") {
        if !value.is_empty() && !status.title_dlls.iter().any(|known| known == value) {
            status.title_dlls.push(value.to_string());
        }
    } else if let Some(value) = trimmed.strip_prefix("missing dlls   ") {
        for part in value.split(',') {
            let name = part.trim_matches(is_swift_whitespace);
            if !name.is_empty() && !status.missing_dlls.iter().any(|known| known == name) {
                status.missing_dlls.push(name.to_string());
            }
        }
    } else if let Some(failure) = classify_gpu_failure(trimmed) {
        if failure == GpuFailure::OutOfMemory || status.gpu_failure.is_none() {
            status.gpu_failure = Some(failure);
        }
    } else if let Some(value) = trimmed.strip_prefix("title exited with ") {
        status.title_exit = Some(value.to_string());
    } else {
        let mut found_exit = false;
        if status.title_exit.is_none() {
            if let Some(exit) = exit_code(trimmed) {
                status.title_exit = Some(exit);
                found_exit = true;
            }
        }
        if !found_exit && status.host.is_none() {
            if let Some(host) = host_backend(trimmed) {
                status.host = Some(host);
            }
        }
    }
}

/// Evaluates one status request. A path request reads the file's bounded head and tail; a memo
/// request uses the head string and incremental tail lines the live poll already holds. Both
/// parse the head first and then the tail, in that order.
pub fn play_status(request: &StatusRequest) -> PlayStatus {
    let tail_lines = request.tail_lines.unwrap_or(40);
    let keep = usize::try_from(tail_lines.max(0)).unwrap_or(usize::MAX);
    let mut status = PlayStatus::default();
    if let Some(path) = &request.path {
        let text = read_status_file(path);
        let lines = split_lf_lines(&text);
        for line in &lines {
            parse_status_line(line, &mut status);
        }
        status.tail = lines[lines.len().saturating_sub(keep)..]
            .iter()
            .map(|line| (*line).to_string())
            .collect();
        return status;
    }
    let head = request.head.as_deref().unwrap_or("");
    let tail = request.tail.clone().unwrap_or_default();
    for line in split_lf_lines(head) {
        parse_status_line(line, &mut status);
    }
    for line in &tail {
        parse_status_line(line, &mut status);
    }
    let start = tail.len().saturating_sub(keep);
    status.tail = tail[start..].to_vec();
    status
}

/// Removes the ANSI SGR colour codes (`ESC [ digits/; m`) the runtime can write to its log.
fn strip_ansi(text: &str) -> Cow<'_, str> {
    if !text.contains('\u{001B}') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut copied = 0_usize;
    let mut index = 0_usize;
    while index < bytes.len() {
        if bytes[index] == 0x1B && bytes.get(index + 1) == Some(&b'[') {
            let mut end = index + 2;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b';') {
                end += 1;
            }
            if bytes.get(end) == Some(&b'm') {
                output.push_str(&text[copied..index]);
                index = end + 1;
                copied = index;
                continue;
            }
        }
        index += 1;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    output.push_str(&text[copied..]);
    Cow::Owned(output)
}

fn fields_after(line: &str, marker: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    let Some(index) = line.find(marker) else {
        return values;
    };
    let tail = &line[index + marker.len()..];
    for token in tail.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        let key = key.trim_matches(char::is_whitespace).to_lowercase();
        let value = value.trim_matches(|character: char| {
            matches!(
                character,
                ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '\u{001B}'
            )
        });
        if key.is_empty() || value.is_empty() {
            continue;
        }
        values.insert(key, value.to_string());
    }
    values
}

fn parse_integer(raw: Option<&String>) -> Option<i64> {
    let raw = raw?;
    let cleaned: String = raw
        .chars()
        .filter(|character| *character != '_' && *character != ',')
        .collect();
    if let Ok(value) = cleaned.parse::<i64>() {
        return Some(value);
    }
    let value = cleaned.parse::<f64>().ok()?;
    if !value.is_finite() {
        return None;
    }
    let rounded = value.round();
    if rounded < i64::MIN as f64 || rounded >= 9_223_372_036_854_775_808.0 {
        return None;
    }
    Some(rounded as i64)
}

fn parse_int64(raw: Option<&String>) -> Option<i64> {
    let raw = raw?;
    let cleaned: String = raw.chars().filter(|character| *character != '_').collect();
    cleaned.parse::<i64>().ok()
}

fn parse_number(raw: Option<&String>) -> Option<f64> {
    let raw = raw?;
    let cleaned: String = raw
        .chars()
        .filter(|character| *character != '_' && *character != ',')
        .collect();
    let value = cleaned.parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

fn parse_boolean(raw: Option<&String>) -> Option<bool> {
    match raw?.to_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn parse_ahead(line: &str) -> PipelineAheadEvidence {
    let values = fields_after(line, "pipeline ahead summary");
    // The first key that is present wins even when its value is malformed, matching the old
    // Swift `values["first"] ?? values["fallback"]` lookup.
    let integer = |keys: &[&str]| -> i64 {
        let raw = keys.iter().find_map(|key| values.get(*key));
        parse_integer(raw).unwrap_or(0).max(0)
    };
    let number = |keys: &[&str]| -> f64 {
        let raw = keys.iter().find_map(|key| values.get(*key));
        parse_number(raw).unwrap_or(0.0).max(0.0)
    };
    PipelineAheadEvidence {
        admitted: integer(&["admitted", "queued"]),
        started: integer(&["started", "started_when_set"]),
        completed: integer(&["completed"]),
        failed: integer(&["failed"]),
        reused: integer(&["reused"]),
        skipped: integer(&["skipped"]),
        paused: integer(&["paused"]),
        pending: integer(&["pending"]),
        queue_limit: integer(&["queue_limit", "queue", "queue_max"]),
        first_use_cold: integer(&["first_use_cold"]),
        first_use_waits: integer(&["first_use_waits"]),
        first_use_wait_ms: number(&["first_use_wait_ms", "first_use_cold_ms", "first_use_ms"]),
        ahead_ready_first_use: integer(&[
            "ahead_ready",
            "ahead_ready_first_use",
            "ahead_first_use_ready",
        ]),
        ahead_waits: integer(&["ahead_waits", "ahead_first_use_waits"]),
        ahead_wait_ms: number(&[
            "ahead_wait_ms",
            "ahead_first_use_wait_ms",
            "ahead_first_use_ms",
        ]),
    }
}

fn merge_ahead(evidence: &mut PipelineEvidence, ahead: &PipelineAheadEvidence) {
    evidence.ahead_started = Some(ahead.started);
    evidence.ahead_completed = Some(ahead.completed);
    evidence.ahead_reused = Some(ahead.reused);
    evidence.ahead_skipped = Some(ahead.skipped);
    evidence.ahead_pending = Some(ahead.pending);
    evidence.ahead_queue_limit = Some(ahead.queue_limit);
    evidence.first_use_cold = Some(ahead.first_use_cold);
    evidence.first_use_waits = Some(ahead.first_use_waits);
    evidence.first_use_wait_ms = Some(ahead.first_use_wait_ms);
    evidence.ahead_ready_first_use = Some(ahead.ahead_ready_first_use);
    evidence.ahead_waits = Some(ahead.ahead_waits);
    evidence.ahead_wait_ms = Some(ahead.ahead_wait_ms);
}

fn parse_pipeline_line(evidence: &mut PipelineEvidence, line: &str) -> bool {
    if line.contains("host pipelines all made") {
        let values = fields_after(line, "host pipelines all made");
        evidence.host_pipelines_made = parse_integer(values.get("made"));
        evidence.host_pipelines_loaded = parse_integer(values.get("loaded"));
        evidence.host_pipelines_started_early = parse_integer(values.get("started_early"));
        evidence.host_pipelines_started_when_set = parse_integer(values.get("started_when_set"));
        evidence.host_pipelines_admitted_when_set = parse_integer(values.get("admitted_when_set"));
        return true;
    }
    if line.contains("host pipeline library saved") {
        let values = fields_after(line, "host pipeline library saved");
        evidence.host_library_saved_bytes = parse_int64(values.get("bytes"));
        evidence.host_pipelines_made =
            parse_integer(values.get("made")).or(evidence.host_pipelines_made);
        evidence.host_pipelines_loaded =
            parse_integer(values.get("loaded")).or(evidence.host_pipelines_loaded);
        evidence.host_pipelines_started_early =
            parse_integer(values.get("started_early")).or(evidence.host_pipelines_started_early);
        evidence.host_library_created = parse_integer(values.get("created"));
        evidence.host_library_distinct = parse_integer(values.get("distinct"));
        evidence.shader_cache_hits = parse_integer(values.get("shaders_cached"));
        evidence.shader_cache_misses = parse_integer(values.get("shaders_translated"));
        return true;
    }
    if line.contains("host pipeline library loaded") {
        let values = fields_after(line, "host pipeline library loaded");
        evidence.host_library_loaded_bytes = parse_int64(values.get("bytes"));
        evidence.host_library_load_ms = parse_number(values.get("ms"));
        evidence.host_library_mapped = parse_boolean(values.get("mapped"));
        return true;
    }
    if line.contains("title pipelines known from earlier runs") {
        let values = fields_after(line, "title pipelines known from earlier runs");
        evidence.title_pipelines_known = parse_integer(values.get("pipelines"));
        evidence.title_shaders_known = parse_integer(values.get("shaders"));
        return true;
    }
    if line.contains("shaders from the cache and translated so far") {
        let values = fields_after(line, "shaders from the cache and translated so far");
        evidence.shader_cache_hits =
            parse_integer(values.get("hits")).or(evidence.shader_cache_hits);
        evidence.shader_cache_misses =
            parse_integer(values.get("misses")).or(evidence.shader_cache_misses);
        return true;
    }
    false
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn digits(bytes: &[u8], start: usize, count: usize) -> Option<i64> {
    let slice = bytes.get(start..start + count)?;
    let mut value = 0_i64;
    for &byte in slice {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i64::from(byte - b'0');
    }
    Some(value)
}

fn parse_timestamp_at(bytes: &[u8], start: usize) -> Option<f64> {
    if start + 20 > bytes.len() {
        return None;
    }
    if bytes[start + 4] != b'-'
        || bytes[start + 7] != b'-'
        || bytes[start + 10] != b'T'
        || bytes[start + 13] != b':'
        || bytes[start + 16] != b':'
    {
        return None;
    }
    let year = digits(bytes, start, 4)?;
    let month = digits(bytes, start + 5, 2)?;
    let day = digits(bytes, start + 8, 2)?;
    let hour = digits(bytes, start + 11, 2)?;
    let minute = digits(bytes, start + 14, 2)?;
    let second = digits(bytes, start + 17, 2)?;
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut position = start + 19;
    let mut fraction = 0.0_f64;
    if bytes.get(position) == Some(&b'.') {
        position += 1;
        let fraction_start = position;
        let mut scale = 0.1_f64;
        while let Some(&byte) = bytes.get(position) {
            if !byte.is_ascii_digit() {
                break;
            }
            fraction += f64::from(byte - b'0') * scale;
            scale *= 0.1;
            position += 1;
        }
        if position == fraction_start {
            return None;
        }
    }
    if bytes.get(position) != Some(&b'Z') {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    Some(seconds as f64 + fraction)
}

fn frame_timestamp(line: &str) -> Option<f64> {
    if !line.contains("frame presented") {
        return None;
    }
    let bytes = line.as_bytes();
    for start in 0..bytes.len() {
        if let Some(timestamp) = parse_timestamp_at(bytes, start) {
            return Some(timestamp);
        }
    }
    None
}

/// Parses the runtime log once. `created_at_epoch_seconds` is the log creation time; a missing or
/// later timestamp leaves startup evidence absent instead of inventing a value.
pub fn parse_log_evidence(text: &str, created_at_epoch_seconds: Option<f64>) -> LogEvidence {
    let mut evidence = PipelineEvidence::default();
    let mut pipeline_found = false;
    let mut ahead: Option<PipelineAheadEvidence> = None;
    let mut timestamps: Vec<f64> = Vec::new();
    for line in split_newlines(text) {
        let plain = strip_ansi(line);
        if parse_pipeline_line(&mut evidence, &plain) {
            pipeline_found = true;
        }
        if plain.contains("pipeline ahead summary") {
            ahead = Some(parse_ahead(&plain));
        }
        if timestamps.len() < 10 {
            if let Some(timestamp) = frame_timestamp(line) {
                timestamps.push(timestamp);
            }
        }
    }
    if let Some(ahead) = &ahead {
        merge_ahead(&mut evidence, ahead);
        pipeline_found = true;
    }
    let startup = match (created_at_epoch_seconds, timestamps.first()) {
        (Some(created), Some(&first)) if created.is_finite() => {
            let seconds = first - created;
            if seconds.is_finite() && seconds >= 0.0 {
                Some(StartupEvidence {
                    time_to_first_frame_seconds: seconds,
                    first_frame_times_ms: timestamps
                        .iter()
                        .map(|timestamp| ((timestamp - created) * 1_000.0).max(0.0))
                        .collect(),
                    first_frame_at_epoch_seconds: first,
                })
            } else {
                None
            }
        }
        _ => None,
    };
    LogEvidence {
        pipeline: pipeline_found.then_some(evidence),
        pipeline_ahead: ahead,
        startup,
        signals: parse_run_signals(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_pipeline_counters_and_the_last_ahead_summary() {
        let log = "\
host pipelines all made made=12 loaded=30 started_early=4 admitted_when_set=2 started_when_set=6
host pipeline library saved bytes=4096 early=10 made=12 loaded=30 started_early=4 created=8 distinct=30 shaders_cached=9 shaders_translated=3
host pipeline library loaded bytes=2048 mapped=true ms=3.5
title pipelines known from earlier runs pipelines=30 shaders=12
shaders from the cache and translated so far hits=22 misses=4
\u{001B}[2mpipeline ahead summary pending=0 queue_limit=2048 started=6 completed=5 failed=1 reused=2 skipped=1 paused=0 admitted=8 first_use_cold=3 first_use_waits=1 first_use_wait_ms=12.5 ahead_first_use_ready=4 ahead_first_use_waits=1 ahead_first_use_wait_ms=2.5\u{001B}[0m
pipeline ahead summary pending=1 queue_limit=2048 started_when_set=20 completed=17 failed=2 reused=9 skipped=3 paused=1 admitted=24 first_use_cold=4 first_use_wait_ms=99.5 ahead_ready=15 ahead_waits=1 ahead_wait_ms=8.5
";
        let parsed = parse_log_evidence(log, None);
        assert!(parsed.startup.is_none());
        let pipeline = parsed.pipeline.expect("pipeline");
        assert_eq!(pipeline.host_pipelines_made, Some(12));
        assert_eq!(pipeline.host_pipelines_loaded, Some(30));
        assert_eq!(pipeline.host_pipelines_started_when_set, Some(6));
        assert_eq!(pipeline.host_pipelines_admitted_when_set, Some(2));
        assert_eq!(pipeline.host_library_saved_bytes, Some(4096));
        assert_eq!(pipeline.host_library_loaded_bytes, Some(2048));
        assert_eq!(pipeline.host_library_load_ms, Some(3.5));
        assert_eq!(pipeline.host_library_mapped, Some(true));
        assert_eq!(pipeline.host_library_created, Some(8));
        assert_eq!(pipeline.host_library_distinct, Some(30));
        assert_eq!(pipeline.title_pipelines_known, Some(30));
        assert_eq!(pipeline.title_shaders_known, Some(12));
        assert_eq!(pipeline.shader_cache_hits, Some(22));
        assert_eq!(pipeline.shader_cache_misses, Some(4));
        assert_eq!(pipeline.first_use_cold, Some(4));
        assert_eq!(pipeline.first_use_waits, Some(0));
        assert_eq!(pipeline.first_use_wait_ms, Some(99.5));
        assert_eq!(pipeline.ahead_started, Some(20));
        assert_eq!(pipeline.ahead_completed, Some(17));
        assert_eq!(pipeline.ahead_pending, Some(1));
        assert_eq!(pipeline.ahead_ready_first_use, Some(15));
        assert_eq!(pipeline.ahead_waits, Some(1));
        assert_eq!(pipeline.ahead_wait_ms, Some(8.5));
        let ahead = parsed.pipeline_ahead.expect("ahead");
        assert_eq!(ahead.started, 20);
        assert_eq!(ahead.admitted, 24);
        assert_eq!(ahead.first_use_cold, 4);
        assert_eq!(ahead.ahead_ready_first_use, 15);
        assert_eq!(ahead.ahead_wait_ms, 8.5);
    }

    #[test]
    fn ahead_tolerates_missing_and_malformed_values() {
        let parsed = parse_log_evidence(
            "pipeline ahead summary started=nope completed=3 queue_limit=abc",
            None,
        );
        let ahead = parsed.pipeline_ahead.expect("ahead");
        assert_eq!(ahead.started, 0);
        assert_eq!(ahead.completed, 3);
        assert_eq!(ahead.queue_limit, 0);
        assert_eq!(ahead.reused, 0);
        let pipeline = parsed.pipeline.expect("ahead makes pipeline evidence");
        assert_eq!(pipeline.ahead_completed, Some(3));
        assert_eq!(pipeline.first_use_wait_ms, Some(0.0));
    }

    #[test]
    fn a_present_malformed_ahead_key_does_not_fall_through_to_its_alias() {
        let parsed = parse_log_evidence(
            "pipeline ahead summary admitted=nope queued=5 started=nope started_when_set=20 queue_limit=abc queue=2048 first_use_wait_ms=bad first_use_cold_ms=12.5",
            None,
        );
        let ahead = parsed.pipeline_ahead.expect("ahead");
        assert_eq!(ahead.admitted, 0);
        assert_eq!(ahead.started, 0);
        assert_eq!(ahead.queue_limit, 0);
        assert_eq!(ahead.first_use_wait_ms, 0.0);
    }

    #[test]
    fn handles_crlf_unicode_newlines_trimming_duplicates_and_the_ten_frame_cap() {
        let mut log = String::from(
            "host pipelines all made\tmade=12, made=15 loaded=(30); started_early=4\r\n\
             pipeline ahead summary started=1\u{2028}",
        );
        for index in 0..12 {
            log.push_str(&format!(
                "2026-12-05T23:40:{:02}.000Z frame presented frame={index}\r\n",
                index
            ));
        }
        let parsed = parse_log_evidence(&log, Some(1_796_513_990.0));
        let pipeline = parsed.pipeline.expect("pipeline");
        assert_eq!(pipeline.host_pipelines_made, Some(15));
        assert_eq!(pipeline.host_pipelines_loaded, Some(30));
        assert_eq!(pipeline.host_pipelines_started_early, Some(4));
        assert_eq!(parsed.pipeline_ahead.expect("ahead").started, 1);
        let startup = parsed.startup.expect("startup");
        assert_eq!(startup.first_frame_times_ms.len(), 10);
        assert!((startup.time_to_first_frame_seconds - 10.0).abs() < 0.0001);
        assert!((startup.first_frame_times_ms[9] - 19_000.0).abs() < 0.1);
    }

    #[test]
    fn reads_startup_timestamps_with_ansi_and_fractional_seconds() {
        let log = "\
2026-12-05T23:39:50.000000Z  INFO victory_gpu::host: starting
\u{001B}[2m2026-12-05T23:39:58.145000Z\u{001B}[0m  INFO victory_gpu::queue: frame presented frame=1
2026-12-05T23:39:58.312Z  INFO victory_gpu::queue: frame presented frame=2
";
        let created = 1_796_513_990.0;
        let parsed = parse_log_evidence(log, Some(created));
        let startup = parsed.startup.expect("startup");
        assert!((startup.time_to_first_frame_seconds - 8.145).abs() < 0.0001);
        assert_eq!(startup.first_frame_times_ms.len(), 2);
        assert!((startup.first_frame_times_ms[0] - 8_145.0).abs() < 0.1);
        assert!((startup.first_frame_times_ms[1] - 8_312.0).abs() < 0.1);
        assert!((startup.first_frame_at_epoch_seconds - (created + 8.145)).abs() < 0.0001);
    }

    #[test]
    fn refuses_startup_when_the_timestamp_is_missing_or_before_creation() {
        let plain = "frame presented (since the last line: draws) frame=1\n";
        assert!(parse_log_evidence(plain, Some(1_796_513_990.0))
            .startup
            .is_none());
        let early = "2026-12-05T23:39:58.145000Z frame presented frame=1\n";
        let created = 1_796_513_990.0 + 8.5;
        assert!(parse_log_evidence(early, Some(created)).startup.is_none());
        assert!(parse_log_evidence(early, None).startup.is_none());
        let invalid = "2026-13-05T23:39:58.145000Z frame presented frame=1\n";
        assert!(parse_log_evidence(invalid, Some(1_796_513_990.0))
            .startup
            .is_none());
    }

    #[test]
    fn a_log_without_pipeline_or_frame_lines_has_no_evidence() {
        let parsed = parse_log_evidence("image: game.exe\nmetal: Apple M3\n", None);
        assert!(parsed.pipeline.is_none());
        assert!(parsed.pipeline_ahead.is_none());
        assert!(parsed.startup.is_none());
        assert!(!parsed.signals.out_of_memory);
        assert!(!parsed.signals.crashed);
        let parsed = parse_log_evidence("", Some(0.0));
        assert_eq!(parsed, LogEvidence::default());
    }

    #[test]
    fn status_reads_the_runtime_markers_dlls_backend_and_exit() {
        let text = "\
build          Series 1.0.2.1 (abc)
console        series-s
2026-12-05T23:09:49Z  INFO victory_gpu::host: selected host GPU backend backend=\"d3d12\"
title dll      msvcp140.dll
title dll      vcruntime140.dll
title dll      msvcp140.dll
missing dlls   audio.dll, media.dll,
VIctory: quit: 0 audio stream(s) closed; exiting with 7
";
        let status = play_status(&StatusRequest {
            head: Some(text.to_string()),
            tail: Some(vec![
                "frame 1".to_string(),
                "tail two".to_string(),
                "tail three".to_string(),
            ]),
            tail_lines: Some(2),
            ..StatusRequest::default()
        });
        assert_eq!(status.build.as_deref(), Some("Series 1.0.2.1 (abc)"));
        assert_eq!(status.console.as_deref(), Some("series-s"));
        assert_eq!(status.host.as_deref(), Some("d3d12"));
        assert_eq!(status.title_dlls, vec!["msvcp140.dll", "vcruntime140.dll"]);
        assert_eq!(status.missing_dlls, vec!["audio.dll", "media.dll"]);
        assert_eq!(status.title_exit.as_deref(), Some("7"));
        assert_eq!(status.tail, vec!["tail two", "tail three"]);
        let memo = play_status(&StatusRequest {
            head: Some("build          Series 1.0\n".to_string()),
            tail: Some(vec!["title exited with 0".to_string()]),
            tail_lines: Some(1),
            ..StatusRequest::default()
        });
        assert_eq!(memo.build.as_deref(), Some("Series 1.0"));
        assert_eq!(memo.title_exit.as_deref(), Some("0"));
        assert_eq!(memo.tail, vec!["title exited with 0"]);
    }

    #[test]
    fn status_keeps_the_oom_cause_over_a_later_stopped_queue_line() {
        let text = "\
[DoExecute_block_invoke:1347][ERROR] ExecuteCL MTL4 completion error: Error Domain=MTL4CommandQueueErrorDomain Code=3 \"Insufficient Memory (00000008:kIOGPUCommandBufferCallbackErrorOutOfMemory)\"
VIctory: host GPU failure: the host queue stopped running work, and a new queue does not run it either
";
        let status = play_status(&StatusRequest {
            head: Some(text.to_string()),
            ..StatusRequest::default()
        });
        assert_eq!(status.gpu_failure, Some(GpuFailure::OutOfMemory));
        assert_eq!(status.title_exit, None);
        let allocator = play_status(&StatusRequest {
            head: Some("the title's allocator reported out of memory".to_string()),
            ..StatusRequest::default()
        });
        assert_eq!(allocator.gpu_failure, None);
        let stopped = play_status(&StatusRequest {
            head: Some(
                "VIctory: host GPU failure: the host queue stopped running work".to_string(),
            ),
            ..StatusRequest::default()
        });
        assert_eq!(stopped.gpu_failure, Some(GpuFailure::StoppedQueue));
    }

    #[test]
    fn status_reads_early_markers_from_a_long_log_file() {
        let path = std::env::temp_dir().join(format!(
            "elvora-status-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut text = String::from("build          Series 1.0\nconsole        series-s\n");
        for _ in 0..80_000 {
            text.push_str("noise\n");
        }
        text.push_str("title exited with 0\n");
        std::fs::write(&path, text).unwrap();
        let status = play_status(&StatusRequest {
            path: Some(path.to_string_lossy().into_owned()),
            tail_lines: Some(3),
            ..StatusRequest::default()
        });
        std::fs::remove_file(&path).ok();
        assert_eq!(status.build.as_deref(), Some("Series 1.0"));
        assert_eq!(status.console.as_deref(), Some("series-s"));
        assert_eq!(status.title_exit.as_deref(), Some("0"));
        assert_eq!(status.tail.last().map(String::as_str), Some(""));
        assert!(status.tail.iter().any(|line| line == "title exited with 0"));
    }

    #[test]
    fn run_signals_keep_the_gpu_cause_and_do_not_claim_a_title_allocator_failure() {
        let oom = parse_log_evidence(
            "MTL4CommandQueueErrorDomain Insufficient Memory\nVIctory: host GPU failure: host queue stopped running work",
            None,
        );
        assert!(oom.signals.out_of_memory);
        assert!(oom.signals.stopped_queue);
        assert_eq!(oom.signals.gpu_failure, Some(GpuFailure::OutOfMemory));
        assert!(parse_run_signals("kIOGPUCommandBufferCallbackErrorOutOfMemory").out_of_memory);

        let stopped =
            parse_run_signals("VIctory: host GPU failure: host queue stopped running work");
        assert!(stopped.stopped_queue);
        assert!(!stopped.out_of_memory);
        assert_eq!(stopped.gpu_failure, Some(GpuFailure::StoppedQueue));

        let allocator = parse_run_signals("the title's allocator reported out of memory");
        assert!(allocator.out_of_memory);
        assert!(!allocator.stopped_queue);
        assert!(allocator.gpu_failure.is_none());
        assert_eq!(
            classify_gpu_failure("the title's allocator reported out of memory"),
            None
        );

        let crash = parse_run_signals("unhandled exception in title\n");
        assert!(crash.crashed);
        assert!(!crash.out_of_memory);
    }
}
