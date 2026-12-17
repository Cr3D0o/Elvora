//! Run-to-run evidence comparison owned by Rust.
//!
//! Inputs are the JSON form of `VXABRun` (camelCase keys, dates as seconds since 1970). The
//! output is the JSON form of `VXRunComparison`. The Swift launcher keeps the model and the
//! display formatting; every comparability gate and verdict is decided here.

use serde_json::{json, Value};
use std::collections::HashSet;

pub(crate) const MIN_FRAMES_PER_RUN: i64 = 120;
pub(crate) const MIN_RUN_SECONDS: f64 = 600.0;
pub(crate) const DRAWS_TOLERANCE: f64 = 0.10;
pub(crate) const LOW_DETAIL_DRAWS_TOLERANCE: f64 = 0.30;
const FRAME_TIME_BASIS: &str = "runtime 5-second aggregate report windows";

fn child<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object()?.get(key)
}

fn child_path<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in keys {
        current = child(current, key)?;
    }
    Some(current)
}

fn opt_f64(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn opt_i64(value: Option<&Value>) -> Option<i64> {
    value.and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_u64().and_then(|raw| i64::try_from(raw).ok()))
            .or_else(|| value.as_f64().map(|raw| raw as i64))
    })
}

/// Read-only view over one encoded run. Every missing optional field behaves like the Swift
/// synthesized `decodeIfPresent` default (nil), and every required field has the same default
/// as a decoded value.
#[derive(Clone, Copy)]
pub(crate) struct Run<'a> {
    value: &'a Value,
}

impl<'a> Run<'a> {
    pub(crate) fn new(value: &'a Value) -> Self {
        Self { value }
    }

