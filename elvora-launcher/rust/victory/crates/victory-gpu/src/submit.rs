//! Adaptive GPU command submission sizing (Part 7).
//!
//! The host runs a submission as one or more `ExecuteCommandLists` calls on
//! one queue and one fence `Signal` after the last. D3DMetal (Metal 4) makes
//! a commit of each call, and the wired memory a commit needs grows with
//! what it holds. This module sizes those calls from Part 6's memory-pressure
//! policy, the commands and resource references each run holds, and an
//! explicitly estimated payload. The estimate is never reported as measured
//! Metal wired memory.
//!
//! Cuts stay at run boundaries, or between a run's prelude list and its own
//! list when that run alone exceeds the limits, so command order, barriers,
//! ownership and the single fence signal are unchanged. A single closed host
//! list is atomic at this stage and cannot be split here; oversized title
//! lists are split earlier at recording time into multiple closed host
//! segments, each of which appears as a run. Every submitted list counts:
//! a run's size includes its own commands and references plus those of its
//! optional prelude list, and the card-steps and card compare check lists
//! are runs of their own.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::mem::{self, Pressure};

/// Estimated bytes of Metal command preparation per recorded command. This
/// is a sizing estimate, not a measured Metal descriptor size.
pub(crate) const COMMAND_BYTES_ESTIMATE: u64 = 64;
/// Estimated bytes per resource reference held by a run's deferred work.
pub(crate) const REF_BYTES_ESTIMATE: u64 = 16;
/// One kibibyte (diagnostics display).
const KIB: u64 = 1024;

/// The submission limits are Part 6's policy type ([`mem::Submission`]):
/// one definition of the per-call runs, lists, commands, references and
/// estimated payload limits. A zero field means no limit for that field.
pub(crate) use crate::mem::Submission as Limits;

/// What one run contributes to a submission call ([`Host::submit`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunSize {
    pub(crate) lists: u64,
    pub(crate) commands: u64,
    pub(crate) refs: u64,
    /// Estimated payload bytes: commands and resource references only, not
    /// measured Metal wired memory.
    pub(crate) payload: u64,
    /// Commands and references of the run's own prelude list, included in
    /// `commands` and `refs`; they let a two-list run split into separate
    /// prelude and own-list sizes.
    pub(crate) prelude_commands: u64,
    pub(crate) prelude_refs: u64,
    /// Lists, commands and references executed ahead of the runs (the card
    /// sync list) folded into this size by `Host::submit`. They count in
    /// the limits and payload, but not in `lists`, so a two-list prelude
    /// split stays a prelude split.
    pub(crate) before_lists: u64,
    pub(crate) before_commands: u64,
    pub(crate) before_refs: u64,
}

impl RunSize {
    pub(crate) fn new(lists: usize, commands: u64, refs: u64) -> Self {
        Self {
            lists: lists as u64,
            commands,
            refs,
            payload: commands
                .saturating_mul(COMMAND_BYTES_ESTIMATE)
                .saturating_add(refs.saturating_mul(REF_BYTES_ESTIMATE)),
            prelude_commands: 0,
            prelude_refs: 0,
            before_lists: 0,
            before_commands: 0,
            before_refs: 0,
        }
    }

    /// A two-list run (prelude and own list) with each list's counts.
    pub(crate) fn with_prelude(
        prelude_commands: u64,
        prelude_refs: u64,
        commands: u64,
        refs: u64,
    ) -> Self {
        let mut size = Self::new(2, commands.saturating_add(prelude_commands), refs.saturating_add(prelude_refs));
        size.prelude_commands = prelude_commands;
        size.prelude_refs = prelude_refs;
        size
    }

    /// Folds lists executed ahead of the run (the card sync list) into
    /// this size's limit accounting and estimated payload.
    pub(crate) fn add_before(&mut self, lists: u64, commands: u64, refs: u64) {
        self.before_lists = self.before_lists.saturating_add(lists);
        self.before_commands = self.before_commands.saturating_add(commands);
        self.before_refs = self.before_refs.saturating_add(refs);
        self.payload = self
            .payload
            .saturating_add(commands.saturating_mul(COMMAND_BYTES_ESTIMATE))
            .saturating_add(refs.saturating_mul(REF_BYTES_ESTIMATE));
    }

    pub(crate) fn add(self, other: Self) -> Self {
        let lists = self.lists.saturating_add(self.before_lists);
        let commands = self.commands.saturating_add(self.before_commands);
        let refs = self.refs.saturating_add(self.before_refs);
        Self {
            lists: lists
                .saturating_add(other.lists)
                .saturating_add(other.before_lists),
            commands: commands
                .saturating_add(other.commands)
                .saturating_add(other.before_commands),
            refs: refs
                .saturating_add(other.refs)
                .saturating_add(other.before_refs),
            payload: self.payload.saturating_add(other.payload),
            prelude_commands: self.prelude_commands.saturating_add(other.prelude_commands),
            prelude_refs: self.prelude_refs.saturating_add(other.prelude_refs),
            before_lists: 0,
            before_commands: 0,
            before_refs: 0,
        }
    }

    pub(crate) fn over(&self, limits: &Limits) -> bool {
        (limits.lists > 0 && self.lists.saturating_add(self.before_lists) > limits.lists)
            || (limits.commands > 0
                && self.commands.saturating_add(self.before_commands) > limits.commands)
            || (limits.refs > 0 && self.refs.saturating_add(self.before_refs) > limits.refs)
            || (limits.payload > 0 && self.payload > limits.payload)
    }
}

/// The parts a submission is sent in. `cuts` are list indices where a part
/// after the first starts; empty means one `ExecuteCommandLists` call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) cuts: Vec<usize>,
    pub(crate) calls: usize,
    pub(crate) max_lists: u64,
    pub(crate) max_commands: u64,
    pub(crate) max_refs: u64,
    pub(crate) max_payload: u64,
    /// Atomic runs that exceed the limits on their own (single closed lists,
    /// or a two-list run whose own list still exceeds the limits after the
    /// prelude split).
    pub(crate) oversized: u64,
}

