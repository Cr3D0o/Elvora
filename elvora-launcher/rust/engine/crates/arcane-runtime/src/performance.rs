//! Frame-time statistics and evidence-based bottleneck diagnosis.
//!
//! This module does not collect game frames. Callers supply samples from a real presenter, a
//! software bring-up loop, or a five-second report window and retain the [`FrameBasis`] label.
//! A sample is always a finite, positive frame time in milliseconds. Invalid samples are rejected
//! instead of being converted to zero.

use std::fmt;

/// What one sample represents. The label is part of the result and must travel with any report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameBasis {
    /// One presented frame per sample.
    PerFrame,
    /// A runtime's five-second aggregate report window, not one frame.
    ReportWindow5s,
    /// One deterministic software bring-up frame, not a presented game frame.
    SoftwareFrame,
    /// One synthetic offscreen Metal frame from a probe or benchmark.
    SyntheticFrame,
    /// The caller did not identify the sample source.
    Unknown,
}

impl FrameBasis {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PerFrame => "per-frame",
            Self::ReportWindow5s => "report-window-5s",
            Self::SoftwareFrame => "software-frame",
            Self::SyntheticFrame => "synthetic-frame",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for FrameBasis {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A sample was not a finite, positive number of milliseconds, or the series is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameSampleError {
    NonFinite,
    NonPositive,
    Full,
}

impl fmt::Display for FrameSampleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => formatter.write_str("frame sample must be finite"),
            Self::NonPositive => formatter.write_str("frame sample must be greater than zero"),
            Self::Full => formatter.write_str("frame series reached its sample limit"),
        }
    }
}

impl std::error::Error for FrameSampleError {}

/// The hard sample limit for one series. It bounds a long profile at 8 MiB of frame times;
/// at 60 FPS that is more than four hours of samples.
pub const MAX_SAMPLES: usize = 1_000_000;

/// A bounded, labelled frame-time series. The caller decides when to stop collecting.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameTimeSeries {
    basis: FrameBasis,
    samples_ms: Vec<f64>,
}

impl FrameTimeSeries {
    pub fn new(basis: FrameBasis) -> Self {
        Self {
            basis,
            samples_ms: Vec::new(),
        }
    }

    pub fn with_capacity(basis: FrameBasis, capacity: usize) -> Self {
        Self {
            basis,
            samples_ms: Vec::with_capacity(capacity.min(MAX_SAMPLES)),
        }
    }

    pub fn basis(&self) -> FrameBasis {
        self.basis
    }

    pub fn len(&self) -> usize {
        self.samples_ms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples_ms.is_empty()
    }

    pub fn samples(&self) -> &[f64] {
        &self.samples_ms
    }

    /// Add one finite, positive frame time in milliseconds.
    pub fn push(&mut self, frame_ms: f64) -> Result<(), FrameSampleError> {
        if !frame_ms.is_finite() {
            return Err(FrameSampleError::NonFinite);
        }
        if frame_ms <= 0.0 {
            return Err(FrameSampleError::NonPositive);
        }
        if self.samples_ms.len() >= MAX_SAMPLES {
            return Err(FrameSampleError::Full);
        }
        self.samples_ms.push(frame_ms);
        Ok(())
    }

    /// Compute statistics for the current samples. An empty series has no summary.
    pub fn summarize(&self) -> Option<FrameStats> {
        FrameStats::from_samples(&self.samples_ms, self.basis)
    }
}

/// Frame-time and FPS statistics with an explicit measurement basis.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameStats {
    pub basis: FrameBasis,
    pub sample_count: usize,
    pub mean_fps: f64,
    /// 1000 / worst sample. For a report-window basis this is the worst window's estimated FPS,
    /// not a worst presented frame.
    pub minimum_fps: f64,
    pub p50_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub p99_frame_ms: f64,
    /// 1000 / mean of the slowest nearest-rank 1% of samples.
    pub one_percent_low_fps: f64,
    /// 1000 / mean of the slowest nearest-rank 0.1% of samples. `None` below 10,000 samples;
    /// fewer samples would mean a low from only a handful of frames.
    pub point_one_percent_low_fps: Option<f64>,
    pub mean_frame_ms: f64,
    /// Population variance, in milliseconds squared. One sample has variance zero.
    pub variance_ms2: f64,
    pub stddev_ms: f64,
    pub coefficient_of_variation: f64,
    /// A spike is a sample greater than `2 * p50_frame_ms`.
    pub spike_threshold_ms: f64,
    pub spike_count: usize,
    pub spike_percent: f64,
    /// Mean absolute difference between consecutive samples. `None` with fewer than two samples.
    pub pacing_mean_abs_delta_ms: Option<f64>,
    /// Mean absolute delta divided by the mean frame time. Lower is steadier pacing.
    pub pacing_jitter_ratio: Option<f64>,
    /// Human-readable reasons why this result is not a game-FPS claim or is statistically limited.
    pub reliability_notes: Vec<String>,
}

