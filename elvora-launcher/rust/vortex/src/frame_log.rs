//! Parsing and summarising of the runtime's own frame report lines. The report is an aggregate
//! of five-second report windows, not a per-frame capture; the arithmetic and line grammar live
//! here so the launcher's tests and the CLI read the same numbers.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fs;
use std::path::Path;

/// The two aggregate-window thresholds recommended by the VODKA performance protocol
/// (50 ms and 100 ms). Elvora's input is the runtime's 5-second report window, not a single
/// frame, so these count report windows and never claim a per-frame hitch rate.
pub const SLOW_WINDOW_THRESHOLD_MS: f64 = 50.0;
pub const SEVERE_SLOW_WINDOW_THRESHOLD_MS: f64 = 100.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameSample {
    #[serde(rename = "frameTimeMS")]
    pub frame_time_ms: f64,
    #[serde(rename = "preparingMS")]
    pub preparing_ms: f64,
    #[serde(rename = "gpuMS")]
    pub gpu_ms: f64,
    #[serde(rename = "drawsPerFrame")]
    pub draws_per_frame: i64,
    #[serde(rename = "copiesMBPerFrame")]
    pub copies_mb_per_frame: Option<f64>,
    #[serde(rename = "texturesMBPerFrame")]
    pub textures_mb_per_frame: Option<f64>,
    #[serde(rename = "copiesBackMBPerFrame")]
    pub copies_back_mb_per_frame: Option<f64>,
    #[serde(rename = "droppedPerFrame")]
    pub dropped_per_frame: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameParse {
    pub samples: Vec<FrameSample>,
    pub unparsed: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameSummary {
    pub frames: i64,
    #[serde(rename = "skippedWarmupFrames")]
    pub skipped_warmup_frames: i64,
    #[serde(rename = "unmeasurableFrames")]
    pub unmeasurable_frames: i64,
    #[serde(rename = "medianFrameTimeMS")]
    pub median_frame_time_ms: f64,
    #[serde(rename = "p95FrameTimeMS")]
    pub p95_frame_time_ms: f64,
    #[serde(rename = "p99FrameTimeMS")]
    pub p99_frame_time_ms: f64,
    #[serde(rename = "maxFrameTimeMS")]
    pub max_frame_time_ms: f64,
    #[serde(rename = "minFrameTimeMS")]
    pub min_frame_time_ms: f64,
    #[serde(rename = "meanFrameTimeMS")]
    pub mean_frame_time_ms: f64,
    #[serde(rename = "slowestOnePercentMeanFrameTimeMS")]
    pub slowest_one_percent_mean_frame_time_ms: f64,
    #[serde(rename = "frameTimeStdDevMS")]
    pub frame_time_std_dev_ms: f64,
    #[serde(rename = "medianPreparingMS")]
    pub median_preparing_ms: f64,
    #[serde(rename = "medianGPUMS")]
    pub median_gpu_ms: f64,
    #[serde(rename = "medianDrawsPerFrame")]
    pub median_draws_per_frame: i64,
    #[serde(rename = "medianCopiesMBPerFrame")]
    pub median_copies_mb_per_frame: Option<f64>,
    #[serde(rename = "medianTexturesMBPerFrame")]
    pub median_textures_mb_per_frame: Option<f64>,
    #[serde(rename = "medianCopiesBackMBPerFrame")]
    pub median_copies_back_mb_per_frame: Option<f64>,
    #[serde(rename = "droppedPerFrameMedian")]
    pub dropped_per_frame_median: Option<f64>,
    #[serde(rename = "droppedPerFrameMax")]
    pub dropped_per_frame_max: Option<f64>,
    #[serde(rename = "droppedFrameReports")]
    pub dropped_frame_reports: i64,
    #[serde(rename = "unparsedFrameLines")]
    pub unparsed_frame_lines: i64,
    #[serde(rename = "slowWindowThresholdMS")]
    pub slow_window_threshold_ms: f64,
    #[serde(rename = "slowWindowCount")]
    pub slow_window_count: i64,
    #[serde(rename = "slowWindowPercent")]
    pub slow_window_percent: f64,
    /// Longest consecutive sequence of measured report windows at or above the slow threshold.
    #[serde(rename = "longestSlowRunWindows")]
    pub longest_slow_run_windows: i64,
    #[serde(rename = "severeSlowWindowThresholdMS")]
    pub severe_slow_window_threshold_ms: f64,
    #[serde(rename = "severeSlowWindowCount")]
    pub severe_slow_window_count: i64,
    #[serde(rename = "medianPreparingOnSlowWindowsMS")]
    pub median_preparing_on_slow_windows_ms: Option<f64>,
    #[serde(rename = "medianGPUOnSlowWindowsMS")]
    pub median_gpu_on_slow_windows_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameLogError {
    NotFound(String),
    Unreadable(String),
    NoFrames(String),
    MalformedOnly {
        path: String,
        unparsed: i64,
    },
    NoPositiveFrameTime {
        path: String,
        lines: i64,
    },
    NothingMeasurableAfterWarmup {
        path: String,
        lines: i64,
        warmup: i64,
    },
}

fn parse_number_prefix(text: &str) -> Option<(f64, usize)> {
    let bytes = text.as_bytes();
    let mut end = 0;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    if end < bytes.len() && bytes[end] == b'.' {
        let mut fraction = end + 1;
        while fraction < bytes.len() && bytes[fraction].is_ascii_digit() {
            fraction += 1;
        }
        if fraction > end + 1 {
            end = fraction;
        }
    }
    let value = text[..end].parse::<f64>().ok()?;
    Some((value, end))
}

fn parse_number_at(text: &str) -> Option<(f64, &str)> {
    let (value, consumed) = parse_number_prefix(text)?;
    Some((value, &text[consumed..]))
}

fn parse_draws_at(text: &str) -> Option<(i64, &str)> {
    let (_, consumed) = parse_number_prefix(text)?;
    if text[..consumed].contains('.') {
        return None;
    }
    Some((text[..consumed].parse::<i64>().ok()?, &text[consumed..]))
}

fn skip_whitespace(text: &str) -> &str {
    text.trim_start_matches(char::is_whitespace)
}

/// Parses one core frame report line. Core fields must all be present; optional counters stay
/// `None` when the runtime did not print them.
fn core_from_tail(tail: &str) -> Option<FrameSample> {
    let (frame_time, tail) = parse_number_at(tail)?;
    let tail = tail.strip_prefix(" ms/frame (")?;
    let (preparing, tail) = parse_number_at(tail)?;
    let tail = tail.strip_prefix(" preparing")?;
    let semicolon = tail.find(';')?;
    let tail = skip_whitespace(&tail[semicolon + 1..]);
    let (gpu, tail) = parse_number_at(tail)?;
    let tail = tail.strip_prefix(" on the GPU")?;
    let tail = if let Some(after) = tail.strip_prefix("), ") {
        after
    } else {
        let after = tail.strip_prefix(';')?;
        let close = after.find("), ")?;
        &after[close + 3..]
    };
    let (draws, tail) = parse_draws_at(tail)?;
    if !tail.starts_with(" draws/frame") {
        return None;
    }
    Some(FrameSample {
        frame_time_ms: frame_time,
        preparing_ms: preparing,
        gpu_ms: gpu,
        draws_per_frame: draws,
        copies_mb_per_frame: None,
        textures_mb_per_frame: None,
        copies_back_mb_per_frame: None,
        dropped_per_frame: None,
    })
}

fn parse_copies(line: &str) -> Option<(f64, f64)> {
    let mut offset = 0;
    while let Some(found) = line[offset..].find("copies ") {
        let start = offset + found + "copies ".len();
        let rest = &line[start..];
        let parsed = (|| {
            let (_, rest) = parse_number_at(rest)?;
            let rest = rest.strip_prefix(" ms ")?;
            let (copies, rest) = parse_number_at(rest)?;
            let rest = rest.strip_prefix(" MB, textures ")?;
            let (_, rest) = parse_number_at(rest)?;
            let rest = rest.strip_prefix(" ms ")?;
            let (textures, rest) = parse_number_at(rest)?;
            rest.strip_prefix(" MB")?;
            Some((copies, textures))
        })();
        if parsed.is_some() {
            return parsed;
        }
        offset = start;
    }
    None
}

fn parse_after_prefix(line: &str, prefix: &str, suffix: &str) -> Option<f64> {
    let mut offset = 0;
    while let Some(found) = line[offset..].find(prefix) {
        let start = offset + found + prefix.len();
        if let Some((value, rest)) = parse_number_at(&line[start..]) {
            if rest.starts_with(suffix) {
                return Some(value);
            }
        }
        offset = start;
    }
    None
}

fn parse_line(line: &str) -> Option<FrameSample> {
    let mut offset = 0;
    let mut sample = None;
    while let Some(found) = line[offset..].find(" fps, ") {
        let end = offset + found;
        let mut candidates = Vec::new();
        for (index, byte) in line[..end].bytes().enumerate() {
            if byte.is_ascii_digit() {
                candidates.push(index);
            }
        }
        for candidate in candidates {
            if let Some((_, consumed)) = parse_number_prefix(&line[candidate..end]) {
                if candidate + consumed == end {
                    let tail = &line[end + " fps, ".len()..];
                    if let Some(parsed) = core_from_tail(tail) {
                        sample = Some(parsed);
                    }
                }
            }
            if sample.is_some() {
                break;
            }
        }
        if sample.is_some() {
            break;
        }
        offset = end + " fps, ".len();
    }
    let mut sample = sample?;
    if let Some((copies, textures)) = parse_copies(line) {
        sample.copies_mb_per_frame = Some(copies);
        sample.textures_mb_per_frame = Some(textures);
    }
    sample.copies_back_mb_per_frame = parse_after_prefix(line, "copying back ", " MB");
    sample.dropped_per_frame = parse_after_prefix(line, "dropped ", " without a host pipeline");
    Some(sample)
}

pub fn parse_frame_sample(line: &str) -> Option<FrameSample> {
    parse_line(line)
}

fn looks_like_frame_line(line: &str) -> bool {
    line.contains("ms/frame") || (line.contains(" fps,") && line.contains("draws/frame"))
}

pub fn parse_frame_log(text: &str) -> FrameParse {
    let mut parsed = FrameParse::default();
    for line in text.split('\n') {
        if let Some(sample) = parse_line(line) {
            parsed.samples.push(sample);
        } else if looks_like_frame_line(line) {
            parsed.unparsed += 1;
        }
    }
    parsed
}

/// The runtime's own build line (`build          Series …`), read as written.
pub fn runtime_build(text: &str) -> Option<String> {
    for line in text.split('\n') {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("build") else {
            continue;
        };
        let value = rest.trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (fraction * sorted.len() as f64).ceil() as i64 - 1;
    let index = rank.clamp(0, sorted.len() as i64 - 1) as usize;
    sorted[index]
}

fn optional_percentile(values: &[f64], fraction: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal));
    Some(percentile(&sorted, fraction))
}

fn sort_values(values: &mut [f64]) {
    values.sort_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal));
}

