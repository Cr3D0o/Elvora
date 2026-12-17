//! VORTEX A/B and single-lever evaluation policy owned by Rust.
//!
//! The inputs are JSON runs (camelCase keys, numeric epoch seconds). The policy is deliberately
//! strict: it gates comparability, resamples medians with a fixed seed and keeps single-lever
//! attribution separate from the full profile A/B.

use crate::compare::{
    Run, DRAWS_TOLERANCE, LOW_DETAIL_DRAWS_TOLERANCE, MIN_FRAMES_PER_RUN, MIN_RUN_SECONDS,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const MINIMUM_RUNS: usize = 5;
pub const MINIMUM_DELTA_PERCENT: f64 = 5.0;
pub const BOOTSTRAP_ITERATIONS: usize = 2_000;
const SINGLE_LEVER_MINIMUM_RUNS: usize = 3;
const SINGLE_LEVER_MAXIMUM_FRAME_REGRESSION_PERCENT: f64 = 2.0;
const SINGLE_LEVER_MINIMUM_RSS_IMPROVEMENT_PERCENT: f64 = 5.0;
const BOOTSTRAP_SEED: u64 = 0x5EED_1234_ABCD_9876;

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

pub(crate) fn median_lower(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.total_cmp(right));
    sorted[(sorted.len() - 1) / 2]
}

fn median_upper(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.total_cmp(right));
    sorted[sorted.len() / 2]
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (fraction * sorted.len() as f64).ceil() as isize - 1;
    let index = rank.clamp(0, sorted.len() as isize - 1) as usize;
    sorted[index]
}

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn index(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next() % upper as u64) as usize
    }
}

fn resample(values: &[f64], generator: &mut SplitMix64) -> Vec<f64> {
    if values.is_empty() {
        return Vec::new();
    }
    (0..values.len())
        .map(|_| values[generator.index(values.len())])
        .collect()
}

/// Resamples each side's medians 2,000 times with a fixed seed. Returns the 2.5 % and 97.5 %
/// percentiles of the candidate-vs-baseline median delta in percent.
pub fn bootstrap_interval(baseline: &[f64], candidate: &[f64]) -> (f64, f64) {
    if baseline.is_empty() || candidate.is_empty() {
        return (0.0, 0.0);
    }
    let mut generator = SplitMix64::new(BOOTSTRAP_SEED);
    let mut differences = Vec::with_capacity(BOOTSTRAP_ITERATIONS);
    for _ in 0..BOOTSTRAP_ITERATIONS {
        let base = resample(baseline, &mut generator);
        let candidate_sample = resample(candidate, &mut generator);
        let base_median = median_lower(&base);
        differences.push(if base_median > 0.0 {
            (median_lower(&candidate_sample) - base_median) / base_median * 100.0
        } else {
            0.0
        });
    }
    differences.sort_by(|left, right| left.total_cmp(right));
    (
        percentile(&differences, 0.025),
        percentile(&differences, 0.975),
    )
}

fn max_optional_f64(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut maximum: Option<f64> = None;
    for value in values {
        maximum = Some(match maximum {
            Some(current) if value > current => value,
            Some(current) => current,
            None => value,
        });
    }
    maximum
}

fn max_optional_i64(values: impl Iterator<Item = i64>) -> Option<i64> {
    let mut maximum: Option<i64> = None;
    for value in values {
        maximum = Some(match maximum {
            Some(current) if value > current => value,
            Some(current) => current,
            None => value,
        });
    }
    maximum
}

fn need_more_runs(baseline_runs: usize, candidate_runs: usize) -> Value {
    json!({
        "verdict": "needMoreRuns",
        "baselineRuns": baseline_runs,
        "candidateRuns": candidate_runs,
        "requiredRuns": MINIMUM_RUNS,
        "p50DeltaPercent": 0.0,
        "p99DeltaPercent": null,
        "peakRSSDeltaPercent": null,
        "startupDeltaPercent": null,
        "scene": null,
        "cacheState": null,
        "intervalLowPercent": 0.0,
        "intervalHighPercent": 0.0,
        "reasons": [],
        "warnings": [],
    })
}

fn invalid_evaluation(
    baseline_runs: usize,
    candidate_runs: usize,
    reasons: Vec<String>,
    warnings: Vec<String>,
) -> Value {
    json!({
        "verdict": "invalid",
        "baselineRuns": baseline_runs,
        "candidateRuns": candidate_runs,
        "requiredRuns": MINIMUM_RUNS,
        "p50DeltaPercent": 0.0,
        "p99DeltaPercent": null,
        "peakRSSDeltaPercent": null,
        "startupDeltaPercent": null,
        "scene": null,
        "cacheState": null,
        "intervalLowPercent": 0.0,
        "intervalHighPercent": 0.0,
        "reasons": reasons,
        "warnings": warnings,
    })
}