impl FrameStats {
    fn from_samples(samples_ms: &[f64], basis: FrameBasis) -> Option<Self> {
        if samples_ms.is_empty() {
            return None;
        }
        // The series validates on insertion, but this function is also used by callers that build
        // a slice directly. Reject bad values instead of distorting an average with zero.
        if samples_ms
            .iter()
            .any(|sample| !sample.is_finite() || *sample <= 0.0)
        {
            return None;
        }

        let mut sorted = samples_ms.to_vec();
        sorted.sort_by(f64::total_cmp);
        let count = sorted.len();
        let mean_frame_ms = samples_ms.iter().sum::<f64>() / count as f64;
        let worst_frame_ms = sorted[count - 1];
        let variance_ms2 = samples_ms
            .iter()
            .map(|sample| {
                let delta = sample - mean_frame_ms;
                delta * delta
            })
            .sum::<f64>()
            / count as f64;
        let stddev_ms = variance_ms2.sqrt();
        let p50_frame_ms = nearest_rank(&sorted, 0.50);
        let p95_frame_ms = nearest_rank(&sorted, 0.95);
        let p99_frame_ms = nearest_rank(&sorted, 0.99);
        let one_percent_low_fps = low_fps(&sorted, 0.01);
        let point_one_percent_low_fps = if count >= 10_000 {
            Some(low_fps(&sorted, 0.001))
        } else {
            None
        };

        let spike_threshold_ms = p50_frame_ms * 2.0;
        let spike_count = samples_ms
            .iter()
            .filter(|sample| **sample > spike_threshold_ms)
            .count();
        let spike_percent = spike_count as f64 / count as f64 * 100.0;

        let pacing_mean_abs_delta_ms = if count >= 2 {
            Some(
                samples_ms
                    .windows(2)
                    .map(|pair| (pair[1] - pair[0]).abs())
                    .sum::<f64>()
                    / (count - 1) as f64,
            )
        } else {
            None
        };
        let pacing_jitter_ratio = pacing_mean_abs_delta_ms.map(|delta| delta / mean_frame_ms);

        let mut reliability_notes = vec![match basis {
            FrameBasis::PerFrame => "samples are per-frame values".to_owned(),
            FrameBasis::ReportWindow5s => {
                "samples are five-second report-window aggregates, not per-frame values".to_owned()
            }
            FrameBasis::SoftwareFrame => {
                "samples are software bring-up frames, not presented game frames".to_owned()
            }
            FrameBasis::SyntheticFrame => {
                "samples are synthetic offscreen frames, not game frames".to_owned()
            }
            FrameBasis::Unknown => "the sample basis is unknown".to_owned(),
        }];
        if count < 10_000 {
            reliability_notes.push("0.1% low is unavailable below 10,000 samples".to_owned());
        }
        if count < 100 {
            reliability_notes.push(format!(
                "small series: 1% low uses {} sample(s)",
                slow_count(count, 0.01)
            ));
        }

        Some(Self {
            basis,
            sample_count: count,
            mean_fps: 1_000.0 / mean_frame_ms,
            minimum_fps: 1_000.0 / worst_frame_ms,
            p50_frame_ms,
            p95_frame_ms,
            p99_frame_ms,
            one_percent_low_fps,
            point_one_percent_low_fps,
            mean_frame_ms,
            variance_ms2,
            stddev_ms,
            coefficient_of_variation: stddev_ms / mean_frame_ms,
            spike_threshold_ms,
            spike_count,
            spike_percent,
            pacing_mean_abs_delta_ms,
            pacing_jitter_ratio,
            reliability_notes,
        })
    }
}