    fn str(&self, key: &str) -> &'a str {
        child(self.value, key).and_then(Value::as_str).unwrap_or("")
    }

    fn opt_str(&self, key: &str) -> Option<&'a str> {
        child(self.value, key).and_then(Value::as_str)
    }

    fn f64(&self, key: &str) -> f64 {
        opt_f64(child(self.value, key)).unwrap_or(0.0)
    }

    fn opt_f64(&self, key: &str) -> Option<f64> {
        opt_f64(child(self.value, key))
    }

    fn i64(&self, key: &str) -> i64 {
        opt_i64(child(self.value, key)).unwrap_or(0)
    }

    fn opt_i64(&self, key: &str) -> Option<i64> {
        opt_i64(child(self.value, key))
    }

    fn context(&self) -> Option<&'a Value> {
        child(self.value, "context").filter(|value| value.is_object())
    }

    pub(crate) fn id(&self) -> &'a str {
        self.str("id")
    }

    pub(crate) fn mode(&self) -> &'a str {
        self.str("mode")
    }

    pub(crate) fn profile(&self) -> &'a str {
        self.str("profile")
    }

    pub(crate) fn build(&self) -> &'a str {
        self.str("build")
    }

    pub(crate) fn title_id(&self) -> Option<&'a str> {
        self.opt_str("titleID")
    }

    pub(crate) fn started_at(&self) -> f64 {
        self.f64("startedAt")
    }

    pub(crate) fn duration_seconds(&self) -> Option<f64> {
        self.opt_f64("durationSeconds")
    }

    pub(crate) fn frames(&self) -> i64 {
        self.i64("frames")
    }

    pub(crate) fn p50_ms(&self) -> f64 {
        self.f64("p50MS")
    }

    pub(crate) fn p95_ms(&self) -> f64 {
        self.f64("p95MS")
    }

    pub(crate) fn max_ms(&self) -> f64 {
        self.f64("maxMS")
    }

    pub(crate) fn draws(&self) -> i64 {
        self.i64("draws")
    }

    pub(crate) fn lever(&self) -> Option<&'a str> {
        self.opt_str("lever")
    }

    pub(crate) fn lever_switches(&self) -> Vec<String> {
        child(self.value, "leverSwitches")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn cache_identity_top(&self) -> Option<&'a str> {
        self.opt_str("cacheIdentity")
    }

    pub(crate) fn effective_cache_identity(&self) -> Option<&'a str> {
        self.cache_identity_top().or_else(|| {
            self.context()
                .and_then(|context| child_path(context, &["versions", "cacheIdentity"]))
                .and_then(Value::as_str)
        })
    }

    pub(crate) fn peak_resident_mb(&self) -> Option<f64> {
        self.opt_f64("peakResidentMB")
    }

    pub(crate) fn peak_footprint_mb(&self) -> Option<f64> {
        self.opt_f64("peakFootprintMB")
    }

    pub(crate) fn pressure_events(&self) -> Option<i64> {
        self.opt_i64("pressureEvents")
    }

    pub(crate) fn pipeline_ahead_status(&self) -> Option<&'a str> {
        self.opt_str("pipelineAheadStatus")
    }

    pub(crate) fn scene(&self) -> Option<&'a str> {
        self.context().map(|context| {
            context
                .get("scene")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        })
    }

    pub(crate) fn cache_applied(&self) -> Option<bool> {
        self.context()
            .and_then(|context| child(context, "cacheApplied"))
            .and_then(Value::as_bool)
    }

    pub(crate) fn cache_state(&self) -> Option<&'a str> {
        self.context()
            .and_then(|context| child_path(context, &["cache", "state"]))
            .and_then(Value::as_str)
    }

    pub(crate) fn manifest_fingerprint(&self) -> Option<&'a str> {
        self.context()
            .and_then(|context| child_path(context, &["manifest", "fingerprint"]))
            .and_then(Value::as_str)
    }

    pub(crate) fn frame_summary(&self) -> Option<&'a Value> {
        self.context()
            .and_then(|context| child(context, "frameSummary"))
            .filter(|value| value.is_object())
    }

    pub(crate) fn skipped_warmup_frames(&self) -> Option<i64> {
        self.frame_summary()
            .and_then(|summary| opt_i64(child(summary, "skippedWarmupFrames")))
    }

    pub(crate) fn dropped_per_frame_median(&self) -> Option<f64> {
        self.frame_summary()
            .and_then(|summary| opt_f64(child(summary, "droppedPerFrameMedian")))
    }

    fn frame_samples(&self) -> Option<&'a Vec<Value>> {
        self.context()
            .and_then(|context| child(context, "frameSamples"))
            .and_then(Value::as_array)
    }

    pub(crate) fn frame_samples_count(&self) -> Option<usize> {
        self.frame_samples().map(Vec::len)
    }

    pub(crate) fn raw_report_windows(&self) -> i64 {
        if let Some(raw) = self.opt_i64("rawFrameWindows") {
            return raw;
        }
        if let Some(count) = self.frame_samples_count() {
            return i64::try_from(count).unwrap_or(i64::MAX);
        }
        self.frames()
    }

    pub(crate) fn p99_ms(&self) -> Option<f64> {
        self.frame_summary()
            .and_then(|summary| opt_f64(child(summary, "p99FrameTimeMS")))
    }

    pub(crate) fn one_percent_low_fps(&self) -> Option<f64> {
        let summary = self.frame_summary()?;
        let slowest = opt_f64(child(summary, "slowestOnePercentMeanFrameTimeMS")).unwrap_or(0.0);
        Some(if slowest > 0.0 {
            1_000.0 / slowest
        } else {
            0.0
        })
    }

    pub(crate) fn median_fps(&self) -> f64 {
        let p50 = self.p50_ms();
        if p50 > 0.0 {
            1_000.0 / p50
        } else {
            0.0
        }
    }

    pub(crate) fn time_to_first_frame_seconds(&self) -> Option<f64> {
        self.context()
            .and_then(|context| child_path(context, &["startup", "timeToFirstFrameSeconds"]))
            .and_then(Value::as_f64)
    }

    fn system(&self) -> Option<&'a Value> {
        self.context()
            .and_then(|context| child(context, "system"))
            .filter(|value| value.is_object())
    }

    pub(crate) fn gpu_utilization_percent(&self) -> Option<f64> {
        self.system()
            .and_then(|system| opt_f64(child(system, "gpuUtilizationPercent")))
    }

    fn mean_host_cpu_percent(&self) -> Option<f64> {
        self.system()
            .and_then(|system| opt_f64(child(system, "meanHostCPUPercent")))
    }

    fn pipeline(&self) -> Option<&'a Value> {
        self.context()
            .and_then(|context| child(context, "pipeline"))
            .filter(|value| value.is_object())
    }

    fn startup(&self) -> Option<&'a Value> {
        self.context()
            .and_then(|context| child(context, "startup"))
            .filter(|value| value.is_object())
    }

    fn cache(&self) -> Option<&'a Value> {
        self.context()
            .and_then(|context| child(context, "cache"))
            .filter(|value| value.is_object())
    }

    fn manifest(&self) -> Option<&'a Value> {
        self.context()
            .and_then(|context| child(context, "manifest"))
            .filter(|value| value.is_object())
    }

    pub(crate) fn is_baseline(&self) -> bool {
        self.mode() == "checkout"
    }

    pub(crate) fn is_candidate(&self) -> bool {
        self.mode().starts_with("optimised") && !self.mode().contains("ceiling")
    }

    pub(crate) fn is_low_detail(&self) -> bool {
        self.mode().contains("lowdetail")
    }

    pub(crate) fn configuration_summary(&self) -> String {
        let mut parts = vec![self.profile().to_owned()];
        if let Some(lever) = self.lever() {
            if !lever.is_empty() {
                parts.push(format!("lever {lever}"));
            }
        }
        let mut switches = self.lever_switches();
        if !switches.is_empty() {
            switches.sort();
            parts.push(format!("switches {}", switches.join(", ")));
        }
        parts.join(" · ")
    }

    /// The Swift `VXRunContext.declaredLimitations` computed property, reconstructed from the
    /// serialized context fields. Used only for the first two descriptive warnings.
    pub(crate) fn declared_limitations(&self) -> Vec<String> {
        let Some(context) = self.context() else {
            return Vec::new();
        };
        let mut items: Vec<String> = context
            .get("limitations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        items.push(format!(
            "Frame times are {FRAME_TIME_BASIS}, not per-frame samples."
        ));
        items.push("The runtime reports dropped draw calls/dispatches per frame, not dropped presented frames; no dropped-frame count is derived.".to_owned());
        if self.scene() == Some("unknown") {
            items.push(
                "Scene was not recorded; comparisons that need a scene remain invalid.".to_owned(),
            );
        }
        if let (Some(summary), Some(samples)) = (self.frame_summary(), self.frame_samples()) {
            let frames = opt_i64(child(summary, "frames")).unwrap_or(0);
            if i64::try_from(samples.len()).unwrap_or(i64::MAX) > frames {
                let skipped = opt_i64(child(summary, "skippedWarmupFrames")).unwrap_or(0);
                items.push(format!(
                    "The summary excludes {skipped} warm-up report window(s); the raw samples retain all {}.",
                    samples.len()
                ));
            }
            let unparsed = opt_i64(child(summary, "unparsedFrameLines")).unwrap_or(0);
            if unparsed > 0 {
                items.push(format!(
                    "{unparsed} frame line(s) looked like a report but could not be parsed; they are counted in the report, not treated as absent."
                ));
            }
        }
        if self.startup().is_none() {
            items.push(
                "No timestamped first frame was present, so time-to-first-frame is unavailable."
                    .to_owned(),
            );
        }
        if self.gpu_utilization_percent().is_none() {
            items.push("GPU utilisation was not measured; only the runtime's per-window GPU time is reported.".to_owned());
        }
        if self.mean_host_cpu_percent().is_some() {
            items.push("CPU is the host process tree measured by ps, not the title's internal CPU accounting.".to_owned());
        }
        let job_duration = self
            .pipeline()
            .map(|pipeline| {
                opt_f64(child(pipeline, "warmJobSeconds")).is_some()
                    || opt_f64(child(pipeline, "prebuildJobSeconds")).is_some()
            })
            .unwrap_or(false);
        if job_duration {
            items.push("Warm and prebuild job durations include each process's own startup; they are not a sum of per-pipeline compile times.".to_owned());
        }
        if self.cache_applied() != Some(true) {
            items.push("The per-identity cache was not active for this launch; its cache/manifest evidence is not comparable with an active-cache run.".to_owned());
        }
        if self.cache().is_none() {
            items.push("No cache-state snapshot was attached.".to_owned());
        }
        if self.manifest().is_none() {
            items.push("No pipeline-manifest fingerprint was attached.".to_owned());
        }
        let mut seen = HashSet::new();
        items
            .into_iter()
            .filter(|item| !item.is_empty() && seen.insert(item.clone()))
            .collect()
    }
}