/// Evaluates the full-profile A/B protocol over encoded runs.
pub fn evaluate(runs: &[Value], title_id: Option<&str>) -> Value {
    let all_views: Vec<Run<'_>> = runs.iter().map(Run::new).collect();

    let latest_title: Option<String> = match title_id {
        Some(title) => Some(title.to_owned()),
        None => {
            let titled: Vec<Run<'_>> = all_views
                .iter()
                .copied()
                .filter(|run| {
                    run.title_id()
                        .map(|title| !title.is_empty())
                        .unwrap_or(false)
                })
                .collect();
            latest(&titled).and_then(|run| run.title_id().map(str::to_owned))
        }
    };
    let titled: Vec<Run<'_>> = match &latest_title {
        Some(title) => all_views
            .iter()
            .copied()
            .filter(|run| run.title_id() == Some(title.as_str()))
            .collect(),
        None => all_views,
    };

    let known_build_runs: Vec<Run<'_>> = titled
        .iter()
        .copied()
        .filter(|run| !run.build().is_empty() && run.build() != "unknown")
        .collect();
    let known_build = latest(&known_build_runs).map(|run| run.build().to_owned());
    let scoped: Vec<Run<'_>> = match &known_build {
        Some(build) => titled
            .iter()
            .copied()
            .filter(|run| run.build() == build.as_str())
            .collect(),
        None => titled,
    };

    let baseline: Vec<Run<'_>> = scoped
        .iter()
        .copied()
        .filter(|run| run.is_baseline())
        .collect();
    let mut candidate: Vec<Run<'_>> = scoped
        .iter()
        .copied()
        .filter(|run| run.is_candidate())
        .collect();

    if let Some(latest_mode) = latest(&candidate).map(|run| run.mode().to_owned()) {
        candidate.retain(|run| run.mode() == latest_mode);
    }
    if let Some(newest) = latest(&candidate) {
        let latest_ahead = newest.pipeline_ahead_status();
        candidate.retain(|run| run.pipeline_ahead_status() == latest_ahead);
    }
    if let Some(latest_profile) = latest(&candidate).map(|run| run.profile().to_owned()) {
        candidate.retain(|run| run.profile() == latest_profile);
    }
    if let Some(latest_configuration) = latest(&candidate).map(|run| run.configuration_summary()) {
        candidate.retain(|run| run.configuration_summary() == latest_configuration);
    }

    if baseline.len() < MINIMUM_RUNS || candidate.len() < MINIMUM_RUNS {
        return need_more_runs(baseline.len(), candidate.len());
    }

    let mut reasons: Vec<String> = Vec::new();
    let warnings: Vec<String> = Vec::new();
    let mut all: Vec<Run<'_>> = Vec::with_capacity(baseline.len() + candidate.len());
    all.extend(baseline.iter().copied());
    all.extend(candidate.iter().copied());

    if baseline
        .iter()
        .any(|run| run.pipeline_ahead_status() == Some("enabled"))
    {
        reasons.push("a checkout run had pipeline-ahead enabled".to_owned());
    }
    if baseline
        .iter()
        .any(|run| run.lever().is_some() || !run.lever_switches().is_empty())
    {
        reasons.push("a checkout run enabled a candidate lever or switch".to_owned());
    }
    if baseline
        .iter()
        .any(|run| run.profile() != "checkout-default")
    {
        reasons.push("a checkout run used a non-default profile".to_owned());
    }
    if candidate.iter().any(|run| run.lever().is_some()) {
        reasons.push(
            "a candidate is a single-lever run; the profile A/B keeps that experiment separate"
                .to_owned(),
        );
    }
    let candidate_configurations: BTreeSet<String> = candidate
        .iter()
        .map(|run| run.configuration_summary())
        .collect();
    if candidate_configurations.len() > 1 {
        reasons.push(
            "candidate configurations differ; the profile A/B cannot attribute a result to one profile"
                .to_owned(),
        );
    }

    let cache_states: BTreeSet<&str> = all.iter().filter_map(|run| run.cache_state()).collect();
    if all.iter().any(|run| run.cache_applied() != Some(true)) {
        reasons.push("the per-identity cache was not active for every run".to_owned());
    }
    if all.iter().any(|run| run.cache_state().is_none()) {
        reasons.push("cache state was not recorded for every run".to_owned());
    } else if cache_states.len() > 1 {
        reasons.push(format!(
            "cache states differ ({}); compare like for like",
            cache_states.iter().copied().collect::<Vec<_>>().join(", ")
        ));
    }
    let cache_identities: BTreeSet<&str> = all
        .iter()
        .filter_map(|run| run.effective_cache_identity())
        .collect();
    if all
        .iter()
        .any(|run| run.effective_cache_identity().is_none())
    {
        reasons.push("cache identity was not recorded for every run".to_owned());
    } else if cache_identities.len() > 1 {
        reasons.push(
            "cache identities differ; the two sides used different runtime/cache identities"
                .to_owned(),
        );
    }
    let manifest_count = all
        .iter()
        .filter(|run| run.manifest_fingerprint().is_some())
        .count();
    if manifest_count != all.len() {
        reasons.push("a pipeline-manifest fingerprint was not recorded for every run".to_owned());
    } else {
        let baseline_manifests: BTreeSet<&str> = baseline
            .iter()
            .filter_map(|run| run.manifest_fingerprint())
            .collect();
        let candidate_manifests: BTreeSet<&str> = candidate
            .iter()
            .filter_map(|run| run.manifest_fingerprint())
            .collect();
        if baseline_manifests.len() > 1 || candidate_manifests.len() > 1 {
            reasons.push("pipeline-manifest fingerprints changed within a side".to_owned());
        }
    }
    let warmups: BTreeSet<i64> = all
        .iter()
        .filter_map(|run| run.skipped_warmup_frames())
        .collect();
    if all.iter().any(|run| run.frame_summary().is_none()) {
        reasons.push("warm-up exclusion was not recorded for every run".to_owned());
    } else if warmups.len() > 1 {
        reasons.push("warm-up exclusions differ; the percentages cannot be compared".to_owned());
    }
    let scenes: BTreeSet<&str> = all
        .iter()
        .filter_map(|run| run.scene())
        .filter(|scene| *scene != "unknown")
        .collect();
    if all
        .iter()
        .any(|run| run.scene().is_none() || run.scene() == Some("unknown"))
    {
        reasons.push(
            "scene was not recorded for every run (gameplay, menu, loading or other)".to_owned(),
        );
    } else if scenes.len() > 1 {
        reasons.push(format!(
            "scenes differ ({}); the runs are not comparable",
            scenes.iter().copied().collect::<Vec<_>>().join(", ")
        ));
    }
    if all
        .iter()
        .any(|run| run.raw_report_windows() < MIN_FRAMES_PER_RUN)
    {
        reasons.push(format!(
            "a run has fewer than {MIN_FRAMES_PER_RUN} raw report windows (warm-up included)"
        ));
    }
    if all
        .iter()
        .any(|run| run.duration_seconds().unwrap_or(0.0) < MIN_RUN_SECONDS)
    {
        reasons.push(format!(
            "a run is shorter than {} minutes of wall clock",
            (MIN_RUN_SECONDS / 60.0) as i64
        ));
    }
    if all.iter().any(|run| {
        let p50 = run.p50_ms();
        let p95 = run.p95_ms();
        !p50.is_finite() || p50 <= 0.0 || p95 <= 0.0
    }) {
        reasons.push("a run has no positive frame time".to_owned());
    }

    let mut ordered = all.clone();
    ordered.sort_by(|left, right| left.started_at().total_cmp(&right.started_at()));
    let start = ordered.len().saturating_sub(2 * MINIMUM_RUNS);
    let mut longest_run = 0_usize;
    let mut streak = 0_usize;
    let mut previous: Option<bool> = None;
    for run in &ordered[start..] {
        let side = run.is_baseline();
        streak = if previous == Some(side) {
            streak + 1
        } else {
            1
        };
        previous = Some(side);
        longest_run = longest_run.max(streak);
    }
    if longest_run > 2 {
        reasons.push(
            "the two sides were not alternated; a block of runs lets the Mac's heat bias the result"
                .to_owned(),
        );
    }

    let baseline_draws = median_lower(
        &baseline
            .iter()
            .map(|run| run.draws() as f64)
            .collect::<Vec<_>>(),
    );
    let candidate_draws = median_lower(
        &candidate
            .iter()
            .map(|run| run.draws() as f64)
            .collect::<Vec<_>>(),
    );
    let tolerance = if all.iter().any(Run::is_low_detail) {
        LOW_DETAIL_DRAWS_TOLERANCE
    } else {
        DRAWS_TOLERANCE
    };
    if baseline_draws <= 0.0 || candidate_draws <= 0.0 {
        reasons.push(
            "draw workload was not recorded for both sides; the scenes cannot be proven equivalent"
                .to_owned(),
        );
    } else {
        let difference = (candidate_draws - baseline_draws).abs() / baseline_draws;
        if difference > tolerance {
            reasons.push(format!(
                "draw counts differ by {:.0}%; the scenes are not comparable",
                difference * 100.0
            ));
        }
    }
    if !reasons.is_empty() {
        return invalid_evaluation(baseline.len(), candidate.len(), reasons, warnings);
    }

    let baseline_p50: Vec<f64> = baseline.iter().map(|run| run.p50_ms()).collect();
    let candidate_p50: Vec<f64> = candidate.iter().map(|run| run.p50_ms()).collect();
    let base_median = median_lower(&baseline_p50);
    let candidate_median = median_lower(&candidate_p50);
    let delta = if base_median > 0.0 {
        (candidate_median - base_median) / base_median * 100.0
    } else {
        0.0
    };
    let baseline_p99: Vec<f64> = baseline.iter().filter_map(|run| run.p99_ms()).collect();
    let candidate_p99: Vec<f64> = candidate.iter().filter_map(|run| run.p99_ms()).collect();
    let p99_delta: Option<f64> = if baseline_p99.is_empty() || candidate_p99.is_empty() {
        None
    } else {
        let base = median_lower(&baseline_p99);
        if base > 0.0 {
            Some((median_lower(&candidate_p99) - base) / base * 100.0)
        } else {
            None
        }
    };
    let baseline_rss = max_optional_f64(baseline.iter().filter_map(|run| run.peak_resident_mb()));
    let candidate_rss = max_optional_f64(candidate.iter().filter_map(|run| run.peak_resident_mb()));
    let rss_delta: Option<f64> = match (baseline_rss, candidate_rss) {
        (Some(base), Some(candidate)) if base > 0.0 => Some((candidate - base) / base * 100.0),
        _ => None,
    };
    let baseline_startup: Vec<f64> = baseline
        .iter()
        .filter_map(|run| run.time_to_first_frame_seconds())
        .collect();
    let candidate_startup: Vec<f64> = candidate
        .iter()
        .filter_map(|run| run.time_to_first_frame_seconds())
        .collect();
    let startup_delta: Option<f64> = if baseline_startup.is_empty() || candidate_startup.is_empty()
    {
        None
    } else {
        let base = median_lower(&baseline_startup);
        if base > 0.0 {
            Some((median_lower(&candidate_startup) - base) / base * 100.0)
        } else {
            None
        }
    };

    let mut warnings = warnings;
    if p99_delta.is_none() {
        warnings.push("p99 is unavailable for both sides; the verdict uses p50 only".to_owned());
    }
    if all
        .iter()
        .any(|run| run.gpu_utilization_percent().is_none())
    {
        warnings.push(
            "GPU utilisation was not measured; GPU time per report window is separate evidence"
                .to_owned(),
        );
    }
    let interval = bootstrap_interval(&baseline_p50, &candidate_p50);
    let verdict = if (interval.0 <= 0.0 && interval.1 >= 0.0) || delta.abs() < MINIMUM_DELTA_PERCENT
    {
        "noMeasuredDifference"
    } else if delta < 0.0 {
        "candidateFaster"
    } else {
        "candidateSlower"
    };

    json!({
        "verdict": verdict,
        "baselineRuns": baseline.len(),
        "candidateRuns": candidate.len(),
        "requiredRuns": MINIMUM_RUNS,
        "p50DeltaPercent": delta,
        "p99DeltaPercent": p99_delta,
        "peakRSSDeltaPercent": rss_delta,
        "startupDeltaPercent": startup_delta,
        "scene": scenes.iter().next().copied(),
        "cacheState": cache_states.iter().next().copied(),
        "intervalLowPercent": interval.0,
        "intervalHighPercent": interval.1,
        "reasons": [],
        "warnings": warnings,
    })
}