fn nearest_rank(sorted: &[f64], fraction: f64) -> f64 {
    let rank = ((fraction * sorted.len() as f64).ceil() as usize).saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

fn slow_count(count: usize, fraction: f64) -> usize {
    ((count as f64 * fraction).ceil() as usize).max(1)
}

fn low_fps(sorted: &[f64], fraction: f64) -> f64 {
    let slow = slow_count(sorted.len(), fraction);
    let mean = sorted[sorted.len() - slow..].iter().sum::<f64>() / slow as f64;
    1_000.0 / mean
}

/// Summary of one measured phase (for example CPU submit time or command-buffer GPU execution
/// time) in milliseconds. Values must be finite and non-negative; zero-length phases are valid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhaseStats {
    pub sample_count: usize,
    pub mean_ms: f64,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

impl PhaseStats {
    /// Summarize one phase series. An empty series or any non-finite/negative sample has no
    /// summary, so bad values are never hidden inside an average.
    pub fn from_samples_ms(samples: &[f64]) -> Option<Self> {
        if samples.is_empty()
            || samples
                .iter()
                .any(|sample| !sample.is_finite() || *sample < 0.0)
        {
            return None;
        }
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        let count = sorted.len();
        let mean_ms = samples.iter().sum::<f64>() / count as f64;
        Some(Self {
            sample_count: count,
            mean_ms,
            min_ms: sorted[0],
            p50_ms: nearest_rank(&sorted, 0.50),
            p95_ms: nearest_rank(&sorted, 0.95),
            p99_ms: nearest_rank(&sorted, 0.99),
            max_ms: sorted[count - 1],
        })
    }
}

/// One measured cause or resource observation for a diagnosis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BottleneckInputs {
    pub frame_ms: Option<f64>,
    pub cpu_translate_ms: Option<f64>,
    pub cpu_execute_ms: Option<f64>,
    pub gpu_ms: Option<f64>,
    pub shader_compile_ms: Option<f64>,
    pub memory_pressure: Option<bool>,
    pub sync_wait_ms: Option<f64>,
    pub storage_wait_ms: Option<f64>,
}

/// The measured limitation. `Mixed` means more than one cause passed its evidence threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BottleneckKind {
    CpuTranslation,
    CpuExecution,
    Gpu,
    ShaderCompilation,
    Memory,
    Synchronization,
    Storage,
    Mixed,
    Unknown,
}

impl BottleneckKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CpuTranslation => "cpu-translation-bound",
            Self::CpuExecution => "cpu-execution-bound",
            Self::Gpu => "gpu-bound",
            Self::ShaderCompilation => "shader-compilation-bound",
            Self::Memory => "memory-bound",
            Self::Synchronization => "synchronization-bound",
            Self::Storage => "storage-bound",
            Self::Mixed => "mixed",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for BottleneckKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A diagnosis keeps its evidence and the metrics that were missing. It never invents a phase.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnosis {
    pub kind: BottleneckKind,
    /// A heuristic confidence, not a statistical interval.
    pub confidence: f64,
    pub evidence: Vec<String>,
    pub missing_metrics: Vec<String>,
}