pub fn summarize_samples(
    samples: &[FrameSample],
    warmup_frames: i64,
    unparsed_frame_lines: i64,
) -> Option<FrameSummary> {
    let warmup = warmup_frames.max(0);
    let skip = usize::try_from(warmup).unwrap_or(usize::MAX);
    let after_warmup: Vec<&FrameSample> = samples.iter().skip(skip).collect();
    let measured: Vec<&FrameSample> = after_warmup
        .iter()
        .copied()
        .filter(|sample| sample.frame_time_ms > 0.0)
        .collect();
    if measured.is_empty() {
        return None;
    }
    let mut frame_times: Vec<f64> = measured.iter().map(|sample| sample.frame_time_ms).collect();
    sort_values(&mut frame_times);
    let mut preparing: Vec<f64> = measured.iter().map(|sample| sample.preparing_ms).collect();
    sort_values(&mut preparing);
    let mut gpu: Vec<f64> = measured.iter().map(|sample| sample.gpu_ms).collect();
    sort_values(&mut gpu);
    let mut draws: Vec<i64> = measured
        .iter()
        .map(|sample| sample.draws_per_frame)
        .collect();
    draws.sort_unstable();
    let count = frame_times.len() as f64;
    let mean = frame_times.iter().sum::<f64>() / count;
    let variance = frame_times
        .iter()
        .map(|value| (value - mean) * (value - mean))
        .sum::<f64>()
        / count;
    let slow_count = (frame_times.len() / 100).max(1);
    let slow_mean = frame_times[frame_times.len() - slow_count..]
        .iter()
        .sum::<f64>()
        / slow_count as f64;
    let dropped: Vec<f64> = measured
        .iter()
        .filter_map(|sample| sample.dropped_per_frame)
        .collect();
    let copied: Vec<f64> = measured
        .iter()
        .filter_map(|sample| sample.copies_mb_per_frame)
        .collect();
    let textures: Vec<f64> = measured
        .iter()
        .filter_map(|sample| sample.textures_mb_per_frame)
        .collect();
    let copied_back: Vec<f64> = measured
        .iter()
        .filter_map(|sample| sample.copies_back_mb_per_frame)
        .collect();
    let dropped_max = dropped
        .iter()
        .copied()
        .reduce(|left, right| if right > left { right } else { left });
    let slow: Vec<&FrameSample> = measured
        .iter()
        .copied()
        .filter(|sample| sample.frame_time_ms >= SLOW_WINDOW_THRESHOLD_MS)
        .collect();
    let slow_count = slow.len() as i64;
    let slow_percent = slow_count as f64 / count * 100.0;
    let severe_count = measured
        .iter()
        .filter(|sample| sample.frame_time_ms >= SEVERE_SLOW_WINDOW_THRESHOLD_MS)
        .count() as i64;
    let mut longest_slow_run = 0i64;
    let mut current_slow_run = 0i64;
    // Walk every post-warmup window, not only the measured list: an unmeasurable window between
    // two slow windows breaks the consecutive run instead of silently joining them.
    for sample in &after_warmup {
        if sample.frame_time_ms >= SLOW_WINDOW_THRESHOLD_MS {
            current_slow_run += 1;
            if current_slow_run > longest_slow_run {
                longest_slow_run = current_slow_run;
            }
        } else {
            current_slow_run = 0;
        }
    }
    let slow_preparing: Vec<f64> = slow.iter().map(|sample| sample.preparing_ms).collect();
    let slow_gpu: Vec<f64> = slow.iter().map(|sample| sample.gpu_ms).collect();
    Some(FrameSummary {
        frames: measured.len() as i64,
        skipped_warmup_frames: warmup,
        unmeasurable_frames: (after_warmup.len() - measured.len()) as i64,
        median_frame_time_ms: percentile(&frame_times, 0.5),
        p95_frame_time_ms: percentile(&frame_times, 0.95),
        p99_frame_time_ms: percentile(&frame_times, 0.99),
        max_frame_time_ms: frame_times[frame_times.len() - 1],
        min_frame_time_ms: frame_times[0],
        mean_frame_time_ms: mean,
        slowest_one_percent_mean_frame_time_ms: slow_mean,
        frame_time_std_dev_ms: variance.sqrt(),
        median_preparing_ms: percentile(&preparing, 0.5),
        median_gpu_ms: percentile(&gpu, 0.5),
        median_draws_per_frame: draws[(draws.len() - 1) / 2],
        median_copies_mb_per_frame: optional_percentile(&copied, 0.5),
        median_textures_mb_per_frame: optional_percentile(&textures, 0.5),
        median_copies_back_mb_per_frame: optional_percentile(&copied_back, 0.5),
        dropped_per_frame_median: optional_percentile(&dropped, 0.5),
        dropped_per_frame_max: dropped_max,
        dropped_frame_reports: dropped.len() as i64,
        unparsed_frame_lines: unparsed_frame_lines.max(0),
        slow_window_threshold_ms: SLOW_WINDOW_THRESHOLD_MS,
        slow_window_count: slow_count,
        slow_window_percent: slow_percent,
        longest_slow_run_windows: longest_slow_run,
        severe_slow_window_threshold_ms: SEVERE_SLOW_WINDOW_THRESHOLD_MS,
        severe_slow_window_count: severe_count,
        median_preparing_on_slow_windows_ms: optional_percentile(&slow_preparing, 0.5),
        median_gpu_on_slow_windows_ms: optional_percentile(&slow_gpu, 0.5),
    })
}