/// A screening gate for one single-memory-lever experiment.
pub fn single_lever_evaluate(baseline_values: &[Value], candidate_values: &[Value]) -> Value {
    let baseline: Vec<Run<'_>> = baseline_values.iter().map(Run::new).collect();
    let candidate: Vec<Run<'_>> = candidate_values.iter().map(Run::new).collect();
    let mut reasons: Vec<String> = Vec::new();
    let mut all: Vec<Run<'_>> = Vec::with_capacity(baseline.len() + candidate.len());
    all.extend(baseline.iter().copied());
    all.extend(candidate.iter().copied());

    let cache_states: BTreeSet<&str> = all.iter().filter_map(|run| run.cache_state()).collect();
    if all.iter().any(|run| run.cache_applied() != Some(true)) {
        reasons.push("the per-identity cache was not active for every run".to_owned());
    }
    if all.iter().any(|run| run.cache_state().is_none()) {
        reasons.push("cache state was not recorded for every run".to_owned());
    } else if cache_states.len() > 1 {
        reasons
            .push("cache states differ; a cold run cannot be compared with a warm one".to_owned());
    }
    let cache_identities: BTreeSet<&str> = all
        .iter()
        .filter_map(|run| run.effective_cache_identity())
        .collect();
    if all
        .iter()
        .any(|run| run.effective_cache_identity().is_none())
    {
        reasons.push("cache identity was not recorded for every run".to_owned());
    } else if cache_identities.len() > 1 {
        reasons.push("cache identities differ".to_owned());
    }
    let manifest_count = all
        .iter()
        .filter(|run| run.manifest_fingerprint().is_some())
        .count();
    if manifest_count != all.len() {
        reasons.push("a pipeline-manifest fingerprint was not recorded for every run".to_owned());
    } else {
        let baseline_manifests: BTreeSet<&str> = baseline
            .iter()
            .filter_map(|run| run.manifest_fingerprint())
            .collect();
        let candidate_manifests: BTreeSet<&str> = candidate
            .iter()
            .filter_map(|run| run.manifest_fingerprint())
            .collect();
        if baseline_manifests.len() > 1 || candidate_manifests.len() > 1 {
            reasons.push("pipeline-manifest fingerprints changed within a side".to_owned());
        }
    }
    let warmups: BTreeSet<i64> = all
        .iter()
        .filter_map(|run| run.skipped_warmup_frames())
        .collect();
    if all.iter().any(|run| run.frame_summary().is_none()) {
        reasons.push("warm-up exclusion was not recorded for every run".to_owned());
    } else if warmups.len() > 1 {
        reasons.push("warm-up exclusions differ".to_owned());
    }
    let scenes: BTreeSet<&str> = all
        .iter()
        .filter_map(|run| run.scene())
        .filter(|scene| *scene != "unknown")
        .collect();
    if all
        .iter()
        .any(|run| run.scene().is_none() || run.scene() == Some("unknown"))
    {
        reasons.push("scene was not recorded for every run".to_owned());
    } else if scenes.len() > 1 {
        reasons.push("scenes differ; the runs are not comparable".to_owned());
    }

    let baseline_levers: BTreeSet<&str> = baseline
        .iter()
        .filter_map(|run| run.lever())
        .filter(|lever| !lever.is_empty())
        .collect();
    let candidate_levers: BTreeSet<&str> = candidate
        .iter()
        .filter_map(|run| run.lever())
        .filter(|lever| !lever.is_empty())
        .collect();
    if baseline.is_empty() || candidate.is_empty() {
        reasons.push("both sides need a run".to_owned());
    }
    if !baseline_levers.is_empty() {
        reasons.push("baseline runs name a lever".to_owned());
    }
    if baseline.iter().any(|run| !run.lever_switches().is_empty()) {
        reasons.push("baseline runs set a candidate switch".to_owned());
    }
    if baseline
        .iter()
        .any(|run| run.profile() != "checkout-default")
    {
        reasons.push("baseline runs used a non-default profile".to_owned());
    }
    let candidate_profiles: BTreeSet<&str> = candidate.iter().map(|run| run.profile()).collect();
    if candidate_profiles.len() > 1 {
        reasons.push("candidate profiles differ; the lever cannot be attributed".to_owned());
    }
    if candidate_levers.len() != 1 {
        reasons.push("candidate must name exactly one lever".to_owned());
    }
    let candidate_switch_sets: Vec<BTreeSet<String>> = candidate
        .iter()
        .map(|run| run.lever_switches().into_iter().collect())
        .collect();
    if candidate_switch_sets.iter().any(BTreeSet::is_empty) {
        reasons.push("candidate has no switch evidence".to_owned());
    } else {
        let unique_sets: BTreeSet<Vec<String>> = candidate_switch_sets
            .iter()
            .map(|set| set.iter().cloned().collect())
            .collect();
        let first_len = candidate_switch_sets
            .first()
            .map(BTreeSet::len)
            .unwrap_or(0);
        if unique_sets.len() != 1 || first_len != 1 {
            reasons
                .push("every candidate run must set the same single environment switch".to_owned());
        }
    }

    if let Some(first) = baseline.first() {
        if first.draws() <= 0 {
            reasons.push("baseline draw workload was not recorded".to_owned());
        }
        let mismatched = all.iter().any(|run| {
            run.build() != first.build()
                || run.title_id() != first.title_id()
                || (run.cache_identity_top().is_some()
                    && first.cache_identity_top().is_some()
                    && run.cache_identity_top() != first.cache_identity_top())
                || (run.draws() - first.draws()).abs() > 1_i64.max(first.draws() / 10)
                || (run.frames() - first.frames()).abs() > 1_i64.max(first.frames() / 10)
        });
        if mismatched {
            reasons.push("build, title, cache, draws or frame reports differ".to_owned());
        }
        if all.iter().any(|run| run.duration_seconds().is_none()) {
            reasons.push("a run has no recorded wall-clock duration".to_owned());
        } else if let Some(short) = all
            .iter()
            .find(|run| run.duration_seconds().unwrap_or(0.0) < 60.0)
        {
            reasons.push(format!(
                "run {} is shorter than 60 seconds",
                short.id().to_ascii_uppercase()
            ));
        }
        if all
            .iter()
            .any(|run| run.raw_report_windows() < MIN_FRAMES_PER_RUN)
        {
            reasons.push(format!(
                "a run has fewer than {MIN_FRAMES_PER_RUN} raw report windows"
            ));
        }
    }

    let baseline_p50 = median_upper(&baseline.iter().map(|run| run.p50_ms()).collect::<Vec<_>>());
    let candidate_p50 = median_upper(&candidate.iter().map(|run| run.p50_ms()).collect::<Vec<_>>());
    let p50_delta = if baseline_p50 > 0.0 {
        (baseline_p50 - candidate_p50) / baseline_p50 * 100.0
    } else {
        0.0
    };
    let baseline_rss = max_optional_f64(baseline.iter().filter_map(|run| run.peak_resident_mb()));
    let candidate_rss = max_optional_f64(candidate.iter().filter_map(|run| run.peak_resident_mb()));
    let rss_delta = match (baseline_rss, candidate_rss) {
        (Some(base), Some(candidate)) if base > 0.0 => Some((base - candidate) / base * 100.0),
        _ => None,
    };
    let baseline_pressure =
        max_optional_i64(baseline.iter().filter_map(|run| run.pressure_events()));
    let candidate_pressure =
        max_optional_i64(candidate.iter().filter_map(|run| run.pressure_events()));
    let pressure_delta = match (baseline_pressure, candidate_pressure) {
        (Some(base), Some(candidate)) => Some(base - candidate),
        _ => None,
    };

    if p50_delta < -SINGLE_LEVER_MAXIMUM_FRAME_REGRESSION_PERCENT {
        reasons.push(format!("p50 frame time regressed by {:.1}%", -p50_delta));
    }
    if let Some(delta) = pressure_delta {
        if delta < 0 {
            reasons.push(format!(
                "memory pressure increased by {} event(s)",
                delta.abs()
            ));
        }
    }
    let rss_improved = rss_delta.unwrap_or(0.0) >= SINGLE_LEVER_MINIMUM_RSS_IMPROVEMENT_PERCENT;
    let pressure_improved = pressure_delta.unwrap_or(0) > 0;
    if !rss_improved && !pressure_improved {
        reasons.push("no measured memory or pressure improvement".to_owned());
    }
    let verdict = if !reasons.is_empty() {
        "invalid"
    } else if baseline.len() < SINGLE_LEVER_MINIMUM_RUNS
        || candidate.len() < SINGLE_LEVER_MINIMUM_RUNS
    {
        "needMoreRuns"
    } else if p50_delta <= SINGLE_LEVER_MAXIMUM_FRAME_REGRESSION_PERCENT
        && (rss_improved || pressure_improved)
    {
        "candidateFaster"
    } else {
        "noMeasuredDifference"
    };

    json!({
        "verdict": verdict,
        "baselineRuns": baseline.len(),
        "candidateRuns": candidate.len(),
        "p50DeltaPercent": p50_delta,
        "peakRSSDeltaPercent": rss_delta,
        "pressureDelta": pressure_delta,
        "reasons": reasons,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(mode: &str, p50: f64, started: f64, title: &str, build: &str) -> Value {
        json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "mode": mode,
            "profile": if mode == "checkout" { "checkout-default" } else { "16gb" },
            "build": build,
            "titleID": title,
            "startedAt": 1800000000.0 + started,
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
                "cache": {"state": "warm", "bytes": 1, "files": 1, "capturedAt": 1800000000.0},
                "manifest": {"fingerprint": "manifest-test", "build": build, "identity": "cache-test", "mode": "test", "keys": 1, "truncated": false, "recordedAt": 1800000000.0},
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

    fn alternating(baseline: &[f64], candidate: &[f64]) -> Vec<Value> {
        let mut runs = Vec::new();
        for index in 0..baseline.len().max(candidate.len()) {
            if let Some(value) = baseline.get(index) {
                runs.push(run(
                    "checkout",
                    *value,
                    (index * 2) as f64,
                    "gta",
                    "1.0.2.1",
                ));
            }
            if let Some(value) = candidate.get(index) {
                runs.push(run(
                    "optimised",
                    *value,
                    (index * 2 + 1) as f64,
                    "gta",
                    "1.0.2.1",
                ));
            }
        }
        runs
    }

    #[test]
    fn protocol_needs_five_runs_a_side() {
        let mut runs = Vec::new();
        for index in 0..3 {
            runs.push(run(
                "checkout",
                330.0 - index as f64,
                index as f64,
                "",
                "1.0.2.1",
            ));
        }
        for index in 0..3 {
            runs.push(run(
                "optimised",
                290.0 - index as f64,
                100.0 + index as f64,
                "",
                "1.0.2.1",
            ));
        }
        let result = evaluate(&runs, None);
        assert_eq!(result["verdict"], "needMoreRuns");
        assert_eq!(result["baselineRuns"], 3);
        assert_eq!(result["candidateRuns"], 3);
    }

    #[test]
    fn separated_faster_candidate_is_decided() {
        let runs = alternating(
            &[330.0, 332.0, 334.0, 336.0, 338.0],
            &[290.0, 292.0, 294.0, 296.0, 298.0],
        );
        let result = evaluate(&runs, None);
        assert_eq!(result["verdict"], "candidateFaster");
        assert!(result["p50DeltaPercent"].as_f64().unwrap() < 0.0);
        assert!(result["intervalHighPercent"].as_f64().unwrap() < 0.0);
        let low = result["intervalLowPercent"].as_f64().unwrap();
        let high = result["intervalHighPercent"].as_f64().unwrap();
        assert_eq!(
            (low, high),
            bootstrap_interval(
                &[330.0, 332.0, 334.0, 336.0, 338.0],
                &[290.0, 292.0, 294.0, 296.0, 298.0]
            )
        );
    }

    #[test]
    fn overlapping_sides_are_no_measured_difference() {
        let runs = alternating(
            &[330.0, 332.0, 334.0, 336.0, 338.0],
            &[331.0, 333.0, 335.0, 337.0, 339.0],
        );
        assert_eq!(evaluate(&runs, None)["verdict"], "noMeasuredDifference");
    }

    #[test]
    fn five_plus_five_block_is_invalid() {
        let mut runs = Vec::new();
        for index in 0..5 {
            runs.push(run(
                "checkout",
                330.0 + index as f64,
                index as f64,
                "",
                "1.0.2.1",
            ));
        }
        for index in 0..5 {
            runs.push(run(
                "optimised",
                290.0 + index as f64,
                100.0 + index as f64,
                "",
                "1.0.2.1",
            ));
        }
        let result = evaluate(&runs, None);
        assert_eq!(result["verdict"], "invalid");
        assert!(result["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("not alternated")));
    }

    #[test]
    fn draw_mismatch_invalidates_the_comparison() {
        let mut runs = alternating(
            &[330.0, 332.0, 334.0, 336.0, 338.0],
            &[290.0, 292.0, 294.0, 296.0, 298.0],
        );
        for run in runs.iter_mut().filter(|run| run["mode"] == "optimised") {
            run["draws"] = json!(2600);
        }
        let result = evaluate(&runs, None);
        assert_eq!(result["verdict"], "invalid");
        assert!(result["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("draw counts differ")));
    }

    #[test]
    fn low_detail_side_gets_the_wider_draw_tolerance() {
        let mut runs = alternating(
            &[330.0, 332.0, 334.0, 336.0, 338.0],
            &[290.0, 292.0, 294.0, 296.0, 298.0],
        );
        for run in runs.iter_mut().filter(|run| run["mode"] == "optimised") {
            run["mode"] = json!("optimised-lowdetail");
            run["draws"] = json!(3800);
        }
        assert_eq!(evaluate(&runs, None)["verdict"], "candidateFaster");
    }

    #[test]
    fn separated_title_and_build_groups_do_not_pool() {
        let gta = alternating(
            &[330.0, 332.0, 334.0, 336.0, 338.0],
            &[290.0, 292.0, 294.0, 296.0, 298.0],
        );
        let mut other = alternating(&[300.0, 302.0, 304.0, 306.0, 308.0], &[270.0]);
        for run in other.iter_mut() {
            run["titleID"] = json!("other");
            run["startedAt"] = json!(run["startedAt"].as_f64().unwrap() + 1_000.0);
        }
        let mut all = gta.clone();
        all.extend(other);
        let result = evaluate(&all, None);
        assert_eq!(result["verdict"], "needMoreRuns");
        assert_eq!(result["candidateRuns"], 1);
        assert_eq!(result["baselineRuns"], 5);

        let mut mixed = gta.clone();
        mixed.push(run("optimised", 298.0, 200.0, "gta", "1.0.3.0"));
        let result = evaluate(&mixed, None);
        assert_eq!(result["verdict"], "needMoreRuns");
        assert_eq!(result["baselineRuns"], 0);
        assert_eq!(result["candidateRuns"], 1);
    }

    #[test]
    fn pipeline_ahead_candidates_group_by_observed_status() {
        let mut runs = Vec::new();
        for index in 0..5 {
            runs.push(run(
                "checkout",
                330.0 + index as f64,
                index as f64,
                "",
                "1.0.2.1",
            ));
        }
        for index in 0..3 {
            let mut value = run(
                "optimised",
                290.0 + index as f64,
                100.0 + index as f64,
                "",
                "1.0.2.1",
            );
            value["pipelineAheadStatus"] = json!("enabled");
            runs.push(value);
        }
        for index in 0..3 {
            let mut value = run(
                "optimised",
                289.0 + index as f64,
                200.0 + index as f64,
                "",
                "1.0.2.1",
            );
            value["pipelineAheadStatus"] = json!("disabled");
            value["pipelineAheadRequested"] = json!(true);
            runs.push(value);
        }
        let result = evaluate(&runs, None);
        assert_eq!(result["verdict"], "needMoreRuns");
        assert_eq!(result["candidateRuns"], 3);
    }

    #[test]
    fn bootstrap_interval_is_reproducible() {
        let first = bootstrap_interval(&[330.0, 332.0, 334.0], &[290.0, 292.0, 294.0]);
        let second = bootstrap_interval(&[330.0, 332.0, 334.0], &[290.0, 292.0, 294.0]);
        assert_eq!(first, second);
        assert!(first.1 < 0.0);
        assert_eq!(bootstrap_interval(&[], &[1.0]), (0.0, 0.0));
    }

    #[test]
    fn single_lever_accepts_one_memory_win() {
        let context = json!({
            "scene": "gameplay",
            "cacheApplied": true,
            "cache": {"state": "warm", "bytes": 1, "files": 1},
            "manifest": {"fingerprint": "manifest-test", "build": "1", "identity": "cache-test", "mode": "test", "keys": 1, "truncated": false, "recordedAt": 0.0},
            "frameSummary": {"frames": 120, "skippedWarmupFrames": 0}
        });
        let mut baseline = Vec::new();
        let mut candidate = Vec::new();
        for _ in 0..3 {
            baseline.push(json!({
                "id": "00000000-0000-0000-0000-000000000001",
                "mode": "checkout", "profile": "checkout-default", "build": "1", "titleID": "gta",
                "durationSeconds": 600.0, "frames": 120, "p50MS": 100.0, "p95MS": 120.0,
                "maxMS": 200.0, "medianGPUMS": 10.0, "draws": 100, "peakResidentMB": 1000.0,
                "pressureEvents": 2, "cacheIdentity": "cache-test", "context": context
            }));
            candidate.push(json!({
                "id": "00000000-0000-0000-0000-000000000002",
                "mode": "optimised", "profile": "16gb", "build": "1", "titleID": "gta",
                "durationSeconds": 600.0, "frames": 120, "p50MS": 99.0, "p95MS": 119.0,
                "maxMS": 198.0, "medianGPUMS": 10.0, "draws": 100, "lever": "idle-release",
                "leverSwitches": ["VICTORY_IDLE_RELEASE_S=30"], "peakResidentMB": 900.0,
                "pressureEvents": 0, "cacheIdentity": "cache-test", "context": context
            }));
        }
        let result = single_lever_evaluate(&baseline, &candidate);
        assert_eq!(result["verdict"], "candidateFaster");
        assert!(result["peakRSSDeltaPercent"].as_f64().unwrap() > 9.0);
        assert_eq!(result["pressureDelta"], 2);
    }

    #[test]
    fn single_lever_rejects_regression_pressure_and_bad_switches() {
        let context = json!({
            "scene": "gameplay",
            "cacheApplied": true,
            "cache": {"state": "warm", "bytes": 1, "files": 1},
            "manifest": {"fingerprint": "manifest-test", "build": "1", "identity": "cache-test", "mode": "test", "keys": 1, "truncated": false, "recordedAt": 0.0},
            "frameSummary": {"frames": 120, "skippedWarmupFrames": 0}
        });
        let baseline = vec![json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "mode": "checkout", "profile": "checkout-default", "build": "1", "titleID": "gta",
            "durationSeconds": 600.0, "frames": 120, "p50MS": 100.0, "p95MS": 120.0,
            "maxMS": 200.0, "medianGPUMS": 10.0, "draws": 100, "peakResidentMB": 1000.0,
            "pressureEvents": 2, "cacheIdentity": "cache-test", "context": context
        })];
        let mut worse = json!({
            "id": "00000000-0000-0000-0000-000000000002",
            "mode": "optimised", "profile": "16gb", "build": "1", "titleID": "gta",
            "durationSeconds": 600.0, "frames": 120, "p50MS": 99.0, "p95MS": 119.0,
            "maxMS": 198.0, "medianGPUMS": 10.0, "draws": 100, "lever": "idle-release",
            "leverSwitches": ["VICTORY_IDLE_RELEASE_S=30"], "peakResidentMB": 900.0,
            "pressureEvents": 3, "cacheIdentity": "cache-test", "context": context
        });
        let result = single_lever_evaluate(&baseline, &[worse.clone()]);
        assert_eq!(result["verdict"], "invalid");
        assert!(result["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("pressure increased")));
        worse["pressureEvents"] = json!(0);
        worse["leverSwitches"] = json!(["VICTORY_IDLE_RELEASE_S=30", "VICTORY_WRITTEN_CACHE=1"]);
        let result = single_lever_evaluate(&baseline, &[worse.clone()]);
        assert!(result["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason
                .as_str()
                .unwrap()
                .contains("single environment switch")));

        let slower = json!({
            "id": "00000000-0000-0000-0000-000000000003",
            "mode": "optimised", "profile": "16gb", "build": "1", "titleID": "gta",
            "frames": 120, "p50MS": 110.0, "p95MS": 130.0, "maxMS": 210.0,
            "medianGPUMS": 10.0, "draws": 100, "lever": "idle-release",
            "leverSwitches": ["VICTORY_IDLE_RELEASE_S=30"], "peakResidentMB": 900.0,
            "pressureEvents": 0, "cacheIdentity": "cache-test", "context": context
        });
        let mut three = vec![slower.clone(), slower.clone(), slower];
        for run in three.iter_mut() {
            run["durationSeconds"] = json!(600.0);
        }
        let result = single_lever_evaluate(&baseline, &three);
        assert_eq!(result["verdict"], "invalid");
        assert!(result["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("regressed")));
    }
}