impl BottleneckInputs {
    /// Classify only when a frame time and at least one phase observation exist. The thresholds
    /// are deliberately explicit; a cause below its threshold is not reported as a bottleneck.
    pub fn diagnose(self) -> Diagnosis {
        let missing_metrics = self.missing_metrics();
        let frame_ms = match self.frame_ms {
            Some(value) if value.is_finite() && value > 0.0 => value,
            _ => {
                return Diagnosis {
                    kind: BottleneckKind::Unknown,
                    confidence: 0.0,
                    evidence: vec!["frame_ms is missing or invalid".to_owned()],
                    missing_metrics,
                }
            }
        };

        const CPU_TRANSLATION_SHARE: f64 = 0.40;
        const CPU_EXECUTION_SHARE: f64 = 0.60;
        const GPU_SHARE: f64 = 0.60;
        const SHADER_SHARE: f64 = 0.20;
        const SYNC_SHARE: f64 = 0.50;
        const STORAGE_SHARE: f64 = 0.50;

        let mut causes: Vec<(BottleneckKind, f64, String)> = Vec::new();
        let mut observed = false;
        let mut consider =
            |kind: BottleneckKind,
             value: Option<f64>,
             threshold: f64,
             label: &str,
             causes: &mut Vec<(BottleneckKind, f64, String)>| {
                let Some(value) = value else {
                    return;
                };
                observed = true;
                if !value.is_finite() || value < 0.0 {
                    return;
                }
                let share = value / frame_ms;
                if share >= threshold {
                    causes.push((
                        kind,
                        share,
                        format!(
                            "{label} {value:.3} ms is {:.1}% of the {frame_ms:.3} ms frame",
                            share * 100.0
                        ),
                    ));
                }
            };
        consider(
            BottleneckKind::CpuTranslation,
            self.cpu_translate_ms,
            CPU_TRANSLATION_SHARE,
            "CPU translation",
            &mut causes,
        );
        consider(
            BottleneckKind::CpuExecution,
            self.cpu_execute_ms,
            CPU_EXECUTION_SHARE,
            "CPU execution",
            &mut causes,
        );
        consider(
            BottleneckKind::Gpu,
            self.gpu_ms,
            GPU_SHARE,
            "GPU execution",
            &mut causes,
        );
        consider(
            BottleneckKind::ShaderCompilation,
            self.shader_compile_ms,
            SHADER_SHARE,
            "shader compilation",
            &mut causes,
        );
        consider(
            BottleneckKind::Synchronization,
            self.sync_wait_ms,
            SYNC_SHARE,
            "CPU/GPU synchronization wait",
            &mut causes,
        );
        consider(
            BottleneckKind::Storage,
            self.storage_wait_ms,
            STORAGE_SHARE,
            "storage wait",
            &mut causes,
        );
        if let Some(true) = self.memory_pressure {
            observed = true;
            causes.push((
                BottleneckKind::Memory,
                1.0,
                "memory pressure is reported".to_owned(),
            ));
        }

        if !observed {
            return Diagnosis {
                kind: BottleneckKind::Unknown,
                confidence: 0.0,
                evidence: vec![
                    "no CPU, GPU, shader, memory, synchronization or storage metric was supplied"
                        .to_owned(),
                ],
                missing_metrics,
            };
        }

        causes.sort_by(|left, right| right.1.total_cmp(&left.1));
        match causes.as_slice() {
            [] => Diagnosis {
                kind: BottleneckKind::Unknown,
                confidence: 0.1,
                evidence: vec![
                    "measured phase shares are below the classification thresholds".to_owned(),
                ],
                missing_metrics,
            },
            [(kind, share, evidence)] => Diagnosis {
                kind: *kind,
                confidence: share.clamp(0.5, 0.99),
                evidence: vec![evidence.clone()],
                missing_metrics,
            },
            multiple => Diagnosis {
                kind: BottleneckKind::Mixed,
                confidence: 0.5,
                evidence: multiple
                    .iter()
                    .map(|(_, _, evidence)| evidence.clone())
                    .collect(),
                missing_metrics,
            },
        }
    }