/// Cuts for a submission. Order and ownership are preserved: a cut only
/// starts a new part at `firsts[i]` (a run boundary, possibly the title's
/// own `bounds`), or at `firsts[i] + 1` when a two-list run (prelude and
/// own list) alone exceeds the limits. A run larger than a limit is a part
/// of its own. Leading lists before the first run stay in the first part
/// unless the title cut at 0.
pub(crate) fn plan(bounds: &[usize], firsts: &[usize], sizes: &[RunSize], limits: &Limits) -> Plan {
    debug_assert_eq!(firsts.len(), sizes.len());
    let mut cuts = Vec::new();
    let mut part = RunSize::default();
    let mut part_runs = 0u64;
    let mut max = RunSize::default();
    let mut oversized = 0u64;
    let remember = |part: &RunSize, max: &mut RunSize| {
        max.lists = max.lists.max(part.lists.saturating_add(part.before_lists));
        max.commands = max
            .commands
            .max(part.commands.saturating_add(part.before_commands));
        max.refs = max.refs.max(part.refs.saturating_add(part.before_refs));
        max.payload = max.payload.max(part.payload);
    };
    for (i, &size) in sizes.iter().enumerate() {
        let bound = i > 0 && bounds.contains(&i);
        let alone = size.over(limits);
        let over_runs = limits.runs > 0 && part_runs + 1 > limits.runs;
        if i > 0 && (bound || part.add(size).over(limits) || over_runs) {
            cuts.push(firsts[i]);
            remember(&part, &mut max);
            part = RunSize::default();
            part_runs = 0;
        }
        // A run of two lists is its prelude and its own list. When the run
        // alone exceeds the limits, the prelude and the list go in separate
        // calls: the prelude's transitions still run before its own list,
        // and each part receives the commands and references of its list.
        if alone && size.lists == 2 {
            cuts.push(firsts[i] + 1);
            let prelude_commands = size.prelude_commands.min(size.commands);
            let prelude_refs = size.prelude_refs.min(size.refs);
            let prelude = RunSize::new(1, prelude_commands, prelude_refs).add(RunSize::new(
                size.before_lists as usize,
                size.before_commands,
                size.before_refs,
            ));
            let own = RunSize::new(
                1,
                size.commands.saturating_sub(prelude_commands),
                size.refs.saturating_sub(prelude_refs),
            );
            remember(&prelude, &mut max);
            if prelude.over(limits) {
                oversized += 1;
            }
            if own.over(limits) {
                oversized += 1;
            }
            part = own;
            part_runs = 1;
            continue;
        }
        if alone {
            oversized += 1;
        }
        part = part.add(size);
        part_runs += 1;
    }
    if !sizes.is_empty() {
        remember(&part, &mut max);
    }
    // Lists ahead of the first run (diagnostics) go in the part before it.
    if bounds.first() == Some(&0) && firsts.first().is_some_and(|&first| first > 0) {
        cuts.insert(0, firsts[0]);
    }
    Plan {
        calls: cuts.len() + 1,
        cuts,
        max_lists: max.lists,
        max_commands: max.commands,
        max_refs: max.refs,
        max_payload: max.payload,
        oversized,
    }
}

/// Environment limits, read once. Existing `VICTORY_SUBMIT_LISTS` and
/// `VICTORY_SUBMIT_COMMANDS` keep override semantics (0: no limit).
/// `VICTORY_SUBMIT_RUNS`, `VICTORY_SUBMIT_REFS` and `VICTORY_SUBMIT_PAYLOAD_KB`
/// add run, reference and estimated-payload caps.
/// `VICTORY_SUBMIT_ADAPTIVE=0` restores the static Part 5 policy (16 lists,
/// 4096 commands, no run/ref/payload cap).
#[derive(Clone, Copy, Debug)]
struct EnvLimits {
    runs: Option<u64>,
    lists: Option<u64>,
    commands: Option<u64>,
    refs: Option<u64>,
    payload: Option<u64>,
    adaptive: bool,
}

fn env_limits() -> EnvLimits {
    static ENV: OnceLock<EnvLimits> = OnceLock::new();
    *ENV.get_or_init(|| {
        let number = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
        };
        EnvLimits {
            runs: number("VICTORY_SUBMIT_RUNS"),
            lists: number("VICTORY_SUBMIT_LISTS"),
            commands: number("VICTORY_SUBMIT_COMMANDS"),
            refs: number("VICTORY_SUBMIT_REFS"),
            payload: number("VICTORY_SUBMIT_PAYLOAD_KB").map(|kb| kb.saturating_mul(KIB)),
            adaptive: std::env::var("VICTORY_SUBMIT_ADAPTIVE")
                .ok()
                .is_none_or(|v| v.trim() != "0"),
        }
    })
}

/// Submission limits for the current state. Adaptive sizing starts from the
/// Part 6 pressure policy and steps one state more conservative while two or
/// more earlier submissions are outstanding (four: two states), or while a
/// Part 6 allocation reservation is outstanding. Environment values then
/// override individual fields.
fn limits_for(state: Pressure, outstanding: u64, reserved: u64, env: EnvLimits) -> Limits {
    if !env.adaptive {
        return Limits {
            runs: env.runs.unwrap_or(0),
            lists: env.lists.unwrap_or(16),
            commands: env.commands.unwrap_or(4096),
            refs: env.refs.unwrap_or(0),
            payload: env.payload.unwrap_or(0),
        };
    }
    let mut effective = state;
    if outstanding >= 2 || reserved > 0 {
        effective = effective.more();
    }
    if outstanding >= 4 {
        effective = effective.more();
    }
    let base = mem::policy_for(effective).submission;
    Limits {
        runs: env.runs.unwrap_or(base.runs),
        lists: env.lists.unwrap_or(base.lists),
        commands: env.commands.unwrap_or(base.commands),
        refs: env.refs.unwrap_or(base.refs),
        payload: env.payload.unwrap_or(base.payload),
    }
}