fn delta_percent(before: Option<f64>, after: Option<f64>) -> Option<f64> {
    let before = before?;
    let after = after?;
    if before <= 0.0 {
        return None;
    }
    Some((after - before) / before * 100.0)
}

/// Compares two individual runs only when title, build, scene, cache state and draw workload are
/// comparable. The verdict is descriptive and never claimable on its own.
pub fn compare(before: &Value, after: &Value) -> Value {
    let before = Run::new(before);
    let after = Run::new(after);
    let mut reasons: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = vec![
        "Single pair: this is a descriptive comparison, not a statistical claim.".to_owned(),
        format!("Frame times are {FRAME_TIME_BASIS}."),
    ];

    if before.id().eq_ignore_ascii_case(after.id()) {
        reasons.push("the two sides are the same run".to_owned());
    }
    if before.title_id() != after.title_id() {
        reasons.push("title IDs differ".to_owned());
    }
    if before.build() != after.build() {
        reasons.push("runtime build markers differ".to_owned());
    }
    let before_scene = before.scene();
    let after_scene = after.scene();
    if before_scene.is_none()
        || after_scene.is_none()
        || before_scene == Some("unknown")
        || after_scene == Some("unknown")
    {
        reasons.push("scene was not recorded for both runs".to_owned());
    } else if before_scene != after_scene {
        reasons.push("scenes differ".to_owned());
    }
    if before.cache_applied() != Some(true) || after.cache_applied() != Some(true) {
        reasons.push("the per-identity cache was not active for both runs".to_owned());
    }
    let before_cache_state = before.cache_state();
    let after_cache_state = after.cache_state();
    if before_cache_state.is_none() || after_cache_state.is_none() {
        reasons.push("cache state was not recorded for both runs".to_owned());
    } else if before_cache_state != after_cache_state {
        reasons.push("cache states differ".to_owned());
    }
    let before_cache_identity = before.effective_cache_identity();
    let after_cache_identity = after.effective_cache_identity();
    if before_cache_identity.is_none() || after_cache_identity.is_none() {
        reasons.push("cache identity was not recorded for both runs".to_owned());
    } else if before_cache_identity != after_cache_identity {
        reasons.push("cache identities differ".to_owned());
    }
    let before_warmup = before.skipped_warmup_frames();
    let after_warmup = after.skipped_warmup_frames();
    if before_warmup.is_none() || after_warmup.is_none() {
        reasons.push("warm-up exclusion was not recorded for both runs".to_owned());
    } else if before_warmup != after_warmup {
        reasons.push("warm-up exclusions differ".to_owned());
    }
    if before.draws() <= 0 || after.draws() <= 0 {
        reasons.push("draw workload was not recorded for both runs".to_owned());
    } else {
        let difference = (after.draws() - before.draws()).abs() as f64 / before.draws() as f64;
        if difference > DRAWS_TOLERANCE {
            reasons.push(format!("draw counts differ by {:.0}%", difference * 100.0));
        }
    }
    if before.frames() == 0 || after.frames() == 0 {
        reasons.push("a run has no measured report windows".to_owned());
    }
    let before_duration = before.duration_seconds();
    let after_duration = after.duration_seconds();
    if before_duration.is_none() || after_duration.is_none() {
        reasons.push("run duration was not recorded for both runs".to_owned());
    } else {
        let before_value = before_duration.unwrap_or(0.0);
        let after_value = after_duration.unwrap_or(0.0);
        let longer = before_value.max(after_value);
        if (before_value - after_value).abs() > 30.0_f64.max(longer * 0.10) {
            reasons.push(
                "run durations differ; the pair does not describe the same workload length"
                    .to_owned(),
            );
        }
    }
    let before_raw = before.raw_report_windows();
    let after_raw = after.raw_report_windows();
    let longer_raw = before_raw.max(after_raw);
    if longer_raw > 0
        && (before_raw - after_raw).abs() > 2_i64.max((longer_raw as f64 * 0.10) as i64)
    {
        reasons.push(
            "raw report-window counts differ; the pair is not repeatable evidence".to_owned(),
        );
    }
    let under_sampled = before_duration.unwrap_or(0.0) < MIN_RUN_SECONDS
        || after_duration.unwrap_or(0.0) < MIN_RUN_SECONDS
        || before_raw < MIN_FRAMES_PER_RUN
        || after_raw < MIN_FRAMES_PER_RUN;
    if under_sampled {
        reasons.push(
            "under-sampled pair: at least one side is below the five-run protocol's 600 s / 120 raw windows"
                .to_owned(),
        );
    }
    for limitation in before.declared_limitations().iter().take(2) {
        warnings.push(format!("Before: {limitation}"));
    }
    for limitation in after.declared_limitations().iter().take(2) {
        warnings.push(format!("After: {limitation}"));
    }
    let before_manifest = before.manifest_fingerprint();
    let after_manifest = after.manifest_fingerprint();
    if before_manifest.is_none() || after_manifest.is_none() {
        warnings.push(
            "A pipeline-manifest fingerprint is missing; the pair cannot prove the manifest was unchanged."
                .to_owned(),
        );
    } else if before_manifest != after_manifest {
        warnings.push(
            "The pipeline manifests differ; this pair compares two prepared selections.".to_owned(),
        );
    }
    if before.configuration_summary() != after.configuration_summary() {
        warnings.push(format!(
            "The configurations differ: {} vs {}.",
            before.configuration_summary(),
            after.configuration_summary()
        ));
    }
    if before.gpu_utilization_percent().is_none() || after.gpu_utilization_percent().is_none() {
        warnings.push("GPU utilisation is not available for both runs.".to_owned());
    }

    let p50 = delta_percent(Some(before.p50_ms()), Some(after.p50_ms()));
    let p95 = delta_percent(Some(before.p95_ms()), Some(after.p95_ms()));
    let p99 = delta_percent(before.p99_ms(), after.p99_ms());
    let max = delta_percent(Some(before.max_ms()), Some(after.max_ms()));
    let fps = delta_percent(Some(before.median_fps()), Some(after.median_fps()));
    let low = delta_percent(before.one_percent_low_fps(), after.one_percent_low_fps());
    let rss = delta_percent(before.peak_resident_mb(), after.peak_resident_mb());
    let footprint = delta_percent(before.peak_footprint_mb(), after.peak_footprint_mb());
    let ttff = delta_percent(
        before.time_to_first_frame_seconds(),
        after.time_to_first_frame_seconds(),
    );
    let dropped = match (
        before.dropped_per_frame_median(),
        after.dropped_per_frame_median(),
    ) {
        (Some(old), Some(new)) => Some(new - old),
        _ => None,
    };

    let verdict = if !reasons.is_empty() {
        "inconclusive"
    } else if (matches!(p99, Some(value) if value >= 10.0) && p50.unwrap_or(0.0) > -2.0)
        || matches!(p50, Some(value) if value >= 5.0)
    {
        "regression"
    } else if matches!(p50, Some(value) if value <= -5.0) && p99.unwrap_or(0.0) < 10.0 {
        "improvement"
    } else {
        "noMeasuredDifference"
    };

    json!({
        "beforeID": before.id(),
        "afterID": after.id(),
        "titleID": before.title_id().or_else(|| after.title_id()),
        "scene": if before_scene == after_scene { before_scene } else { None },
        "cacheState": if before_cache_state == after_cache_state { before_cache_state } else { None },
        "verdict": verdict,
        "p50DeltaPercent": p50,
        "p95DeltaPercent": p95,
        "p99DeltaPercent": p99,
        "maxDeltaPercent": max,
        "medianFPSDeltaPercent": fps,
        "onePercentLowFPSDeltaPercent": low,
        "peakRSSDeltaPercent": rss,
        "peakFootprintDeltaPercent": footprint,
        "timeToFirstFrameDeltaPercent": ttff,
        "droppedDrawsPerFrameDelta": dropped,
        "beforeDurationSeconds": before_duration,
        "afterDurationSeconds": after_duration,
        "beforeRawFrameWindows": before_raw,
        "afterRawFrameWindows": after_raw,
        "beforeMeasuredFrameWindows": before.frames(),
        "afterMeasuredFrameWindows": after.frames(),
        "underSampled": under_sampled,
        "reasons": reasons,
        "warnings": warnings,
    })
}