    fn missing_metrics(&self) -> Vec<String> {
        let mut missing = Vec::new();
        if self.frame_ms.is_none() {
            missing.push("frame_ms".to_owned());
        }
        if self.cpu_translate_ms.is_none() {
            missing.push("cpu_translate_ms".to_owned());
        }
        if self.cpu_execute_ms.is_none() {
            missing.push("cpu_execute_ms".to_owned());
        }
        if self.gpu_ms.is_none() {
            missing.push("gpu_ms".to_owned());
        }
        if self.shader_compile_ms.is_none() {
            missing.push("shader_compile_ms".to_owned());
        }
        if self.memory_pressure.is_none() {
            missing.push("memory_pressure".to_owned());
        }
        if self.sync_wait_ms.is_none() {
            missing.push("sync_wait_ms".to_owned());
        }
        if self.storage_wait_ms.is_none() {
            missing.push("storage_wait_ms".to_owned());
        }
        missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(values: &[f64]) -> FrameTimeSeries {
        let mut series = FrameTimeSeries::new(FrameBasis::PerFrame);
        for value in values {
            series.push(*value).expect("valid sample");
        }
        series
    }

    #[test]
    fn rejects_non_finite_and_non_positive_samples() {
        let mut series = FrameTimeSeries::new(FrameBasis::PerFrame);
        assert_eq!(series.push(f64::NAN), Err(FrameSampleError::NonFinite));
        assert_eq!(series.push(f64::INFINITY), Err(FrameSampleError::NonFinite));
        assert_eq!(series.push(0.0), Err(FrameSampleError::NonPositive));
        assert_eq!(series.push(-1.0), Err(FrameSampleError::NonPositive));
        assert!(series.is_empty());
    }

    #[test]
    fn frame_series_has_a_hard_limit() {
        let mut series = FrameTimeSeries::with_capacity(FrameBasis::PerFrame, MAX_SAMPLES);
        for _ in 0..MAX_SAMPLES {
            series.push(16.0).expect("sample below limit");
        }
        assert_eq!(series.len(), MAX_SAMPLES);
        assert_eq!(series.push(16.0), Err(FrameSampleError::Full));
    }

    #[test]
    fn empty_and_single_sample_series_are_explicit() {
        assert!(FrameTimeSeries::new(FrameBasis::Unknown)
            .summarize()
            .is_none());
        let stats = series(&[16.0]).summarize().expect("one sample");
        assert_eq!(stats.sample_count, 1);
        assert_eq!(stats.mean_fps, 62.5);
        assert_eq!(stats.minimum_fps, 62.5);
        assert_eq!(stats.pacing_mean_abs_delta_ms, None);
        assert_eq!(stats.point_one_percent_low_fps, None);
        assert!(stats
            .reliability_notes
            .iter()
            .any(|note| note.contains("0.1%")));
    }

    #[test]
    fn percentiles_and_lows_use_nearest_rank_slow_samples() {
        let stats = series(&[10.0, 20.0, 30.0, 40.0, 50.0])
            .summarize()
            .expect("stats");
        // ceil(0.50 * 5) - 1 = 2; ceil(0.95 * 5) - 1 = 4.
        assert_eq!(stats.p50_frame_ms, 30.0);
        assert_eq!(stats.p95_frame_ms, 50.0);
        assert_eq!(stats.p99_frame_ms, 50.0);
        // ceil(0.01 * 5) = 1 slow sample.
        assert_eq!(stats.one_percent_low_fps, 20.0);
        assert_eq!(stats.point_one_percent_low_fps, None);
    }

    #[test]
    fn point_one_percent_low_requires_ten_thousand_samples() {
        let values: Vec<f64> = (1..=9_999).map(|value| value as f64).collect();
        let stats = series(&values).summarize().expect("9999 samples");
        assert_eq!(stats.point_one_percent_low_fps, None);
        assert!(stats
            .reliability_notes
            .iter()
            .any(|note| note.contains("10,000")));
        let values: Vec<f64> = (1..=10_000).map(|value| value as f64).collect();
        let stats = series(&values).summarize().expect("10000 samples");
        assert!(stats.point_one_percent_low_fps.is_some());
        assert_eq!(stats.sample_count, 10_000);
    }

    #[test]
    fn variance_spikes_and_pacing_are_defined() {
        let stats = series(&[16.0, 16.0, 16.0, 64.0])
            .summarize()
            .expect("stats");
        assert!(stats.variance_ms2 > 0.0);
        assert!(stats.stddev_ms > 0.0);
        assert_eq!(stats.spike_threshold_ms, 32.0);
        assert_eq!(stats.spike_count, 1);
        assert_eq!(stats.spike_percent, 25.0);
        assert_eq!(stats.pacing_mean_abs_delta_ms, Some(16.0));
        assert_eq!(stats.pacing_jitter_ratio, Some(16.0 / 28.0));
        assert!(stats.coefficient_of_variation > 0.0);
    }

    #[test]
    fn report_windows_and_software_frames_keep_their_labels() {
        let window = series(&[16.0, 20.0]).summarize().expect("window stats");
        assert_eq!(window.basis, FrameBasis::PerFrame);
        let software = FrameTimeSeries::new(FrameBasis::SoftwareFrame);
        assert_eq!(software.basis().as_str(), "software-frame");
        assert_eq!(FrameBasis::ReportWindow5s.as_str(), "report-window-5s");
        assert_eq!(FrameBasis::SyntheticFrame.as_str(), "synthetic-frame");
    }

    #[test]
    fn long_series_stays_bounded_and_has_a_point_one_low() {
        let values: Vec<f64> = (0..100_000)
            .map(|index| 16.0 + (index % 7) as f64 * 0.1)
            .collect();
        let stats = series(&values).summarize().expect("long stats");
        assert_eq!(stats.sample_count, 100_000);
        assert!(stats.point_one_percent_low_fps.is_some());
        assert!(stats.one_percent_low_fps > 0.0);
        assert!(stats.pacing_mean_abs_delta_ms.is_some());
    }

    #[test]
    fn classifies_each_measured_cause() {
        let cases = [
            (
                BottleneckInputs {
                    frame_ms: Some(10.0),
                    cpu_translate_ms: Some(5.0),
                    ..BottleneckInputs::default()
                },
                BottleneckKind::CpuTranslation,
            ),
            (
                BottleneckInputs {
                    frame_ms: Some(10.0),
                    cpu_execute_ms: Some(7.0),
                    ..BottleneckInputs::default()
                },
                BottleneckKind::CpuExecution,
            ),
            (
                BottleneckInputs {
                    frame_ms: Some(10.0),
                    gpu_ms: Some(7.0),
                    ..BottleneckInputs::default()
                },
                BottleneckKind::Gpu,
            ),
            (
                BottleneckInputs {
                    frame_ms: Some(10.0),
                    shader_compile_ms: Some(3.0),
                    ..BottleneckInputs::default()
                },
                BottleneckKind::ShaderCompilation,
            ),
            (
                BottleneckInputs {
                    frame_ms: Some(10.0),
                    sync_wait_ms: Some(6.0),
                    ..BottleneckInputs::default()
                },
                BottleneckKind::Synchronization,
            ),
            (
                BottleneckInputs {
                    frame_ms: Some(10.0),
                    storage_wait_ms: Some(6.0),
                    ..BottleneckInputs::default()
                },
                BottleneckKind::Storage,
            ),
            (
                BottleneckInputs {
                    frame_ms: Some(10.0),
                    memory_pressure: Some(true),
                    ..BottleneckInputs::default()
                },
                BottleneckKind::Memory,
            ),
        ];
        for (inputs, expected) in cases {
            assert_eq!(inputs.diagnose().kind, expected);
        }
    }

    #[test]
    fn competing_causes_are_mixed_and_missing_evidence_is_unknown() {
        let mixed = BottleneckInputs {
            frame_ms: Some(10.0),
            cpu_execute_ms: Some(7.0),
            gpu_ms: Some(7.0),
            ..BottleneckInputs::default()
        }
        .diagnose();
        assert_eq!(mixed.kind, BottleneckKind::Mixed);
        assert_eq!(mixed.evidence.len(), 2);

        let unknown = BottleneckInputs {
            frame_ms: Some(10.0),
            cpu_translate_ms: Some(1.0),
            ..BottleneckInputs::default()
        }
        .diagnose();
        assert_eq!(unknown.kind, BottleneckKind::Unknown);
        assert!(unknown
            .missing_metrics
            .iter()
            .any(|metric| metric == "gpu_ms"));

        let no_frame = BottleneckInputs {
            gpu_ms: Some(7.0),
            ..BottleneckInputs::default()
        }
        .diagnose();
        assert_eq!(no_frame.kind, BottleneckKind::Unknown);
        assert!(no_frame.evidence[0].contains("frame_ms"));
    }

    #[test]
    fn non_finite_or_negative_phase_values_are_not_evidence() {
        let diagnosis = BottleneckInputs {
            frame_ms: Some(10.0),
            gpu_ms: Some(f64::NAN),
            cpu_execute_ms: Some(-1.0),
            ..BottleneckInputs::default()
        }
        .diagnose();
        assert_eq!(diagnosis.kind, BottleneckKind::Unknown);
        assert!(diagnosis.confidence <= 0.1);
    }

    #[test]
    fn phase_stats_cover_empty_invalid_and_single_samples() {
        assert_eq!(PhaseStats::from_samples_ms(&[]), None);
        assert_eq!(PhaseStats::from_samples_ms(&[f64::NAN]), None);
        assert_eq!(PhaseStats::from_samples_ms(&[f64::INFINITY]), None);
        assert_eq!(PhaseStats::from_samples_ms(&[-0.1]), None);
        let single = PhaseStats::from_samples_ms(&[0.0]).expect("zero is a valid phase");
        assert_eq!(single.sample_count, 1);
        assert_eq!(single.mean_ms, 0.0);
        assert_eq!(single.p50_ms, 0.0);
        assert_eq!(single.max_ms, 0.0);
        let stats = PhaseStats::from_samples_ms(&[10.0, 20.0, 30.0, 40.0, 50.0]).expect("stats");
        assert_eq!(stats.mean_ms, 30.0);
        assert_eq!(stats.min_ms, 10.0);
        assert_eq!(stats.p50_ms, 30.0);
        assert_eq!(stats.p95_ms, 50.0);
        assert_eq!(stats.p99_ms, 50.0);
        assert_eq!(stats.max_ms, 50.0);
    }
}
