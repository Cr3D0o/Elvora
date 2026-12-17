//! VORTEX tuning, render-scale governor, GPU budget ladder and warm policy.
//!
//! The Swift model keeps the persisted values and the UI text. Every decision that can change a
//! future launch or a warm process lives here so one implementation owns the thresholds.

use crate::ab::median_lower;
use crate::launch::scale_text;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const GPU_BUDGET_FLOOR: i64 = 2_560;
pub const GPU_BUDGET_RUNGS: [i64; 3] = [2_560, 3_072, 4_096];
pub const RESOLUTION_FLOOR: f64 = 0.5;
pub const RESOLUTION_DEFAULT: f64 = 2.0 / 3.0;
pub const GOVERNOR_MINIMUM_WINDOW_FRAMES: usize = 30;
pub const GOVERNOR_TARGET_FRAME_MS: f64 = 1_000.0 / 30.0;
pub const GOVERNOR_GPU_SHARE_THRESHOLD: f64 = 0.60;
pub const MINIMUM_GAIN: f64 = 0.05;
pub const WARM_FIRST_PASS_KEY_LIMIT: i64 = 2_000;
pub const WARM_MINIMUM_KEYS: i64 = 200;
pub const WARM_MAXIMUM_WORKERS: i64 = 2;
pub const WARM_WORKERS_AFTER_PRESSURE: i64 = 1;
pub const WARM_MAXIMUM_RESIDENT_MB: i64 = 4_096;
pub const WARM_MAXIMUM_BUDGET_MB: i64 = 8_192;
pub const MEMORY_PRESSURE_EVENT_LEVEL: i64 = 2;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyState {
    #[serde(default, rename = "gpuBudgetMB")]
    pub gpu_budget_mb: Option<i64>,
    #[serde(default)]
    pub render_scale: Option<f64>,
    #[serde(default)]
    pub render_scale_reference_p50: Option<f64>,
    #[serde(default)]
    pub resolution_locked: bool,
    #[serde(default)]
    pub clean_runs: i64,
    #[serde(default)]
    pub pressure_events: i64,
    #[serde(default)]
    pub ram_low: Option<f64>,
    #[serde(default)]
    pub ram_free: Option<f64>,
    #[serde(default)]
    pub ceiling_probe: bool,
    #[serde(default)]
    pub resolution_governor_enabled: bool,
    #[serde(default)]
    pub ladder_enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SampleInput {
    #[serde(rename = "frameTimeMS")]
    pub frame_time_ms: f64,
    #[serde(rename = "gpuMS")]
    pub gpu_ms: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GovernorRequest {
    #[serde(default)]
    pub samples: Vec<SampleInput>,
    #[serde(default)]
    pub current_scale: Option<f64>,
    #[serde(default)]
    pub resolution_locked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResolutionDecision {
    Hold(String),
    Lower(f64, String),
    Locked(String),
}

fn governor_decision(
    samples: &[SampleInput],
    current_scale: Option<f64>,
    resolution_locked: bool,
) -> ResolutionDecision {
    if resolution_locked {
        return ResolutionDecision::Locked(
            "a lowered render scale did not improve the measured frame time on this Mac".to_owned(),
        );
    }
    let measured: Vec<&SampleInput> = samples
        .iter()
        .filter(|sample| sample.frame_time_ms > 0.0)
        .collect();
    if measured.len() < GOVERNOR_MINIMUM_WINDOW_FRAMES {
        return ResolutionDecision::Hold(format!(
            "fewer than {GOVERNOR_MINIMUM_WINDOW_FRAMES} measured frames"
        ));
    }
    let median_frame = median_lower(
        &measured
            .iter()
            .map(|sample| sample.frame_time_ms)
            .collect::<Vec<_>>(),
    );
    if median_frame <= GOVERNOR_TARGET_FRAME_MS {
        return ResolutionDecision::Hold(format!(
            "the median is {median_frame:.1} ms, at or above 30 fps"
        ));
    }
    let median_gpu = median_lower(
        &measured
            .iter()
            .map(|sample| sample.gpu_ms)
            .collect::<Vec<_>>(),
    );
    let gpu_share = if median_frame > 0.0 {
        median_gpu / median_frame
    } else {
        0.0
    };
    if gpu_share < GOVERNOR_GPU_SHARE_THRESHOLD {
        return ResolutionDecision::Hold(format!(
            "only {:.0}% of the frame is GPU work, so fewer pixels cannot help",
            gpu_share * 100.0
        ));
    }
    let current = current_scale.unwrap_or(RESOLUTION_DEFAULT);
    if current <= RESOLUTION_FLOOR {
        return ResolutionDecision::Hold(format!(
            "the render scale is already at its {} floor",
            scale_text(RESOLUTION_FLOOR)
        ));
    }
    ResolutionDecision::Lower(
        RESOLUTION_FLOOR,
        format!(
            "the frame is GPU-bound ({:.0}% GPU) and its median is {median_frame:.1} ms",
            gpu_share * 100.0
        ),
    )
}

pub fn governor_value(request: &GovernorRequest) -> Value {
    match governor_decision(
        &request.samples,
        request.current_scale,
        request.resolution_locked,
    ) {
        ResolutionDecision::Hold(reason) => json!({"kind": "hold", "reason": reason}),
        ResolutionDecision::Lower(scale, reason) => {
            json!({"kind": "lower", "scale": scale, "reason": reason})
        }
        ResolutionDecision::Locked(reason) => json!({"kind": "locked", "reason": reason}),
    }
}

pub fn advance_budget(current: i64) -> i64 {
    match GPU_BUDGET_RUNGS.iter().position(|rung| *rung == current) {
        Some(index) if index + 1 < GPU_BUDGET_RUNGS.len() => GPU_BUDGET_RUNGS[index + 1],
        _ => current,
    }
}

pub fn regress_budget(current: Option<i64>) -> Option<i64> {
    let current = current?;
    if let Some(index) = GPU_BUDGET_RUNGS.iter().position(|rung| *rung == current) {
        return Some(if index > 0 {
            GPU_BUDGET_RUNGS[index - 1]
        } else {
            current
        });
    }
    Some(
        GPU_BUDGET_RUNGS
            .iter()
            .rev()
            .find(|rung| **rung < current)
            .copied()
            .unwrap_or(GPU_BUDGET_FLOOR),
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LadderRequest {
    #[serde(default)]
    pub current: Option<i64>,
    pub operation: String,
}

pub fn ladder_value(request: &LadderRequest) -> Result<Value, String> {
    let budget = match request.operation.as_str() {
        "advance" => request.current.map(advance_budget),
        "regress" => regress_budget(request.current),
        other => return Err(format!("unknown GPU budget ladder operation: {other}")),
    };
    Ok(json!({"budget": budget}))
}

pub fn settle_resolution_state(state: &mut PolicyState, p50_ms: f64) {
    let Some(reference) = state.render_scale_reference_p50 else {
        return;
    };
    if reference <= 0.0 || p50_ms <= 0.0 {
        return;
    }
    let gain = (reference - p50_ms) / reference;
    if gain < MINIMUM_GAIN {
        state.render_scale = None;
        state.render_scale_reference_p50 = None;
        state.resolution_locked = true;
    } else {
        state.render_scale_reference_p50 = None;
    }
}

pub fn record_pressure_state(state: &mut PolicyState) {
    state.pressure_events += 1;
    state.ram_low = Some(0.20);
    state.ram_free = Some(0.26);
    if state.pressure_events == 2 {
        if let Some(budget) = state.gpu_budget_mb {
            if budget > GPU_BUDGET_FLOOR {
                state.gpu_budget_mb = Some(
                    GPU_BUDGET_FLOOR.max(regress_budget(Some(budget)).unwrap_or(GPU_BUDGET_FLOOR)),
                );
            }
        }
    }
}

pub fn record_run_state(
    state: &mut PolicyState,
    clean: bool,
    out_of_memory: bool,
    stopped_queue: bool,
    ladder_enabled: bool,
) {
    if clean {
        state.clean_runs += 1;
        if ladder_enabled && state.clean_runs >= 2 {
            state.gpu_budget_mb = Some(advance_budget(
                state.gpu_budget_mb.unwrap_or(GPU_BUDGET_FLOOR),
            ));
            state.clean_runs = 0;
        }
    } else {
        state.clean_runs = 0;
        if ladder_enabled && (out_of_memory || stopped_queue) {
            state.gpu_budget_mb =
                regress_budget(Some(state.gpu_budget_mb.unwrap_or(GPU_BUDGET_FLOOR)));
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateRequest {
    #[serde(default)]
    pub state: PolicyState,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordRunRequest {
    #[serde(default)]
    pub state: PolicyState,
    #[serde(default)]
    pub clean: bool,
    #[serde(default)]
    pub out_of_memory: bool,
    #[serde(default)]
    pub stopped_queue: bool,
    #[serde(default)]
    pub ladder_enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettleResolutionRequest {
    #[serde(default)]
    pub state: PolicyState,
    #[serde(default, rename = "p50MS")]
    pub p50_ms: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordReportRequest {
    #[serde(default)]
    pub state: PolicyState,
    #[serde(default)]
    pub has_run: bool,
    #[serde(default)]
    pub run_frames: i64,
    #[serde(default, rename = "runP50MS")]
    pub run_p50_ms: f64,
    #[serde(default)]
    pub samples: Vec<SampleInput>,
    #[serde(default)]
    pub optimised: bool,
    #[serde(default)]
    pub was_ceiling_probe: bool,
    #[serde(default)]
    pub planned_budget: i64,
    #[serde(default)]
    pub ladder_requested: bool,
    #[serde(default)]
    pub signals_clean: bool,
    #[serde(default)]
    pub out_of_memory: bool,
    #[serde(default)]
    pub stopped_queue: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordReportResponse {
    pub state: PolicyState,
    pub recorded_run: bool,
}

pub fn record_report(request: &RecordReportRequest) -> RecordReportResponse {
    let mut state = request.state.clone();
    let mut recorded_run = false;
    if request.has_run && request.signals_clean && !request.was_ceiling_probe {
        recorded_run = true;
        if request.optimised && state.resolution_governor_enabled && request.run_frames >= 120 {
            settle_resolution_state(&mut state, request.run_p50_ms);
            if state.render_scale.is_none() && !state.resolution_locked {
                let measured: Vec<SampleInput> = request.samples.iter().skip(60).cloned().collect();
                if let ResolutionDecision::Lower(scale, _) =
                    governor_decision(&measured, None, state.resolution_locked)
                {
                    state.render_scale = Some(scale);
                    state.render_scale_reference_p50 = Some(request.run_p50_ms);
                }
            }
        }
    }
    if request.was_ceiling_probe {
        state.ceiling_probe = false;
    }
    if request.optimised && !request.was_ceiling_probe {
        let ladder_enabled = state.ladder_enabled || request.ladder_requested;
        if ladder_enabled && state.gpu_budget_mb.is_none() && request.planned_budget > 0 {
            state.gpu_budget_mb = Some(request.planned_budget);
        }
        record_run_state(
            &mut state,
            request.signals_clean,
            request.out_of_memory,
            request.stopped_queue,
            ladder_enabled,
        );
    }
    RecordReportResponse {
        state,
        recorded_run,
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmLimitRequest {
    pub key_count: i64,
}

pub fn warm_limit(key_count: i64) -> i64 {
    key_count.min(WARM_FIRST_PASS_KEY_LIMIT)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmWorkersRequest {
    #[serde(default)]
    pub memory_pressure: bool,
    #[serde(default, rename = "pressureLevel")]
    pub pressure_level: Option<i64>,
}

pub fn warm_workers(request: &WarmWorkersRequest) -> i64 {
    let pressured = request
        .pressure_level
        .map(|level| level >= MEMORY_PRESSURE_EVENT_LEVEL)
        .unwrap_or(request.memory_pressure);
    if pressured {
        WARM_WORKERS_AFTER_PRESSURE
    } else {
        WARM_MAXIMUM_WORKERS
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmMemoryLimitRequest {
    pub requested: i64,
    #[serde(default)]
    pub physical_memory_bytes: u64,
}

pub fn warm_memory_limit(request: &WarmMemoryLimitRequest) -> i64 {
    let physical_mb = (request.physical_memory_bytes / 1_048_576) as i64;
    let half = 512.max(physical_mb / 2);
    request
        .requested
        .max(512)
        .min(WARM_MAXIMUM_BUDGET_MB.min(half))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmValidateRequest {
    pub key_count: i64,
}

pub fn warm_validate_selection(request: &WarmValidateRequest) -> Value {
    if request.key_count <= 0 {
        json!({"valid": false, "error": "empty", "count": request.key_count})
    } else if request.key_count < WARM_MINIMUM_KEYS {
        json!({"valid": false, "error": "tooFewKeys", "count": request.key_count})
    } else {
        json!({"valid": true, "count": request.key_count})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(frame: f64, gpu: f64) -> SampleInput {
        SampleInput {
            frame_time_ms: frame,
            gpu_ms: gpu,
        }
    }

    #[test]
    fn governor_matches_its_hold_lower_and_lock_cases() {
        let slow_gpu = vec![sample(100.0, 70.0); 60];
        assert_eq!(
            governor_decision(&slow_gpu, None, false),
            ResolutionDecision::Lower(
                0.5,
                "the frame is GPU-bound (70% GPU) and its median is 100.0 ms".to_owned()
            )
        );
        let fast = vec![sample(30.0, 25.0); 60];
        assert!(matches!(
            governor_decision(&fast, None, false),
            ResolutionDecision::Hold(ref reason) if reason.contains("30.0 ms")
        ));
        let cpu = vec![sample(100.0, 40.0); 60];
        assert!(matches!(
            governor_decision(&cpu, None, false),
            ResolutionDecision::Hold(ref reason) if reason.contains("only 40%")
        ));
        assert!(matches!(
            governor_decision(&slow_gpu, Some(0.5), false),
            ResolutionDecision::Hold(ref reason) if reason.contains("floor")
        ));
        assert!(matches!(
            governor_decision(&slow_gpu, None, true),
            ResolutionDecision::Locked(_)
        ));
    }

    #[test]
    fn ladder_advances_and_regresses_with_floor_snap() {
        assert_eq!(advance_budget(2_560), 3_072);
        assert_eq!(advance_budget(3_072), 4_096);
        assert_eq!(advance_budget(4_096), 4_096);
        assert_eq!(regress_budget(Some(4_096)), Some(3_072));
        assert_eq!(regress_budget(Some(3_584)), Some(3_072));
        assert_eq!(regress_budget(Some(2_560)), Some(2_560));
        assert_eq!(regress_budget(None), None);
    }

    #[test]
    fn pressure_and_run_transitions_follow_the_protocol() {
        let mut state = PolicyState {
            gpu_budget_mb: Some(3_072),
            ..PolicyState::default()
        };
        record_pressure_state(&mut state);
        assert_eq!(state.pressure_events, 1);
        assert_eq!(state.ram_low, Some(0.20));
        assert_eq!(state.ram_free, Some(0.26));
        assert_eq!(state.gpu_budget_mb, Some(3_072));
        record_pressure_state(&mut state);
        assert_eq!(state.gpu_budget_mb, Some(2_560));

        let mut run = PolicyState::default();
        record_run_state(&mut run, true, false, false, true);
        assert_eq!(run.clean_runs, 1);
        record_run_state(&mut run, true, false, false, true);
        assert_eq!(run.gpu_budget_mb, Some(3_072));
        assert_eq!(run.clean_runs, 0);
        record_run_state(&mut run, false, true, false, true);
        assert_eq!(run.clean_runs, 0);
        assert_eq!(run.gpu_budget_mb, Some(2_560));
        record_run_state(&mut run, false, true, false, false);
        assert_eq!(run.gpu_budget_mb, Some(2_560));
    }

    #[test]
    fn settle_resolution_locks_on_a_small_gain_and_clears_after_a_gain() {
        let mut failed = PolicyState {
            render_scale: Some(0.5),
            render_scale_reference_p50: Some(100.0),
            ..PolicyState::default()
        };
        settle_resolution_state(&mut failed, 98.0);
        assert_eq!(failed.render_scale, None);
        assert_eq!(failed.render_scale_reference_p50, None);
        assert!(failed.resolution_locked);

        let mut kept = PolicyState {
            render_scale: Some(0.5),
            render_scale_reference_p50: Some(100.0),
            ..PolicyState::default()
        };
        settle_resolution_state(&mut kept, 90.0);
        assert_eq!(kept.render_scale, Some(0.5));
        assert!(!kept.resolution_locked);
        assert_eq!(kept.render_scale_reference_p50, None);
    }

    #[test]
    fn warm_policy_bounds_workers_and_memory() {
        assert_eq!(warm_limit(2_500), 2_000);
        assert_eq!(warm_limit(961), 961);
        assert_eq!(
            warm_workers(&WarmWorkersRequest {
                memory_pressure: true,
                pressure_level: None
            }),
            1
        );
        assert_eq!(
            warm_workers(&WarmWorkersRequest {
                memory_pressure: false,
                pressure_level: Some(2)
            }),
            1
        );
        assert_eq!(warm_workers(&WarmWorkersRequest::default()), 2);
        assert_eq!(
            warm_memory_limit(&WarmMemoryLimitRequest {
                requested: 8_192,
                physical_memory_bytes: 8 << 30
            }),
            4_096
        );
        assert_eq!(
            warm_memory_limit(&WarmMemoryLimitRequest {
                requested: 512,
                physical_memory_bytes: 8 << 30
            }),
            512
        );
    }
}