fn latest<'a>(runs: &[Run<'a>]) -> Option<Run<'a>> {
    let mut selected: Option<Run<'a>> = None;
    for run in runs {
        match selected {
            Some(current) if run.started_at() > current.started_at() => selected = Some(*run),
            None => selected = Some(*run),
            _ => {}
        }
    }
    selected
}

/// The newest checkout and newest candidate in one title's history, if both exist.
pub fn latest_pair(runs: &[Value], title_id: Option<&str>) -> Option<Value> {
    let views: Vec<Run<'_>> = runs.iter().map(Run::new).collect();
    let scoped: Vec<Run<'_>> = match title_id {
        Some(id) => views
            .iter()
            .copied()
            .filter(|run| run.title_id() == Some(id))
            .collect(),
        None => views,
    };
    let baseline = latest(
        &scoped
            .iter()
            .copied()
            .filter(Run::is_baseline)
            .collect::<Vec<_>>(),
    )?;
    let candidate = latest(
        &scoped
            .iter()
            .copied()
            .filter(Run::is_candidate)
            .collect::<Vec<_>>(),
    )?;
    Some(compare(baseline.value, candidate.value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(id: &str, mode: &str, p50: f64, started: f64) -> Value {
        json!({
            "id": id,
            "mode": mode,
            "profile": if mode == "checkout" { "checkout-default" } else { "16gb" },
            "build": "1.0",
            "titleID": "gta",
            "startedAt": started,
            "durationSeconds": 600.0,
            "frames": 120,
            "rawFrameWindows": 120,
            "p50MS": p50,
            "p95MS": p50 * 1.1,
            "maxMS": p50 * 1.3,
            "medianGPUMS": p50 * 0.6,
            "draws": 4800,
            "cacheIdentity": "cache-test",
            "context": {
                "scene": "gameplay",
                "cacheApplied": true,
                "cache": {"state": "warm", "bytes": 1, "files": 1},
                "manifest": {"fingerprint": "manifest-test", "build": "1.0", "identity": "cache-test", "mode": "test", "keys": 1, "truncated": false, "recordedAt": 1800000000.0},
                "frameSummary": {
                    "frames": 115,
                    "skippedWarmupFrames": 5,
                    "unmeasurableFrames": 0,
                    "medianFrameTimeMS": p50,
                    "p95FrameTimeMS": p50 * 1.1,
                    "p99FrameTimeMS": p50 * 1.3,
                    "maxFrameTimeMS": p50 * 1.3,
                    "minFrameTimeMS": p50,
                    "meanFrameTimeMS": p50,
                    "slowestOnePercentMeanFrameTimeMS": p50 * 1.2,
                    "frameTimeStdDevMS": 0.0,
                    "medianPreparingMS": 1.0,
                    "medianGPUMS": p50 * 0.6,
                    "medianDrawsPerFrame": 4800,
                    "droppedFrameReports": 0,
                    "unparsedFrameLines": 0
                }
            }
        })
    }

    #[test]
    fn compare_reports_delta_and_descriptive_verdict() {
        let before = run(
            "00000000-0000-0000-0000-000000000001",
            "checkout",
            100.0,
            0.0,
        );
        let after = run(
            "00000000-0000-0000-0000-000000000002",
            "optimised",
            90.0,
            1.0,
        );
        let result = compare(&before, &after);
        assert_eq!(result["verdict"], "improvement");
        let delta = result["p50DeltaPercent"].as_f64().unwrap();
        assert!((delta + 10.0).abs() < 0.0001);
        let warnings = result["warnings"].as_array().unwrap();
        assert!(warnings
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("descriptive")));
        assert!(warnings
            .iter()
            .any(|warning| { warning.as_str().unwrap().contains("configurations differ") }));
        assert!(warnings
            .iter()
            .any(|warning| warning.as_str().unwrap().starts_with("Before:")));
    }

    #[test]
    fn compare_rejects_mismatched_scene_cache_and_draw_workload() {
        let before = run(
            "00000000-0000-0000-0000-000000000001",
            "checkout",
            100.0,
            0.0,
        );
        let mut menu = run(
            "00000000-0000-0000-0000-000000000002",
            "optimised",
            80.0,
            1.0,
        );
        menu["context"]["scene"] = json!("menu");
        let result = compare(&before, &menu);
        assert_eq!(result["verdict"], "inconclusive");
        assert!(result["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason.as_str().unwrap() == "scenes differ"));

        let mut cold = run(
            "00000000-0000-0000-0000-000000000003",
            "optimised",
            80.0,
            1.0,
        );
        cold["context"]["cache"]["state"] = json!("cold");
        assert_eq!(compare(&before, &cold)["verdict"], "inconclusive");

        let mut no_draws = run(
            "00000000-0000-0000-0000-000000000004",
            "optimised",
            90.0,
            1.0,
        );
        no_draws["draws"] = json!(0);
        let result = compare(&before, &no_draws);
        assert_eq!(result["verdict"], "inconclusive");
        assert!(result["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason
                .as_str()
                .unwrap()
                .contains("draw workload was not recorded")));
    }

    #[test]
    fn compare_flags_under_sampled_short_duration() {
        let before = run(
            "00000000-0000-0000-0000-000000000001",
            "checkout",
            100.0,
            0.0,
        );
        let mut after = run(
            "00000000-0000-0000-0000-000000000002",
            "optimised",
            90.0,
            1.0,
        );
        after["durationSeconds"] = json!(60.0);
        after["frames"] = json!(4);
        after["rawFrameWindows"] = json!(9);
        let result = compare(&before, &after);
        assert_eq!(result["verdict"], "inconclusive");
        assert_eq!(result["underSampled"], true);
        assert_eq!(result["beforeRawFrameWindows"], 120);
        assert_eq!(result["afterMeasuredFrameWindows"], 4);
        let reasons = result["reasons"].as_array().unwrap();
        assert!(reasons
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("run durations differ")));
        assert!(reasons
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("under-sampled")));
    }

    #[test]
    fn compare_regression_rules_match_thresholds() {
        let before = run(
            "00000000-0000-0000-0000-000000000001",
            "checkout",
            100.0,
            0.0,
        );
        let after = run(
            "00000000-0000-0000-0000-000000000002",
            "optimised",
            110.0,
            1.0,
        );
        let result = compare(&before, &after);
        assert_eq!(result["verdict"], "regression");

        let after = run(
            "00000000-0000-0000-0000-000000000003",
            "optimised",
            103.0,
            1.0,
        );
        assert_eq!(compare(&before, &after)["verdict"], "noMeasuredDifference");
    }

    #[test]
    fn latest_pair_picks_newest_checkout_and_candidate_for_title() {
        let runs = vec![
            run(
                "00000000-0000-0000-0000-000000000001",
                "checkout",
                100.0,
                0.0,
            ),
            run(
                "00000000-0000-0000-0000-000000000002",
                "optimised",
                90.0,
                1.0,
            ),
            run(
                "00000000-0000-0000-0000-000000000003",
                "checkout",
                95.0,
                2.0,
            ),
            run(
                "00000000-0000-0000-0000-000000000004",
                "optimised",
                85.0,
                3.0,
            ),
        ];
        let pair = latest_pair(&runs, Some("gta")).unwrap();
        assert_eq!(pair["beforeID"], "00000000-0000-0000-0000-000000000003");
        assert_eq!(pair["afterID"], "00000000-0000-0000-0000-000000000004");
        assert!(latest_pair(&runs, Some("other")).is_none());
    }
}