pub fn summarize_text(
    text: &str,
    path: &str,
    warmup_frames: i64,
) -> Result<FrameSummary, FrameLogError> {
    let parsed = parse_frame_log(text);
    if parsed.samples.is_empty() {
        if parsed.unparsed > 0 {
            return Err(FrameLogError::MalformedOnly {
                path: path.to_owned(),
                unparsed: parsed.unparsed,
            });
        }
        return Err(FrameLogError::NoFrames(path.to_owned()));
    }
    if !parsed
        .samples
        .iter()
        .any(|sample| sample.frame_time_ms > 0.0)
    {
        return Err(FrameLogError::NoPositiveFrameTime {
            path: path.to_owned(),
            lines: parsed.samples.len() as i64,
        });
    }
    summarize_samples(&parsed.samples, warmup_frames, parsed.unparsed).ok_or_else(|| {
        FrameLogError::NothingMeasurableAfterWarmup {
            path: path.to_owned(),
            lines: parsed.samples.len() as i64,
            warmup: warmup_frames.max(0),
        }
    })
}

pub fn read_log(path: &str, warmup_frames: i64) -> Result<FrameSummary, FrameLogError> {
    if fs::metadata(Path::new(path)).is_err() {
        return Err(FrameLogError::NotFound(path.to_owned()));
    }
    let bytes = fs::read(path).map_err(|_| FrameLogError::Unreadable(path.to_owned()))?;
    let text = String::from_utf8(bytes).map_err(|_| FrameLogError::Unreadable(path.to_owned()))?;
    summarize_text(&text, path, warmup_frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const FULL: &str = "2026-12-05T14:37:43.714057Z  INFO victory_gpu::host: 30.0 fps, 33.4 ms/frame (0.8 preparing: copies 0.3 ms 1.6 MB, textures 0.0 ms 0.0 MB; 7.7 on the GPU; 0.0 copying back 0.0 MB), 11 draws/frame, dropped 0 without a host pipeline";
    const OLD: &str = "INFO victory_gpu::host: 30.0 fps, 33.4 ms/frame (0.8 preparing: copies 0.3 ms 1.6 MB; 7.7 on the GPU), 11 draws/frame";

    fn sample(frame: f64, draws: i64) -> FrameSample {
        FrameSample {
            frame_time_ms: frame,
            preparing_ms: 1.0,
            gpu_ms: 4.0,
            draws_per_frame: draws,
            copies_mb_per_frame: None,
            textures_mb_per_frame: None,
            copies_back_mb_per_frame: None,
            dropped_per_frame: None,
        }
    }

    #[test]
    fn parses_every_measured_field_and_keeps_missing_optionals_none() {
        let full = parse_frame_sample(FULL).unwrap();
        assert_eq!(full.frame_time_ms, 33.4);
        assert_eq!(full.preparing_ms, 0.8);
        assert_eq!(full.gpu_ms, 7.7);
        assert_eq!(full.draws_per_frame, 11);
        assert_eq!(full.copies_mb_per_frame, Some(1.6));
        assert_eq!(full.textures_mb_per_frame, Some(0.0));
        assert_eq!(full.copies_back_mb_per_frame, Some(0.0));
        assert_eq!(full.dropped_per_frame, Some(0.0));
        let old = parse_frame_sample(OLD).unwrap();
        assert_eq!(old.copies_mb_per_frame, None);
        assert_eq!(old.textures_mb_per_frame, None);
        assert_eq!(old.copies_back_mb_per_frame, None);
        assert_eq!(old.dropped_per_frame, None);
        assert!(
            parse_frame_sample("30.0 fps, not-a-frame-time ms/frame, 11 draws/frame").is_none()
        );
    }

    #[test]
    fn counts_malformed_frame_lines_and_reads_the_build_line() {
        let text = format!(
            "{FULL}\n30.0 fps, not-a-frame-time ms/frame, 11 draws/frame\nunrelated log line\n"
        );
        let parsed = parse_frame_log(&text);
        assert_eq!(parsed.samples.len(), 1);
        assert_eq!(parsed.unparsed, 1);
        assert_eq!(
            runtime_build("image: game.exe\n  build          Series 1.0  \n"),
            Some("Series 1.0".into())
        );
        assert_eq!(runtime_build("no build line\n"), None);
    }

    #[test]
    fn summary_uses_nearest_rank_percentiles_and_drops_warmup() {
        let samples = vec![
            sample(10.0, 7),
            sample(20.0, 9),
            sample(30.0, 11),
            sample(40.0, 13),
        ];
        let summary = summarize_samples(&samples, 0, 0).unwrap();
        assert_eq!(summary.frames, 4);
        assert_eq!(summary.median_frame_time_ms, 20.0);
        assert_eq!(summary.p95_frame_time_ms, 40.0);
        assert_eq!(summary.max_frame_time_ms, 40.0);
        assert_eq!(summary.median_gpu_ms, 4.0);
        assert_eq!(summary.median_draws_per_frame, 9);
        let warmed = summarize_samples(&samples, 3, 0).unwrap();
        assert_eq!(warmed.frames, 1);
        assert_eq!(warmed.skipped_warmup_frames, 3);
        assert_eq!(warmed.median_frame_time_ms, 40.0);
        assert_eq!(warmed.median_draws_per_frame, 13);
        assert!(summarize_samples(&samples, 4, 0).is_none());

        let zero = vec![sample(0.0, 0), sample(33.3, 11)];
        let mixed = summarize_samples(&zero, 0, 2).unwrap();
        assert_eq!(mixed.frames, 1);
        assert_eq!(mixed.unmeasurable_frames, 1);
        assert_eq!(mixed.unparsed_frame_lines, 2);
        assert_eq!(summary.slow_window_count, 0);
        assert_eq!(summary.slow_window_percent, 0.0);
        assert_eq!(summary.longest_slow_run_windows, 0);
        assert_eq!(summary.median_preparing_on_slow_windows_ms, None);
        assert_eq!(summary.median_gpu_on_slow_windows_ms, None);
    }

    #[test]
    fn slow_report_windows_count_thresholds_runs_and_contributions() {
        let mut samples = Vec::new();
        for (frame, preparing, gpu) in [
            (30.0, 2.0, 10.0),
            (50.0, 5.0, 25.0),
            (120.0, 12.0, 60.0),
            (60.0, 6.0, 30.0),
            (40.0, 4.0, 20.0),
            (100.0, 10.0, 50.0),
            (130.0, 13.0, 65.0),
            (20.0, 1.0, 8.0),
        ] {
            let mut item = sample(frame, 11);
            item.preparing_ms = preparing;
            item.gpu_ms = gpu;
            samples.push(item);
        }
        samples.push(sample(0.0, 0));
        let summary = summarize_samples(&samples, 0, 0).unwrap();
        assert_eq!(summary.frames, 8);
        assert_eq!(summary.slow_window_threshold_ms, 50.0);
        assert_eq!(summary.slow_window_count, 5);
        assert_eq!(summary.slow_window_percent, 62.5);
        assert_eq!(summary.severe_slow_window_threshold_ms, 100.0);
        assert_eq!(summary.severe_slow_window_count, 3);
        assert_eq!(summary.longest_slow_run_windows, 3);
        assert_eq!(summary.median_preparing_on_slow_windows_ms, Some(10.0));
        assert_eq!(summary.median_gpu_on_slow_windows_ms, Some(50.0));

        let warmed = summarize_samples(&samples, 2, 0).unwrap();
        assert_eq!(warmed.frames, 6);
        assert_eq!(warmed.slow_window_count, 4);
        assert_eq!(warmed.longest_slow_run_windows, 2);

        let mut below = sample(49.999, 11);
        below.preparing_ms = 1.0;
        below.gpu_ms = 2.0;
        let boundary = summarize_samples(&[below], 0, 0).unwrap();
        assert_eq!(boundary.slow_window_count, 0);
        assert_eq!(boundary.severe_slow_window_count, 0);

        let split = vec![
            sample(50.0, 11),
            sample(120.0, 11),
            sample(0.0, 0),
            sample(100.0, 11),
            sample(130.0, 11),
        ];
        let broken = summarize_samples(&split, 0, 0).unwrap();
        assert_eq!(broken.frames, 4);
        assert_eq!(broken.unmeasurable_frames, 1);
        assert_eq!(broken.slow_window_count, 4);
        assert_eq!(broken.longest_slow_run_windows, 2);
    }

    #[test]
    fn summary_reports_the_exact_refusal_for_each_empty_case() {
        assert_eq!(
            summarize_text("image: game.exe\n", "run.log", 0),
            Err(FrameLogError::NoFrames("run.log".into()))
        );
        let malformed = "INFO: 30.0 fps, not-a-frame-time ms/frame, 11 draws/frame";
        assert_eq!(
            summarize_text(malformed, "run.log", 0),
            Err(FrameLogError::MalformedOnly {
                path: "run.log".into(),
                unparsed: 1
            })
        );
        let zero = "30.0 fps, 0.0 ms/frame (0.0 preparing; 0.0 on the GPU), 1 draws/frame";
        assert_eq!(
            summarize_text(zero, "run.log", 0),
            Err(FrameLogError::NoPositiveFrameTime {
                path: "run.log".into(),
                lines: 1
            })
        );
        assert_eq!(
            summarize_text(FULL, "run.log", 5),
            Err(FrameLogError::NothingMeasurableAfterWarmup {
                path: "run.log".into(),
                lines: 1,
                warmup: 5
            })
        );
    }

    #[test]
    fn read_log_distinguishes_missing_directories_and_bad_utf8() {
        let folder = std::env::temp_dir().join(format!(
            "elvora-frame-log-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&folder).unwrap();
        let missing = folder.join("missing.log");
        assert_eq!(
            read_log(&missing.to_string_lossy(), 0),
            Err(FrameLogError::NotFound(
                missing.to_string_lossy().into_owned()
            ))
        );
        assert!(matches!(
            read_log(&folder.to_string_lossy(), 0),
            Err(FrameLogError::Unreadable(_))
        ));
        let invalid = folder.join("invalid.log");
        fs::write(&invalid, [0xFF, 0x0A]).unwrap();
        assert!(matches!(
            read_log(&invalid.to_string_lossy(), 0),
            Err(FrameLogError::Unreadable(_))
        ));
        let good = folder.join("good.log");
        fs::write(&good, FULL).unwrap();
        let summary = read_log(&good.to_string_lossy(), 0).unwrap();
        assert_eq!(summary.frames, 1);
        let _ = fs::remove_dir_all(&folder);
    }
}