/// The limits for this submission. `outstanding` is the count of earlier
/// submissions not yet finished.
pub(crate) fn limits(outstanding: u64) -> Limits {
    #[cfg(test)]
    if let Some(forced) = *FORCED_LIMITS.lock().unwrap_or_else(|e| e.into_inner()) {
        return forced;
    }
    let (host, gpu) = mem::reserved();
    let reserved = host.saturating_add(gpu);
    limits_for(mem::pressure(), outstanding, reserved, env_limits())
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

const REQUESTS: usize = 0;
const EMPTY_REQUESTS: usize = 1;
const ORIGINAL_LISTS: usize = 2;
const ORIGINAL_COMMANDS: usize = 3;
const ORIGINAL_REFS: usize = 4;
const ORIGINAL_PAYLOAD: usize = 5;
const MAX_ORIGINAL_LISTS: usize = 6;
const MAX_ORIGINAL_COMMANDS: usize = 7;
const MAX_ORIGINAL_REFS: usize = 8;
const MAX_ORIGINAL_PAYLOAD: usize = 9;
const PARTS: usize = 10;
const SPLIT_REQUESTS: usize = 11;
const EXTRA_PARTS: usize = 12;
const MAX_CALL_LISTS: usize = 13;
const MAX_CALL_COMMANDS: usize = 14;
const MAX_CALL_REFS: usize = 15;
const MAX_CALL_PAYLOAD: usize = 16;
const OVERSIZED: usize = 17;
const EMPTY_PARTS: usize = 18;
const PREP_NS: usize = 19;
const PREP_COUNT: usize = 20;
const PREP_MAX_NS: usize = 21;
const COMMIT_NS: usize = 22;
const COMMIT_COUNT: usize = 23;
const COMMIT_MAX_NS: usize = 24;
const WAIT_NS: usize = 25;
const WAIT_COUNT: usize = 26;
const WAIT_MAX_NS: usize = 27;
const FAILURES: usize = 28;
const FENCE_FAILED: usize = 29;
const DEFERRED: usize = 30;
const FENCE_SIGNALLED: usize = 31;
const FENCE_COMPLETED: usize = 32;
const PRESSURE_BASE: usize = 33;
const COUNTERS: usize = PRESSURE_BASE + 4;

static STATS: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
/// Total parts planned and actual `ExecuteCommandLists` calls since start
/// (not reset by [`line`]); for tests.
static TOTAL_PARTS: AtomicU64 = AtomicU64::new(0);
static TOTAL_COMMITS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn add(at: usize, n: u64) {
    STATS[at].fetch_add(n, Ordering::Relaxed);
}

#[inline]
fn bump(at: usize, n: u64) {
    STATS[at].fetch_max(n, Ordering::Relaxed);
}

/// Notes one submission request before it is sent. `total` sums the runs'
/// sizes; `lists` is the list array length (including preludes and any
/// internal lists). `empty`: no title runs. `calls_override` is the actual
/// part count when the timed diagnostics path sends each run on its own.
pub(crate) fn note_request(
    lists: usize,
    total: RunSize,
    plan: &Plan,
    pressure: Pressure,
    empty: bool,
    calls_override: Option<usize>,
) {
    add(REQUESTS, 1);
    if empty {
        add(EMPTY_REQUESTS, 1);
    }
    add(ORIGINAL_LISTS, lists as u64);
    add(ORIGINAL_COMMANDS, total.commands);
    add(ORIGINAL_REFS, total.refs);
    add(ORIGINAL_PAYLOAD, total.payload);
    bump(MAX_ORIGINAL_LISTS, lists as u64);
    bump(MAX_ORIGINAL_COMMANDS, total.commands);
    bump(MAX_ORIGINAL_REFS, total.refs);
    bump(MAX_ORIGINAL_PAYLOAD, total.payload);
    let calls = calls_override.unwrap_or(plan.calls);
    let parts = calls as u64;
    add(PARTS, parts);
    TOTAL_PARTS.fetch_add(parts, Ordering::Relaxed);
    if calls > 1 {
        add(SPLIT_REQUESTS, 1);
    }
    add(EXTRA_PARTS, parts.saturating_sub(1));
    bump(MAX_CALL_LISTS, plan.max_lists);
    bump(MAX_CALL_COMMANDS, plan.max_commands);
    bump(MAX_CALL_REFS, plan.max_refs);
    bump(MAX_CALL_PAYLOAD, plan.max_payload);
    add(OVERSIZED, plan.oversized);
    add(PRESSURE_BASE + pressure as usize, 1);
}

/// Preparation time of one submission, excluding settles (nanoseconds).
pub(crate) fn note_prepare(ns: u64) {
    add(PREP_NS, ns);
    add(PREP_COUNT, 1);
    bump(PREP_MAX_NS, ns);
}

/// One `ExecuteCommandLists` call measured on the CPU; on D3DMetal this
/// includes the Metal commit made inside it (nanoseconds).
pub(crate) fn note_commit(ns: u64) {
    add(COMMIT_NS, ns);
    add(COMMIT_COUNT, 1);
    bump(COMMIT_MAX_NS, ns);
    TOTAL_COMMITS.fetch_add(1, Ordering::Relaxed);
}

/// One wait for the GPU, from wait start to the fence's event (nanoseconds).
pub(crate) fn note_wait(ns: u64) {
    add(WAIT_NS, ns);
    add(WAIT_COUNT, 1);
    bump(WAIT_MAX_NS, ns);
}

pub(crate) fn note_fence_signalled(n: u64) {
    add(FENCE_SIGNALLED, n);
}

pub(crate) fn note_fence_completed(n: u64) {
    add(FENCE_COMPLETED, n);
}

pub(crate) fn note_fence_failed() {
    add(FAILURES, 1);
    add(FENCE_FAILED, 1);
}

pub(crate) fn note_failure() {
    add(FAILURES, 1);
}

/// A late submission was deferred until prior flights finished (CRITICAL).
pub(crate) fn note_deferred() {
    add(DEFERRED, 1);
}

/// A part had no command lists, so no `ExecuteCommandLists` call was made.
pub(crate) fn note_empty_part() {
    add(EMPTY_PARTS, 1);
}

#[cfg(test)]
pub(crate) fn total_parts() -> u64 {
    TOTAL_PARTS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn total_commits() -> u64 {
    TOTAL_COMMITS.load(Ordering::Relaxed)
}

#[derive(Default)]
struct Window {
    requests: u64,
    empty_requests: u64,
    original_lists: u64,
    original_commands: u64,
    original_refs: u64,
    original_payload: u64,
    max_original_lists: u64,
    max_original_commands: u64,
    max_original_refs: u64,
    max_original_payload: u64,
    parts: u64,
    split_requests: u64,
    extra_parts: u64,
    max_call_lists: u64,
    max_call_commands: u64,
    max_call_refs: u64,
    max_call_payload: u64,
    oversized: u64,
    empty_parts: u64,
    prep_ns: u64,
    prep_count: u64,
    prep_max_ns: u64,
    commit_ns: u64,
    commit_count: u64,
    commit_max_ns: u64,
    wait_ns: u64,
    wait_count: u64,
    wait_max_ns: u64,
    failures: u64,
    fence_failed: u64,
    deferred: u64,
    fence_signalled: u64,
    fence_completed: u64,
    pressure: [u64; 4],
}

fn take_window() -> Window {
    let mut values = [0u64; COUNTERS];
    for (value, counter) in values.iter_mut().zip(STATS.iter()) {
        *value = counter.swap(0, Ordering::Relaxed);
    }
    Window {
        requests: values[REQUESTS],
        empty_requests: values[EMPTY_REQUESTS],
        original_lists: values[ORIGINAL_LISTS],
        original_commands: values[ORIGINAL_COMMANDS],
        original_refs: values[ORIGINAL_REFS],
        original_payload: values[ORIGINAL_PAYLOAD],
        max_original_lists: values[MAX_ORIGINAL_LISTS],
        max_original_commands: values[MAX_ORIGINAL_COMMANDS],
        max_original_refs: values[MAX_ORIGINAL_REFS],
        max_original_payload: values[MAX_ORIGINAL_PAYLOAD],
        parts: values[PARTS],
        split_requests: values[SPLIT_REQUESTS],
        extra_parts: values[EXTRA_PARTS],
        max_call_lists: values[MAX_CALL_LISTS],
        max_call_commands: values[MAX_CALL_COMMANDS],
        max_call_refs: values[MAX_CALL_REFS],
        max_call_payload: values[MAX_CALL_PAYLOAD],
        oversized: values[OVERSIZED],
        empty_parts: values[EMPTY_PARTS],
        prep_ns: values[PREP_NS],
        prep_count: values[PREP_COUNT],
        prep_max_ns: values[PREP_MAX_NS],
        commit_ns: values[COMMIT_NS],
        commit_count: values[COMMIT_COUNT],
        commit_max_ns: values[COMMIT_MAX_NS],
        wait_ns: values[WAIT_NS],
        wait_count: values[WAIT_COUNT],
        wait_max_ns: values[WAIT_MAX_NS],
        failures: values[FAILURES],
        fence_failed: values[FENCE_FAILED],
        deferred: values[DEFERRED],
        fence_signalled: values[FENCE_SIGNALLED],
        fence_completed: values[FENCE_COMPLETED],
        pressure: std::array::from_fn(|i| values[PRESSURE_BASE + i]),
    }
}

/// Logs the submission counters since the last call, once a second from the
/// frame meter. Estimated payload is labelled as an estimate and is not a
/// measured Metal wired-memory figure.
pub(crate) fn line(outstanding: u64) {
    let w = take_window();
    if w.requests == 0 && w.commit_count == 0 && w.wait_count == 0 && w.fence_signalled == 0 {
        return;
    }
    let mean = |sum: u64, count: u64| {
        if count == 0 {
            0.0
        } else {
            sum as f64 / count as f64
        }
    };
    let parts = w.parts.max(1) as f64;
    let limits = limits(outstanding);
    tracing::info!(
        "command submission (Part 7): requests {} (empty {}) lists {} commands {} refs {} est_payload_kib {:.1} (estimate, not measured Metal wired memory; Metal descriptorBytes unavailable in D3DMetal); parts {} (split requests {}, extra parts {}, max request lists/commands/refs/est_payload_kib {}/{}/{}/{:.1}; max part lists/commands/refs/est_payload_kib {}/{}/{}/{:.1}; mean per part lists/commands/est_payload_kib {:.1}/{:.1}/{:.1}; oversized atomic runs {}; empty parts {}); prep mean/max us {:.2}/{:.2}; ExecuteCommandLists commit mean/max us {:.2}/{:.2}; GPU wait mean/max us {:.2}/{:.2}; failures {} (fence {}); deferred {}; outstanding {}; fences signalled/completed/failed {}/{}/{}; pressure {}; limits runs/lists/commands/refs/est_payload_kib {}/{}/{}/{}/{:.1}; requests by pressure N/E/H/C {}/{}/{}/{}",
        w.requests,
        w.empty_requests,
        w.original_lists,
        w.original_commands,
        w.original_refs,
        w.original_payload as f64 / KIB as f64,
        w.parts,
        w.split_requests,
        w.extra_parts,
        w.max_original_lists,
        w.max_original_commands,
        w.max_original_refs,
        w.max_original_payload as f64 / KIB as f64,
        w.max_call_lists,
        w.max_call_commands,
        w.max_call_refs,
        w.max_call_payload as f64 / KIB as f64,
        w.original_lists as f64 / parts,
        w.original_commands as f64 / parts,
        w.original_payload as f64 / parts / KIB as f64,
        w.oversized,
        w.empty_parts,
        mean(w.prep_ns, w.prep_count) / 1000.0,
        w.prep_max_ns as f64 / 1000.0,
        mean(w.commit_ns, w.commit_count) / 1000.0,
        w.commit_max_ns as f64 / 1000.0,
        mean(w.wait_ns, w.wait_count) / 1000.0,
        w.wait_max_ns as f64 / 1000.0,
        w.failures,
        w.fence_failed,
        w.deferred,
        outstanding,
        w.fence_signalled,
        w.fence_completed,
        w.fence_failed,
        mem::pressure().name(),
        limits.runs,
        limits.lists,
        limits.commands,
        limits.refs,
        limits.payload as f64 / KIB as f64,
        w.pressure[0],
        w.pressure[1],
        w.pressure[2],
        w.pressure[3],
    );
}

/// Logs a large or split submission. First 16 such submissions are logged,
/// then every 256th, and any with more commands than all before it.
pub(crate) fn log_request(
    runs: usize,
    lists: usize,
    total: &RunSize,
    plan: &Plan,
    pressure: Pressure,
    calls_override: Option<usize>,
) {
    let calls = calls_override.unwrap_or(plan.calls);
    if calls <= 1 && lists < 8 && total.commands < 1024 && total.refs < 512 {
        return;
    }
    static SEEN: AtomicU64 = AtomicU64::new(0);
    static BEST: AtomicU64 = AtomicU64::new(0);
    let seen = SEEN.fetch_add(1, Ordering::Relaxed);
    let was = BEST.fetch_max(total.commands, Ordering::Relaxed);
    if seen >= 16 && !seen.is_multiple_of(256) && total.commands <= was {
        return;
    }
    tracing::info!(
        lists,
        commands = total.commands,
        refs = total.refs,
        estimated_payload_kib = total.payload / KIB,
        runs,
        parts = calls,
        oversized_atomic_runs = plan.oversized,
        pressure = pressure.name(),
        "a submission of {lists} lists and {} commands in {calls} ExecuteCommandLists calls (runs={runs}, resource refs={}, estimated payload={} KiB (estimate, not measured Metal wired memory; Metal descriptorBytes unavailable in D3DMetal), pressure={})",
        total.commands,
        total.refs,
        total.payload / KIB,
        pressure.name()
    );
}

// ---------------------------------------------------------------------------
// Test-only limits override
// ---------------------------------------------------------------------------

#[cfg(test)]
static FORCED_LIMITS: std::sync::Mutex<Option<Limits>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) struct LimitsGuard;

#[cfg(test)]
impl Drop for LimitsGuard {
    fn drop(&mut self) {
        *FORCED_LIMITS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Forces exact submission limits in tests. Tests that use this run with
/// `--test-threads=1`; the guard restores adaptive limits on drop.
#[cfg(test)]
pub(crate) fn force_limits(limits: Option<Limits>) -> LimitsGuard {
    *FORCED_LIMITS.lock().unwrap_or_else(|e| e.into_inner()) = limits;
    LimitsGuard
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn adaptive_env() -> EnvLimits {
        EnvLimits {
            runs: None,
            lists: None,
            commands: None,
            refs: None,
            payload: None,
            adaptive: true,
        }
    }

    fn policy_limits(state: Pressure) -> Limits {
        limits_for(state, 0, 0, adaptive_env())
    }

    /// Runs with the given list counts and command counts, one after another.
    fn at(counts: &[usize], commands: &[u64]) -> (Vec<usize>, Vec<RunSize>) {
        let mut firsts = Vec::new();
        let mut from = 0;
        let mut sizes = Vec::new();
        for (&count, &command) in counts.iter().zip(commands) {
            firsts.push(from);
            from += count;
            sizes.push(RunSize::new(count, command, 0));
        }
        (firsts, sizes)
    }

    #[test]
    fn empty_submission_has_no_cuts() {
        let plan = plan(&[], &[], &[], &policy_limits(Pressure::Normal));
        assert!(plan.cuts.is_empty());
        assert_eq!(plan.calls, 1);
        assert_eq!(
            (
                plan.max_lists,
                plan.max_commands,
                plan.max_refs,
                plan.max_payload
            ),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn single_small_run_is_one_call_even_with_a_prelude() {
        let (firsts, sizes) = at(&[2], &[10]);
        let limits = Limits {
            runs: 0,
            lists: 2,
            commands: 100,
            refs: 100,
            payload: 0,
        };
        let plan = plan(&[], &firsts, &sizes, &limits);
        assert!(plan.cuts.is_empty());
        assert_eq!(plan.calls, 1);
        assert_eq!(plan.max_lists, 2);
        assert_eq!(plan.oversized, 0);
    }

    #[test]
    fn small_submission_under_policy_limits_is_one_call() {
        let (firsts, sizes) = at(&[2, 2, 2], &[100, 100, 100]);
        let plan = plan(&[], &firsts, &sizes, &policy_limits(Pressure::Normal));
        assert!(plan.cuts.is_empty());
        assert_eq!(plan.calls, 1);
    }

    #[test]
    fn lists_limit_cuts_at_run_boundaries() {
        let (firsts, sizes) = at(&[2, 2, 2, 2, 2], &[10; 5]);
        let limits = Limits {
            lists: 4,
            ..Limits::default()
        };
        let plan = plan(&[], &firsts, &sizes, &limits);
        assert_eq!(plan.cuts, vec![4, 8]);
        assert_eq!(plan.calls, 3);
        assert_eq!(plan.max_lists, 4);
    }

    #[test]
    fn commands_limit_cuts_at_run_boundaries() {
        let (firsts, sizes) = at(&[2, 2, 2], &[100, 50, 60]);
        let limits = Limits {
            commands: 100,
            ..Limits::default()
        };
        let plan = plan(&[], &firsts, &sizes, &limits);
        assert_eq!(plan.cuts, vec![2, 4]);
        assert_eq!(plan.calls, 3);
        assert_eq!(plan.max_commands, 100);
    }

    #[test]
    fn refs_limit_cuts_at_run_boundaries() {
        let firsts = vec![0, 1, 2];
        let sizes: Vec<RunSize> = [10u64, 100, 10]
            .iter()
            .map(|&refs| RunSize::new(1, 0, refs))
            .collect();
        let limits = Limits {
            refs: 50,
            ..Limits::default()
        };
        let plan = plan(&[], &firsts, &sizes, &limits);
        assert_eq!(plan.cuts, vec![1, 2]);
        assert_eq!(plan.calls, 3);
        assert_eq!(plan.max_refs, 100);
    }

    #[test]
    fn estimated_payload_limit_cuts_at_run_boundaries() {
        let firsts = vec![0, 1, 2];
        let sizes: Vec<RunSize> = [5u64, 5, 5]
            .iter()
            .map(|&c| RunSize::new(1, c, 0))
            .collect();
        // 5 commands = 320 estimated bytes; two runs fit 640, three do not.
        assert_eq!(sizes[0].payload, 320);
        let limits = Limits {
            payload: 640,
            ..Limits::default()
        };
        let plan = plan(&[], &firsts, &sizes, &limits);
        assert_eq!(plan.cuts, vec![2]);
        assert_eq!(plan.calls, 2);
        assert_eq!(plan.max_payload, 640);
    }

    #[test]
    fn a_run_larger_than_a_limit_is_a_part_of_its_own() {
        let (firsts, sizes) = at(&[1, 9, 1], &[10, 100, 10]);
        let lists = Limits {
            lists: 4,
            ..Limits::default()
        };
        assert_eq!(plan(&[], &firsts, &sizes, &lists).cuts, vec![1, 10]);
        let commands = Limits {
            commands: 50,
            ..Limits::default()
        };
        let p = plan(&[], &firsts, &sizes, &commands);
        assert_eq!(p.cuts, vec![1, 10]);
        // The nine-list run is one atomic run and is counted as oversized.
        assert_eq!(p.oversized, 1);
    }

    #[test]
    fn prelude_split_under_list_limit_is_not_an_oversized_atomic_run() {
        let (firsts, sizes) = at(&[2], &[10]);
        let limits = Limits {
            lists: 1,
            ..Limits::default()
        };
        let plan = plan(&[], &firsts, &sizes, &limits);
        assert_eq!(plan.cuts, vec![1]);
        assert_eq!(plan.calls, 2);
        assert_eq!(plan.oversized, 0);
    }

    #[test]
    fn default_payload_cap_binds_before_command_and_ref_caps() {
        let sizes = [RunSize::new(1, 2048, 50), RunSize::new(1, 2048, 50)];
        let limits = policy_limits(Pressure::Normal);
        let total = sizes[0].add(sizes[1]);
        assert!(sizes.iter().all(|s| !s.over(&limits)));
        assert!(total.commands <= limits.commands);
        assert!(total.refs <= limits.refs);
        assert!(total.payload > limits.payload);
        let plan = plan(&[], &[0, 1], &sizes, &limits);
        assert_eq!(plan.cuts, vec![1]);
        assert_eq!(plan.oversized, 0);
    }

    #[test]
    fn oversized_two_list_run_splits_prelude_from_its_own_list() {
        let (firsts, sizes) = at(&[2], &[500]);
        let limits = Limits {
            commands: 100,
            ..Limits::default()
        };
        let plan = plan(&[], &firsts, &sizes, &limits);
        // Prelude (list 0) and own list (list 1) go in separate calls.
        assert_eq!(plan.cuts, vec![1]);
        assert_eq!(plan.calls, 2);
        assert_eq!(plan.max_lists, 1);
        assert_eq!(plan.max_commands, 500);
        assert_eq!(plan.oversized, 1);
    }

    #[test]
    fn prelude_and_own_list_split_with_their_real_sizes() {
        // 40 prelude commands and 90 own commands: together over 100, each
        // list on its own under it. The split must not charge the prelude's
        // commands to the own list (or mark it oversized).
        let sizes = [RunSize::with_prelude(40, 2, 90, 8)];
        let limits = Limits {
            commands: 100,
            ..Limits::default()
        };
        let plan = plan(&[], &[0], &sizes, &limits);
        assert_eq!(plan.cuts, vec![1]);
        assert_eq!(plan.calls, 2);
        assert_eq!(plan.max_lists, 1);
        assert_eq!(plan.max_commands, 90);
        assert_eq!(plan.max_refs, 8);
        assert_eq!(plan.oversized, 0);
        assert_eq!(sizes[0].commands, 130);
        assert_eq!(sizes[0].refs, 10);
    }

    #[test]
    fn before_list_commands_and_refs_count_in_limits_and_total() {
        let mut size = RunSize::new(1, 50, 2);
        size.add_before(1, 80, 4);
        assert_eq!(size.lists, 1, "the run's own list count stays separate");
        assert_eq!(size.before_lists, 1);
        let over = Limits {
            commands: 100,
            ..Limits::default()
        };
        assert!(size.over(&over), "the sync list's commands count in the limit");
        let under = Limits {
            commands: 200,
            ..Limits::default()
        };
        assert!(!size.over(&under));
        let total = [size].iter().fold(RunSize::default(), |sum, &part| sum.add(part));
        assert_eq!((total.lists, total.commands, total.refs), (2, 130, 6));
        let single = plan(&[], &[0], &[size], &under);
        assert_eq!(single.max_lists, 2);
        assert_eq!(single.max_commands, 130);
        assert_eq!(single.max_refs, 6);

        // A two-list run with a sync list ahead still splits prelude from own.
        let mut with = RunSize::with_prelude(40, 2, 90, 8);
        with.add_before(1, 10, 2);
        let plan = plan(&[], &[0], &[with], &over);
        assert_eq!(plan.cuts, vec![1]);
        assert_eq!(plan.calls, 2);
        assert_eq!(plan.max_lists, 2, "sync list plus prelude");
        assert_eq!(plan.max_commands, 90);
        assert_eq!(plan.max_refs, 8);
        assert_eq!(plan.oversized, 0);
    }

    #[test]
    fn prelude_commands_count_when_a_two_list_run_joins_other_runs() {
        let sizes = [
            RunSize::new(1, 30, 4),
            RunSize::with_prelude(25, 1, 30, 4),
            RunSize::new(1, 30, 4),
        ];
        let limits = Limits {
            commands: 100,
            ..Limits::default()
        };
        let plan = plan(&[], &[0, 1, 3], &sizes, &limits);
        // 30 + (25 + 30) = 85, the third run would make 115.
        assert_eq!(plan.cuts, vec![3]);
        assert_eq!(plan.max_commands, 85);
        assert_eq!(plan.oversized, 0);
    }

    #[test]
    fn oversized_run_stays_atomic_when_it_has_only_one_list() {
        let (firsts, sizes) = at(&[1], &[22_656]);
        let limits = policy_limits(Pressure::Normal);
        let plan = plan(&[], &firsts, &sizes, &limits);
        assert!(plan.cuts.is_empty());
        assert_eq!(plan.calls, 1);
        assert_eq!(plan.oversized, 1);
        assert!(plan.max_commands > limits.commands);
    }

    #[test]
    fn title_cuts_and_full_parts_make_one_cut_together() {
        let (firsts, sizes) = at(&[2, 2, 2, 2], &[10; 4]);
        let limits = Limits {
            lists: 3,
            ..Limits::default()
        };
        let plan = plan(&[1], &firsts, &sizes, &limits);
        assert_eq!(plan.cuts, vec![2, 4, 6]);
    }

    #[test]
    fn no_limits_leave_the_titles_cuts() {
        let (firsts, sizes) = at(&[2, 2, 2], &[10; 3]);
        assert_eq!(
            plan(&[1, 2], &firsts, &sizes, &Limits::default()).cuts,
            vec![2, 4]
        );
    }

    #[test]
    fn lists_before_the_first_run_stay_in_the_first_part() {
        let (firsts, sizes) = at(&[2, 2], &[10, 10]);
        let firsts: Vec<usize> = firsts.iter().map(|f| f + 1).collect();
        let limits = Limits {
            lists: 2,
            ..Limits::default()
        };
        assert_eq!(plan(&[], &firsts, &sizes, &limits).cuts, vec![3]);
        assert_eq!(
            plan(&[0], &firsts, &sizes, &Limits::default()).cuts,
            vec![1]
        );
        let (firsts, _) = at(&[2, 2], &[10, 10]);
        assert!(
            plan(&[0], &firsts, &sizes, &Limits::default())
                .cuts
                .is_empty()
        );
    }

    #[test]
    fn pressure_policies_shrink_submission_limits_and_critical_uses_one_run() {
        let limits: Vec<Limits> = [
            Pressure::Normal,
            Pressure::Elevated,
            Pressure::High,
            Pressure::Critical,
        ]
        .into_iter()
        .map(|p| limits_for(p, 0, 0, adaptive_env()))
        .collect();
        assert_eq!(
            limits[0],
            Limits {
                runs: 0,
                lists: 16,
                commands: 4096,
                refs: 1024,
                payload: 256 * KIB
            }
        );
        assert_eq!(
            limits[1],
            Limits {
                runs: 0,
                lists: 8,
                commands: 2048,
                refs: 512,
                payload: 128 * KIB
            }
        );
        assert_eq!(
            limits[2],
            Limits {
                runs: 0,
                lists: 4,
                commands: 1024,
                refs: 256,
                payload: 64 * KIB
            }
        );
        assert_eq!(
            limits[3],
            Limits {
                runs: 1,
                lists: 2,
                commands: 512,
                refs: 128,
                payload: 32 * KIB
            }
        );
        assert_eq!(limits[3].runs, 1);
        for pair in limits.windows(2) {
            assert!(pair[0].lists > pair[1].lists);
            assert!(pair[0].commands > pair[1].commands);
            assert!(pair[0].refs > pair[1].refs);
            assert!(pair[0].payload > pair[1].payload);
        }
    }

    #[test]
    fn outstanding_submissions_and_reservations_step_limits_down() {
        let normal = limits_for(Pressure::Normal, 0, 0, adaptive_env());
        assert_eq!(
            limits_for(Pressure::Normal, 2, 0, adaptive_env()),
            limits_for(Pressure::Elevated, 0, 0, adaptive_env())
        );
        assert_ne!(limits_for(Pressure::Normal, 0, 1, adaptive_env()), normal);
        assert_eq!(
            limits_for(Pressure::Normal, 0, 1, adaptive_env()),
            limits_for(Pressure::Elevated, 0, 0, adaptive_env())
        );
        assert_eq!(
            limits_for(Pressure::Normal, 4, 0, adaptive_env()),
            limits_for(Pressure::High, 0, 0, adaptive_env())
        );
        assert_eq!(
            limits_for(Pressure::Critical, 4, 1, adaptive_env()),
            limits_for(Pressure::Critical, 0, 0, adaptive_env())
        );
    }

    #[test]
    fn environment_overrides_fields_and_legacy_mode_restores_static_limits() {
        let env = EnvLimits {
            runs: Some(5),
            lists: Some(32),
            commands: Some(0),
            refs: Some(77),
            payload: Some(2048 * KIB),
            adaptive: true,
        };
        assert_eq!(
            limits_for(Pressure::High, 0, 0, env),
            Limits {
                runs: 5,
                lists: 32,
                commands: 0,
                refs: 77,
                payload: 2048 * KIB
            }
        );
        let legacy = EnvLimits {
            runs: None,
            lists: None,
            commands: None,
            refs: None,
            payload: None,
            adaptive: false,
        };
        assert_eq!(
            limits_for(Pressure::Critical, 4, 1, legacy),
            Limits {
                runs: 0,
                lists: 16,
                commands: 4096,
                refs: 0,
                payload: 0
            }
        );
    }

    #[test]
    fn critical_pressure_puts_one_run_in_each_call() {
        let (firsts, sizes) = at(&[2, 1, 2], &[10, 10, 10]);
        let limits = limits_for(Pressure::Critical, 0, 0, adaptive_env());
        let first_plan = plan(&[], &firsts, &sizes, &limits);
        assert_eq!(first_plan.cuts, vec![2, 3]);
        assert_eq!(first_plan.calls, 3);
        assert_eq!(first_plan.max_lists, 2);
        // A run whose own commands exceed CRITICAL limits still separates
        // its prelude transitions from its own (atomic) list.
        let (firsts, sizes) = at(&[2], &[600]);
        let second_plan = plan(&[], &firsts, &sizes, &limits);
        assert_eq!(second_plan.cuts, vec![1]);
        assert_eq!(second_plan.calls, 2);
        assert_eq!(second_plan.oversized, 1);
    }

    #[test]
    fn runs_limit_cuts_at_run_boundaries() {
        let (firsts, sizes) = at(&[1, 1, 1, 1], &[10; 4]);
        let limits = Limits {
            runs: 2,
            ..Limits::default()
        };
        let plan = plan(&[], &firsts, &sizes, &limits);
        assert_eq!(plan.cuts, vec![2]);
        assert_eq!(plan.calls, 2);
        assert_eq!(plan.max_lists, 2);
    }

    // ---- Device tests -----------------------------------------------------

    #[cfg(windows)]
    fn buffer(
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
        heap: windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE,
        state: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
    ) -> windows::Win32::Graphics::Direct3D12::ID3D12Resource {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let mut made: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: heap,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    state,
                    None,
                    &mut made,
                )
                .expect("committed buffer");
        }
        made.expect("buffer")
    }

    #[cfg(windows)]
    fn fill_upload(upload: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, base: u32) {
        unsafe {
            let mut p = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut p)).expect("map upload");
            let values = std::slice::from_raw_parts_mut(p as *mut u32, 64);
            for (i, value) in values.iter_mut().enumerate() {
                *value = base + i as u32;
            }
            upload.Unmap(0, None);
        }
    }

    #[cfg(windows)]
    fn read_u32(readback: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, at: usize) -> u32 {
        use windows::Win32::Graphics::Direct3D12::D3D12_RANGE;
        unsafe {
            let mut p = std::ptr::null_mut();
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: at,
                        End: at + 4,
                    }),
                    Some(&mut p),
                )
                .expect("map readback");
            let value = *((p as *const u8).add(at) as *const u32);
            readback.Unmap(0, None);
            value
        }
    }

    #[test]
    #[cfg(windows)]
    fn split_submission_preserves_order_completion_and_list_reuse() {
        use crate::host::{HostList, host};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        };
        let host = host().expect("D3D12 adapter");
        let upload = buffer(
            &host.device,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        let readback = buffer(
            &host.device,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        fill_upload(&upload, 0x1000);
        // Lists 0 and 1 both write offset 0; list 1 is later and must win.
        // List 2 writes offset 8.
        let mut lists: Vec<HostList> = Vec::new();
        for (slot, to) in [(0u64, 0u64), (1, 0), (2, 8)] {
            let list = host.new_list().expect("host list");
            unsafe {
                list.list
                    .CopyBufferRegion(&readback, to, &upload, slot * 4, 4);
            }
            list.count_command();
            list.close();
            lists.push(list);
        }
        let refs: Vec<&HostList> = lists.iter().collect();
        let guard = force_limits(Some(Limits {
            lists: 1,
            ..Limits::default()
        }));
        let parts_before = total_parts();
        let commits_before = total_commits();
        host.execute(&refs);
        assert_eq!(
            total_parts() - parts_before,
            3,
            "three runs become three parts"
        );
        assert_eq!(
            total_commits() - commits_before,
            3,
            "three actual ExecuteCommandLists calls"
        );
        drop(guard);
        assert_eq!(read_u32(&readback, 0), 0x1001, "the later list's copy wins");
        assert_eq!(read_u32(&readback, 8), 0x1002);

        // Empty submission completes without a GPU call.
        let empty: [&HostList; 0] = [];
        let commits_before = total_commits();
        host.execute(&empty);
        assert_eq!(
            total_commits(),
            commits_before,
            "empty submission issues no call"
        );

        // A list can be reused once its split submission's fence completed.
        lists[0].reset();
        unsafe {
            lists[0].list.CopyBufferRegion(&readback, 4, &upload, 8, 4);
        }
        lists[0].count_command();
        lists[0].close();
        let guard = force_limits(Some(Limits {
            lists: 1,
            ..Limits::default()
        }));
        let commits_before = total_commits();
        host.execute(&[&lists[0]]);
        assert_eq!(total_commits() - commits_before, 1);
        drop(guard);
        assert_eq!(read_u32(&readback, 4), 0x1002);

        // Two ordinary runs under real CRITICAL pressure (no test limit
        // override) use one run per call.
        for (list, slot, to) in [(&lists[0], 3u64, 12u64), (&lists[1], 4, 16)] {
            list.reset();
            unsafe {
                list.list
                    .CopyBufferRegion(&readback, to, &upload, slot * 4, 4);
            }
            list.count_command();
            list.close();
        }
        let pressure = crate::mem::force_pressure(Some(crate::mem::Pressure::Critical));
        let commits_before = total_commits();
        host.execute(&[&lists[0], &lists[1]]);
        drop(pressure);
        assert_eq!(
            total_commits() - commits_before,
            2,
            "CRITICAL policy puts one run in each call"
        );
        assert_eq!(read_u32(&readback, 12), 0x1003);
        assert_eq!(read_u32(&readback, 16), 0x1004);
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "requires D3D12; run under Wine with --ignored --exact --nocapture"]
    fn measure_submission_splitting() {
        use crate::host::{HostList, host};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        };
        let host = host().expect("D3D12 adapter");
        let upload = buffer(
            &host.device,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        let readback = buffer(
            &host.device,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        fill_upload(&upload, 0x2000);
        let created = std::time::Instant::now();
        let lists: Vec<HostList> = (0..32)
            .map(|_| host.new_list().expect("host list"))
            .collect();
        let created_us = created.elapsed().as_micros();
        eprintln!(
            "benchmark setup: 32 host lists in {:.1} ms (mean {:.1} us/list) [measured]",
            created_us as f64 / 1000.0,
            created_us as f64 / 32.0
        );
        let record_all = |reset: bool| {
            for (i, list) in lists.iter().enumerate() {
                if reset {
                    list.reset();
                }
                unsafe {
                    list.list.CopyBufferRegion(
                        &readback,
                        ((i % 16) * 4) as u64,
                        &upload,
                        ((i % 16) * 4) as u64,
                        4,
                    );
                }
                // Counting is synthetic: one real copy per list, 100 counted
                // commands to exercise the submission policy sizing.
                list.count_commands(100);
                list.close();
            }
        };
        let refs: Vec<&HostList> = lists.iter().collect();
        let legacy = Limits {
            runs: 0,
            lists: 16,
            commands: 4096,
            refs: 0,
            payload: 0,
        };
        // Warm up the device/queue so the first measured mode is not cold.
        record_all(false);
        {
            let _guard = force_limits(Some(legacy));
            host.execute(&refs);
        }
        let _ = take_window();
        let run_mode = |label: &str, limits: Limits| {
            let _guard = force_limits(Some(limits));
            record_all(true);
            let _ = take_window();
            let started = std::time::Instant::now();
            host.execute(&refs);
            let wall_us = started.elapsed().as_micros();
            let w = take_window();
            let mean = |sum: u64, count: u64| {
                if count == 0 {
                    0.0
                } else {
                    sum as f64 / count as f64
                }
            };
            eprintln!(
                "benchmark {label}: parts {} calls {} max lists/commands/refs/est_payload_kib {}/{}/{}/{:.1} mean lists/part {:.1}; prep mean/max us {:.2}/{:.2}; total commit us {:.2}; commit mean/max us {:.2}/{:.2}; total wait us {:.2}; wait mean/max us {:.2}/{:.2}; wall us {}; peak wired memory: not measurable [estimated payload is an estimate, not measured Metal memory]",
                w.parts,
                w.commit_count,
                w.max_call_lists,
                w.max_call_commands,
                w.max_call_refs,
                w.max_call_payload as f64 / KIB as f64,
                w.original_lists as f64 / w.parts.max(1) as f64,
                mean(w.prep_ns, w.prep_count) / 1000.0,
                w.prep_max_ns as f64 / 1000.0,
                w.commit_ns as f64 / 1000.0,
                mean(w.commit_ns, w.commit_count) / 1000.0,
                w.commit_max_ns as f64 / 1000.0,
                w.wait_ns as f64 / 1000.0,
                mean(w.wait_ns, w.wait_count) / 1000.0,
                w.wait_max_ns as f64 / 1000.0,
                wall_us,
            );
        };
        run_mode("original static (16 lists/4096 commands)", legacy);
        for state in [
            Pressure::Normal,
            Pressure::Elevated,
            Pressure::High,
            Pressure::Critical,
        ] {
            let limits = limits_for(state, 0, 0, adaptive_env());
            run_mode(&format!("adaptive {}", state.name()), limits);
        }
        assert_eq!(
            read_u32(&readback, 0),
            0x2000,
            "copies ran and preserved order"
        );

        // Planning overhead on a 32-run request.
        let sizes: Vec<RunSize> = (0..32).map(|_| RunSize::new(1, 100, 4)).collect();
        let firsts: Vec<usize> = (0..32).collect();
        let limits = limits_for(Pressure::Normal, 0, 0, adaptive_env());
        let plan_started = std::time::Instant::now();
        for _ in 0..10_000 {
            let p = plan(&[], &firsts, &sizes, &limits);
            std::hint::black_box(p.cuts.len());
        }
        eprintln!(
            "benchmark plan: {:.1} ns/request for 32 runs (32 lists, 3200 synthetic commands, 128 refs) [measured]",
            plan_started.elapsed().as_nanos() as f64 / 10_000.0
        );

        // Synthetic title-shaped runs from the observed Part 5 baseline
        // submissions (list count, commands, 64 estimated refs): estimates
        // only, showing where single closed lists stay atomic.
        let title = [
            RunSize::new(2, 22_656, 64),
            RunSize::new(2, 19_663, 64),
            RunSize::new(2, 15_745, 64),
            RunSize::new(5, 3_639, 64),
            RunSize::new(5, 1_943, 64),
            RunSize::new(5, 1_635, 64),
        ];
        let title_firsts: Vec<usize> = title
            .iter()
            .scan(0usize, |at, run| {
                let first = *at;
                *at += run.lists as usize;
                Some(first)
            })
            .collect();
        for state in [
            Pressure::Normal,
            Pressure::Elevated,
            Pressure::High,
            Pressure::Critical,
        ] {
            let limits = limits_for(state, 0, 0, adaptive_env());
            let p = plan(&[], &title_firsts, &title, &limits);
            eprintln!(
                "benchmark synthetic title shape {}: parts {} max lists/commands/est_payload_kib {}/{}/{:.1} oversized atomic runs {} [estimate]",
                state.name(),
                p.calls,
                p.max_lists,
                p.max_commands,
                p.max_payload as f64 / KIB as f64,
                p.oversized,
            );
        }
    }
}
