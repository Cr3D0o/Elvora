//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and Grand
//! Theft Auto VI's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//! Pipelines a draw waits for go ahead of those started early (at the
//! title's creation, because an earlier run drew them).
//!
//! Compute dispatches are not dropped that way: they wait for their
//! pipelines, which go first (`schedule`), since compute work feeds what
//! later frames build on (a first world frame that lost 36 to 102 of them
//! left GTA VI's interiors nearly black for the rest of a run).
//!
//! shortcut: the budget (half a second of waiting per title frame) is a
//! guess; a draw the title makes only once and whose pipeline takes longer
//! is lost.
//!
//! How many workers ([`pool`]): the host's compiler runs one compile per
//! request, each on a core of its own (Metal's `MTLCompilerService`: on
//! our fork, 8 workers kept it at ~650 % of a core while the other cores
//! of an M5 Max idled and GTA VI's first world frame stood for minutes
//! behind 3,385 cold pipelines of 1.8 s each). `VICTORY_PIPELINE_POOL=auto`
//! sizes the pool from the Mac's cores: all but two while the title loads
//! or its frame stands ([`Phase`]), and as before while it plays, when the
//! workers beyond those take only pipelines a draw or dispatch waits for.
//!
//! `VICTORY_PIPELINE_AHEAD=1`: a pipeline the title sets on a list is
//! started when the title records the call, ahead of the early starts,
//! instead of when the list's translation reaches its first draw
//! ([`ahead`]). A deferred list (`VICTORY_DEFER_RECORD`) is recorded whole
//! and translated later, call by call: its compute dispatches wait for
//! their pipelines one after the other, each for a whole compile, while
//! the other workers make early starts nobody waits for yet (on our fork,
//! one GTA VI list of 1,361 calls stood 500 s in `ExecuteIndirect`).
//! Started at the record, the list's pipelines are made side by side
//! before and while it is translated; no draw or dispatch is dropped that
//! was not before.
//!
//! The ahead queue is bounded by `VICTORY_PIPELINE_AHEAD_MAX` (2048 by
//! default, 1 to 8192): when it is full, a title-set pipeline is skipped
//! rather than delaying the draw that later waits for it. A pipeline the
//! pre-build already put in the host library is not queued at all. While a
//! `VICTORY_PIPELINE_AHEAD_PAUSE_FILE` exists, no new ahead job is admitted
//! and workers take only requested work; Elvora writes that file when macOS
//! reports memory pressure. `pipeline ahead summary` reports what actually
//! started, completed, failed, was reused or skipped, and what first uses
//! waited for.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline, TargetFormats};
use super::schedule::{
    COMPUTE_BUDGET, Lane, PriorityQueue, WaitBudgets, lane_for, sync_compute_enabled,
};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    /// Compute pipeline eligible for priority queueing and bounded cold wait.
    compute: bool,
    /// When a worker began compiling this pipeline.
    making_since: OnceLock<Instant>,
    /// One-shot diagnostic latches for compute wait timeouts.
    compute_dropped: AtomicBool,
    compute_given_up: AtomicBool,
    queued: AtomicBool,
    /// Whether it went into a requested-work queue ahead of early pre-warms,
    /// and whether a worker took it (it may be in both queues).
    now: AtomicBool,
    taken: AtomicBool,
    /// Whether it went into the lane of pipelines the title set on a list
    /// ([`ahead`]), and whether it was admitted once for that lane. The
    /// admitted flag is what the bounded queue counts; duplicate queue
    /// entries never reserve or release a second slot.
    soon: AtomicBool,
    ahead_admitted: AtomicBool,
    ahead_started: AtomicBool,
    ahead_counted: AtomicBool,
    ahead_reused: AtomicBool,
    /// One-shot latches for a pipeline refused admission once, so repeated
    /// `SetPipelineState` calls do not inflate the skipped/paused counters.
    ahead_skipped: AtomicBool,
    ahead_paused: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// A runtime policy that permanently omits this title pipeline before
    /// any early or first-use queue can start it.
    compile_omission: Option<CompileOmission>,
    refusal: OnceLock<(&'static str, Option<i32>)>,
    #[cfg(feature = "diagnostics")]
    pub(super) skipped_shader: Option<String>,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw has used it yet.
    pub(crate) key: String,
    used: AtomicBool,
    /// The formats its state declares for what a draw draws into (zeros
    /// without a graphics state).
    pub(crate) formats: TargetFormats,
    /// The same shaders and state for other formats, bound at a draw
    /// ([`for_formats`]): a chain from the title's pipeline, one link per
    /// set of formats met, never shortened.
    variant: OnceLock<Arc<Pending>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompileOmission {
    BuilderDisabled,
    RayPassSkipped,
}

static LOGGED_COMPILE_OMISSION: AtomicU64 = AtomicU64::new(0);

fn log_compile_omission(omission: CompileOmission) {
    let bit = match omission {
        CompileOmission::BuilderDisabled => 1,
        CompileOmission::RayPassSkipped => 2,
    };
    if LOGGED_COMPILE_OMISSION.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::info!(
            reason = omission.label(),
            "runtime pipeline compile omission enabled"
        );
    }
}

impl CompileOmission {
    fn label(self) -> &'static str {
        match self {
            Self::BuilderDisabled => "BVH builder disabled",
            Self::RayPassSkipped => "selected ray pass skipped while BVH builder disabled",
        }
    }
}

/// The ray skip is permanent only when the process-immutable builder switch
/// is off. A per-frame `builder::runs()` result is not sufficient here.
pub(crate) fn compile_omission(
    builder_pipeline: bool,
    ambient_role: u8,
    ray_pass: u8,
    builder_asked: bool,
) -> Option<CompileOmission> {
    if builder_asked {
        None
    } else if builder_pipeline {
        Some(CompileOmission::BuilderDisabled)
    } else if ambient_role == 0 && ray_pass != 0 {
        Some(CompileOmission::RayPassSkipped)
    } else {
        None
    }
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Box<GraphicsState>>,
        #[cfg(feature = "diagnostics")] skip_hashes: &[String],
    ) -> Pending {
        let key = key(&shaders, graphics.as_deref());
        #[cfg(feature = "diagnostics")]
        log("created", &key, || {
            let state = graphics.as_ref().map(|g| g.describe()).unwrap_or_default();
            format!("{shaders:?}\t{state}")
        });
        #[cfg(feature = "diagnostics")]
        let skipped_shader = super::skipped_shader(&shaders, skip_hashes).map(str::to_owned);
        let policy_filtered = shaders.iter().any(|shader| {
            if super::super::pipeline_filter::reason(&shader.full_hash).is_some() {
                super::super::pipeline_filter::note_match(&shader.full_hash);
                true
            } else {
                false
            }
        });
        let made = OnceLock::new();
        // Publish the completed result before the pipeline can be queued.
        #[cfg(feature = "diagnostics")]
        let omitted = policy_filtered || skipped_shader.is_some();
        #[cfg(not(feature = "diagnostics"))]
        let omitted = policy_filtered;
        if omitted {
            let _ = made.set(None);
        }
        let compute = graphics.is_none()
            && shaders.first().is_some_and(|s| s.stage == "compute")
            && sync_compute_enabled();
        Pending {
            formats: graphics.as_ref().map_or([0; 9], |g| g.formats()),
            variant: OnceLock::new(),
            key,
            shaders,
            graphics,
            compute,
            making_since: OnceLock::new(),
            compute_dropped: AtomicBool::new(false),
            compute_given_up: AtomicBool::new(false),
            queued: AtomicBool::new(false),
            now: AtomicBool::new(false),
            taken: AtomicBool::new(false),
            soon: AtomicBool::new(false),
            ahead_admitted: AtomicBool::new(false),
            ahead_started: AtomicBool::new(false),
            ahead_counted: AtomicBool::new(false),
            ahead_reused: AtomicBool::new(false),
            ahead_skipped: AtomicBool::new(false),
            ahead_paused: AtomicBool::new(false),
            made,
            compile_omission: None,
            refusal: OnceLock::new(),
            #[cfg(feature = "diagnostics")]
            skipped_shader,
            used: AtomicBool::new(false),
        }
    }

    /// Marks this not-yet-published pipeline as permanently omitted before
    /// any caller can queue it.
    pub(crate) fn with_compile_omission(mut self, omission: CompileOmission) -> Self {
        let _ = self.made.set(None);
        self.compile_omission = Some(omission);
        log_compile_omission(omission);
        self
    }

    fn make(&self) {
        // A promised ahead slot is released when work actually starts, not
        // when it was queued; a queued job that never starts must not leak a
        // slot. Counters are one-shot even if another lane calls `make` too.
        let ahead = self.ahead_admitted.load(Ordering::Relaxed);
        if ahead && !self.ahead_started.swap(true, Ordering::Relaxed) {
            AHEAD_STARTED.fetch_add(1, Ordering::Relaxed);
            release_ahead_slot();
        }
        self.making_since.get_or_init(Instant::now);
        let made = self.made.get_or_init(|| {
            let (started, cpu) = (Instant::now(), super::thread_cpu());
            let made =
                HostPipeline::new(&self.shaders, self.graphics.as_deref(), |reason, code| {
                    let _ = self.refusal.set((reason, code));
                });
            #[cfg(feature = "diagnostics")]
            log_built(&self.key);
            let (user, kernel) = super::thread_cpu_since(cpu);
            tracing::debug!(
                shaders = ?self.shaders,
                ms = started.elapsed().as_millis() as u64,
                user_ms = user,
                kernel_ms = kernel,
                "pipeline made"
            );
            made
        });
        if ahead && !self.ahead_counted.swap(true, Ordering::Relaxed) {
            if made.is_some() {
                AHEAD_COMPLETED.fetch_add(1, Ordering::Relaxed);
            } else {
                AHEAD_FAILED.fetch_add(1, Ordering::Relaxed);
            }
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// What identifies a title pipeline across runs: its shader containers
/// and graphics state.
pub(crate) fn key(shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>) -> String {
    let mut key = blake3::Hasher::new();
    for s in shaders {
        key.update(s.stage.as_bytes());
        key.update(s.hash.as_bytes());
    }
    key.update(
        graphics
            .map(|g| g.describe())
            .unwrap_or_default()
            .as_bytes(),
    );
    key.finalize().to_hex()[..32].to_owned()
}

/// Why a draw lacks a host pipeline (diagnostics, or `VICTORY_DROP_WHY=1`):
/// skipped shader, still building, a recorded refusal (with optional HRESULT
/// and shader list), or the shaders that failed to translate. `None` if it
/// has one.
pub(crate) fn missing(p: &Pending) -> Option<String> {
    #[cfg(feature = "diagnostics")]
    if let Some(hash) = p.skipped_shader.as_deref() {
        return Some(format!("skipped shader {hash}"));
    }
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            if let Some(&(reason, code)) = p.refusal.get() {
                return Some(match code {
                    Some(code) => format!("{reason} ({code:#010x}) {:?}", p.shaders),
                    None if p.shaders.is_empty() => reason.to_owned(),
                    None => format!("{reason} {:?}", p.shaders),
                });
            }
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Logs the library name of the host pipeline this thread just made or
/// loaded for `key` (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn log_built(key: &str) {
    if let Some((name, loaded)) = super::library::LAST.take() {
        log("built", key, || {
            format!("{name}\t{}", if loaded { "loaded" } else { "made" })
        });
    }
}

/// `VICTORY_PIPELINE_LOG=<file>` (diagnostics): a line per title pipeline
/// key created (`created`, its shaders, its state as described) and first
/// drawn or dispatched with (`used`), and its host pipeline's library name
/// once made or loaded (`built`, also from the pre-build), to compare what
/// a run creates with what the pre-build makes.
#[cfg(feature = "diagnostics")]
fn log(what: &str, key: &str, rest: impl FnOnce() -> String) {
    use std::collections::HashSet;
    use std::io::Write;
    static LOG: Mutex<Option<(std::fs::File, HashSet<String>)>> = Mutex::new(None);
    static PATH: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();
    let Some(path) = PATH.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_LOG")) else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if log.is_none() {
        *log = std::fs::File::create(path)
            .ok()
            .map(|f| (f, HashSet::new()));
    }
    let Some((file, seen)) = log.as_mut() else {
        return;
    };
    if seen.insert(format!("{what} {key}")) {
        let _ = writeln!(file, "{what}\t{key}\t{}", rest());
    }
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Per-frame graphics and compute wait budgets.
static BUDGETS: std::sync::LazyLock<WaitBudgets> = std::sync::LazyLock::new(WaitBudgets::new);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// A first use that had to queue and wait for its pipeline.
static FIRST_USE_COLD: AtomicU64 = AtomicU64::new(0);
static FIRST_USE_WAITS: AtomicU64 = AtomicU64::new(0);
static FIRST_USE_WAIT_MS: AtomicU64 = AtomicU64::new(0);
/// First uses of pipelines that had been admitted to the ahead lane: one
/// already ready (no wait), and one that still had to wait.
static AHEAD_FIRST_USE_READY: AtomicU64 = AtomicU64::new(0);
static AHEAD_FIRST_USE_WAITS: AtomicU64 = AtomicU64::new(0);
static AHEAD_FIRST_USE_WAIT_MS: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.compile_omission.is_some() {
        return None;
    }
    // Listed for an early start in later runs from its first use, made or
    // not: one a run never got made is the one it should start early.
    // Read first: every draw of every title thread asks, and a swap would
    // write the line each time.
    let first = !p.used.swap(true, Ordering::Relaxed);
    if first {
        super::library::note_used(&p.key);
        #[cfg(feature = "diagnostics")]
        log("used", &p.key, String::new);
    }
    if p.made.get().is_none() {
        let started = Instant::now();
        start(p, true);
        wait(p, crate::frame::current());
        // Only the first use is a cold-use measurement. Later calls from the
        // same draw must not make one missing pipeline look like many.
        if first {
            FIRST_USE_COLD.fetch_add(1, Ordering::Relaxed);
            FIRST_USE_WAITS.fetch_add(1, Ordering::Relaxed);
            FIRST_USE_WAIT_MS.fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
            if p.ahead_admitted.load(Ordering::Relaxed) {
                AHEAD_FIRST_USE_WAITS.fetch_add(1, Ordering::Relaxed);
                AHEAD_FIRST_USE_WAIT_MS
                    .fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
            }
        }
    } else if first && p.ahead_admitted.load(Ordering::Relaxed) {
        AHEAD_FIRST_USE_READY.fetch_add(1, Ordering::Relaxed);
    }
    p.made.get()?.as_ref()
}

/// Pipelines made again for the formats bound at a draw, since the start.
static VARIANTS: AtomicU64 = AtomicU64::new(0);

/// Whether a draw into views of other formats than its pipeline declares
/// gets a host pipeline for those formats ([`for_formats`]). On by
/// default; `VICTORY_TARGET_VARIANTS=0` sends such a draw to the host with
/// the title's pipeline, as before.
fn variants_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TARGET_VARIANTS").is_none_or(|v| v != "0"))
}

/// The host pipeline for a draw with `p` into views of the formats
/// `bound`, which `p` does not declare (`host::formats_differ`).
#[cold]
pub(crate) fn for_formats<'a>(
    p: &'a Arc<Pending>,
    bound: &TargetFormats,
) -> Option<&'a HostPipeline> {
    match p.graphics.as_deref() {
        Some(g) if variants_on() => {
            ready(variant(p, g, &super::host::formats_for(&p.formats, bound)))
        }
        _ => ready(p),
    }
}

fn variant<'a>(p: &'a Arc<Pending>, g: &GraphicsState, bound: &TargetFormats) -> &'a Arc<Pending> {
    if p.compile_omission.is_some() {
        return p;
    }
    let mut at = p;
    for _ in 0..64 {
        let next = at.variant.get_or_init(|| {
            let so_far = VARIANTS.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::info!(
                pipeline = ?p.shaders,
                declared = ?p.formats,
                bound = ?bound,
                so_far,
                "a pipeline is made again for the render target formats bound at its draw (VICTORY_TARGET_VARIANTS=0 disables)"
            );
            Arc::new(Pending::new(
                p.shaders.clone(),
                Some(Box::new(g.with_formats(bound))),
                #[cfg(feature = "diagnostics")]
                &[],
            ))
        });
        if next.formats == *bound {
            return next;
        }
        at = next;
    }
    p
}

/// Starts making `p` now, without waiting for it.
pub(crate) fn begin(p: &Arc<Pending>) {
    if p.compile_omission.is_none() && !p.shaders.is_empty() {
        start(p, false);
    }
}

/// Pipelines admitted to the ahead lane ([`ahead`]); the old
/// `started_when_set` counted this. The summary uses [`AHEAD_STARTED`] for
/// actual compilation starts.
static AHEAD: AtomicU64 = AtomicU64::new(0);
static AHEAD_STARTED: AtomicU64 = AtomicU64::new(0);
static AHEAD_COMPLETED: AtomicU64 = AtomicU64::new(0);
static AHEAD_FAILED: AtomicU64 = AtomicU64::new(0);
static AHEAD_REUSED: AtomicU64 = AtomicU64::new(0);
static AHEAD_SKIPPED: AtomicU64 = AtomicU64::new(0);
static AHEAD_PAUSED: AtomicU64 = AtomicU64::new(0);
/// Admitted ahead jobs that are queued or being made. A slot is reserved
/// when the job is admitted and released when a worker starts it.
static AHEAD_WAITING: AtomicU64 = AtomicU64::new(0);

/// Test-only override for `ahead_on`, whose real switch is read once per
/// process. No other pipeline test calls `ahead`, so this latch is private
/// to [`an_ahead_job_is_admitted_started_and_counted_once`].
#[cfg(test)]
static AHEAD_TEST_FORCE: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
fn force_ahead_for_test(on: bool) {
    AHEAD_TEST_FORCE.store(on, Ordering::Relaxed);
}

/// The bounded ahead queue's admitted-but-not-started jobs, or a skipped
/// admission. A pure form of the decision so the safety limits are testable
/// without touching a device or the filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AheadAdmission {
    Admit,
    Paused,
    Full,
}

fn ahead_admission(paused: bool, waiting: u64, limit: u64) -> AheadAdmission {
    if paused {
        AheadAdmission::Paused
    } else if waiting >= limit {
        AheadAdmission::Full
    } else {
        AheadAdmission::Admit
    }
}

/// `VICTORY_PIPELINE_AHEAD=1`.
pub(crate) fn ahead_on() -> bool {
    #[cfg(test)]
    if AHEAD_TEST_FORCE.load(Ordering::Relaxed) {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_PIPELINE_AHEAD");
        if on {
            tracing::info!(
                queue_limit = ahead_max(),
                "VICTORY_PIPELINE_AHEAD: a pipeline is started when the title sets it on a list, \
                 ahead of the early starts, not when the list's translation reaches its first draw"
            );
        }
        on
    })
}

/// The most ahead jobs that may be queued or in the making, from
/// `VICTORY_PIPELINE_AHEAD_MAX`; a missing or unreadable value is 2048 and
/// an explicit value is clamped to 1..=8192.
fn ahead_max() -> u64 {
    static MAX: OnceLock<u64> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("VICTORY_PIPELINE_AHEAD_MAX")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(2_048)
            .clamp(1, 8_192)
    })
}

/// An optional Windows-visible marker Elvora creates while macOS reports
/// memory pressure. It is only a path here; a missing file is normal.
fn ahead_pause_path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        std::env::var_os("VICTORY_PIPELINE_AHEAD_PAUSE_FILE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    })
    .as_ref()
}

fn ahead_pause_configured() -> bool {
    ahead_pause_path().is_some()
}

/// Whether ahead work is paused, cached for 100 ms so a title's
/// `SetPipelineState` does not stat the marker on every call.
fn ahead_paused() -> bool {
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    static LAST: AtomicBool = AtomicBool::new(false);
    let Some(path) = ahead_pause_path() else {
        return false;
    };
    let now = Instant::now();
    let Ok(mut cache) = CACHE.try_lock() else {
        return LAST.load(Ordering::Relaxed);
    };
    if let Some((at, paused)) = *cache
        && now.duration_since(at) < Duration::from_millis(100)
    {
        return paused;
    }
    let paused = path.exists();
    *cache = Some((now, paused));
    LAST.store(paused, Ordering::Relaxed);
    paused
}

fn reserve_ahead_slot() -> bool {
    let limit = ahead_max();
    AHEAD_WAITING
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |waiting| {
            (waiting < limit).then_some(waiting + 1)
        })
        .is_ok()
}

fn release_ahead_slot() {
    let previous = AHEAD_WAITING.fetch_sub(1, Ordering::Relaxed);
    debug_assert!(previous > 0, "an ahead slot was released twice");
}

/// Claims the one ahead admission `p` may have. A duplicate returns false
/// without reserving a second queue slot.
fn reserve_ahead(p: &Pending) -> bool {
    if p.ahead_admitted.swap(true, Ordering::Relaxed) {
        return false;
    }
    if reserve_ahead_slot() {
        return true;
    }
    p.ahead_admitted.store(false, Ordering::Relaxed);
    false
}

/// Logs one bounded, parseable summary. Called when the workers drain and
/// when the library is saved; never per pipeline.
pub(crate) fn log_ahead_summary() {
    if !ahead_on() {
        return;
    }
    tracing::info!(
        admitted = AHEAD.load(Ordering::Relaxed),
        started = AHEAD_STARTED.load(Ordering::Relaxed),
        completed = AHEAD_COMPLETED.load(Ordering::Relaxed),
        failed = AHEAD_FAILED.load(Ordering::Relaxed),
        reused = AHEAD_REUSED.load(Ordering::Relaxed),
        skipped = AHEAD_SKIPPED.load(Ordering::Relaxed),
        paused = AHEAD_PAUSED.load(Ordering::Relaxed),
        pending = AHEAD_WAITING.load(Ordering::Relaxed),
        queue_limit = ahead_max(),
        first_use_cold = FIRST_USE_COLD.load(Ordering::Relaxed),
        first_use_waits = FIRST_USE_WAITS.load(Ordering::Relaxed),
        first_use_wait_ms = FIRST_USE_WAIT_MS.load(Ordering::Relaxed),
        ahead_first_use_ready = AHEAD_FIRST_USE_READY.load(Ordering::Relaxed),
        ahead_first_use_waits = AHEAD_FIRST_USE_WAITS.load(Ordering::Relaxed),
        ahead_first_use_wait_ms = AHEAD_FIRST_USE_WAIT_MS.load(Ordering::Relaxed),
        "pipeline ahead summary"
    );
}

/// The title set `p` on a list (`SetPipelineState`): with
/// `VICTORY_PIPELINE_AHEAD=1` it is started now, without waiting for it,
/// behind the pipelines a draw or dispatch waits for and ahead of the early
/// starts ([`Lane::Soon`]). Nothing is dropped or waited for differently:
/// the draw or dispatch that comes asks as before ([`ready`]), which puts
/// its pipeline ahead in its own lane if no worker has taken it yet, and a
/// pipeline waited for is never behind one started here.
pub(crate) fn ahead(p: &Arc<Pending>) {
    if p.made.get().is_some()
        || p.soon.load(Ordering::Relaxed)
        || p.now.load(Ordering::Relaxed)
        || !ahead_on()
    {
        return;
    }
    if p.compile_omission.is_some() || p.shaders.is_empty() {
        return;
    }
    // A host-library hit is already prepared: queueing it would only occupy
    // a worker and a bounded slot. The fast set deliberately never waits on
    // a library save.
    if super::library::prebuilt(&p.key) {
        if !p.ahead_reused.swap(true, Ordering::Relaxed) {
            AHEAD_REUSED.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    match ahead_admission(
        ahead_paused(),
        AHEAD_WAITING.load(Ordering::Relaxed),
        ahead_max(),
    ) {
        AheadAdmission::Paused => {
            if !p.ahead_paused.swap(true, Ordering::Relaxed) {
                AHEAD_PAUSED.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        AheadAdmission::Full => {
            if !p.ahead_skipped.swap(true, Ordering::Relaxed) {
                AHEAD_SKIPPED.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        AheadAdmission::Admit => {}
    }
    if !reserve_ahead(p) {
        return;
    }
    if !enqueue_soon(p) {
        // Lost a race with another lane: the pipeline did not enter the
        // ahead queue, so its reserved slot goes back.
        p.ahead_admitted.store(false, Ordering::Relaxed);
        release_ahead_slot();
        return;
    }
    AHEAD.fetch_add(1, Ordering::Relaxed);
    queue(p.clone(), Lane::Soon);
}

/// Whether `p` goes into [`Lane::Soon`] now: once, unless a worker has
/// taken it or a draw waits for it already.
fn enqueue_soon(p: &Pending) -> bool {
    if p.soon.swap(true, Ordering::Relaxed) {
        return false;
    }
    let first = !p.queued.swap(true, Ordering::Relaxed);
    if first {
        PEAK.fetch_max(
            WAITING.fetch_add(1, Ordering::Relaxed) + 1,
            Ordering::Relaxed,
        );
    }
    first || !p.taken.load(Ordering::Relaxed) && !p.now.load(Ordering::Relaxed)
}

/// Whether `p`'s host pipeline is made (`Some(true)`), refused or not
/// translated (`Some(false)`), or not yet (`None`); never waits.
pub(crate) fn state(p: &Pending) -> Option<bool> {
    p.made.get().map(Option::is_some)
}

/// Queues `p` for the workers: once, and once more ahead of the early
/// starts if a draw or dispatch waits for it (`now`) while it is still queued.
fn start(p: &Arc<Pending>, now: bool) {
    if p.compile_omission.is_some() {
        return;
    }
    if let Some(lane) = enqueue(p, now) {
        queue(p.clone(), lane);
    }
}

/// Which lane `p` goes into now, if any.
fn enqueue(p: &Pending, now: bool) -> Option<Lane> {
    let first = !p.queued.swap(true, Ordering::Relaxed);
    if first {
        PEAK.fetch_max(
            WAITING.fetch_add(1, Ordering::Relaxed) + 1,
            Ordering::Relaxed,
        );
    }
    let ahead = now && !p.now.swap(true, Ordering::Relaxed);
    (first || ahead && !p.taken.load(Ordering::Relaxed)).then(|| lane_for(ahead, p.compute))
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it).
pub(crate) fn early(p: &Arc<Pending>) {
    if p.compile_omission.is_some() {
        return;
    }
    super::library::note_created(&p.key);
    if p.made.get().is_none() && !p.shaders.is_empty() && super::library::wanted_early(&p.key) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, false);
    }
}

/// Waits for `p` while frame `frame` has budget left. Compute pipelines with
/// `VICTORY_SYNC_COMPUTE_PSO` enabled wait until they are made (unless the
/// compiler stalls on one, or `VICTORY_COMPUTE_FRAME_BUDGET` bounds the
/// frame's compute waits), so a cold frame does not lose title compute work
/// that later frames build on.
fn wait(p: &Pending, frame: u64) {
    /// A compute wait this long is reported.
    const LONG_COMPUTE_WAIT: Duration = Duration::from_millis(500);
    /// Compute waits that long, since the start.
    static LONG_COMPUTE_WAITS: AtomicU64 = AtomicU64::new(0);
    let outcome = BUDGETS.wait_for(
        frame,
        p.compute,
        || {
            p.making_since
                .get()
                .map_or(Duration::ZERO, Instant::elapsed)
        },
        || p.made.get().is_some(),
        &DONE,
    );
    if outcome.compute_timed_out && !p.compute_dropped.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            shaders = ?p.shaders,
            frame,
            waited_ms = outcome.waited.as_millis() as u64,
            budget_secs = COMPUTE_BUDGET.as_secs(),
            "compute dispatch dropped: pipeline was not ready within the compute wait budget"
        );
    }
    if outcome.used_compute_budget && outcome.ready && outcome.waited >= LONG_COMPUTE_WAIT {
        let n = LONG_COMPUTE_WAITS.fetch_add(1, Ordering::Relaxed);
        if n < 64 || n.is_power_of_two() {
            tracing::info!(
                shaders = ?p.shaders,
                frame,
                waited_ms = outcome.waited.as_millis() as u64,
                "a compute dispatch waited for its cold pipeline (not dropped)"
            );
        }
    }
    if outcome.pipeline_timed_out && !p.compute_given_up.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            shaders = ?p.shaders,
            budget_secs = COMPUTE_BUDGET.as_secs(),
            "compute pipeline exceeded per-pipeline wait budget; falling back to the normal frame budget"
        );
    }
}

/// How many workers make pipelines while the title plays, and while it
/// loads or its frame stands ([`Phase`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pool {
    pub(crate) play: usize,
    pub(crate) loading: usize,
}

/// The pool's sizes for `logical` processors. While the title plays: half
/// of them, 2 to 8, as ever. While it loads: the same, unless
/// `VICTORY_PIPELINE_POOL` asks for more:
///
/// - `auto` (or `1`): all but two. The compiles run in the host's compiler
///   service, one core each; two cores stay for the title's loading
///   threads and our own. (A Mac's processors are its cores: Apple silicon
///   runs one thread per core, and Wine reports them as they are.)
/// - `<n>`: that many while loading; `<n>/<m>`: and `<m>` while playing.
///
/// Never fewer while loading than while playing; 64 at most.
pub(crate) fn sizes(pool: Option<&str>, logical: usize) -> Pool {
    let play = (logical / 2).clamp(2, 8);
    let number = |v: &str| v.trim().parse::<usize>().ok().filter(|&n| n > 0);
    let (play, loading) = match pool.map(str::trim) {
        Some("auto" | "1") => (play, logical.saturating_sub(2)),
        Some(v) => match v.split_once('/') {
            Some((l, p)) => match (number(l), number(p)) {
                (Some(l), Some(p)) => (p, l),
                _ => (play, play),
            },
            None => (play, number(v).filter(|_| v != "0").unwrap_or(play)),
        },
        None => (play, play),
    };
    let play = play.clamp(1, 64);
    Pool {
        play,
        loading: loading.clamp(play, 64),
    }
}

/// [`sizes`] of this process.
fn pool() -> Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    *POOL.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(2, |n| n.get());
        let pool = sizes(
            std::env::var("VICTORY_PIPELINE_POOL").ok().as_deref(),
            logical,
        );
        if pool.loading != pool.play {
            tracing::info!(
                loading = pool.loading,
                playing = pool.play,
                logical,
                "VICTORY_PIPELINE_POOL: more pipeline workers while the title loads or its frame \
                 stands; while it plays, those beyond the playing count take only pipelines a \
                 draw or dispatch waits for"
            );
        }
        pool
    })
}

/// Whether the title loads or plays, from what it presents and draws: the
/// frames begun and the draws run on the host, looked at every
/// [`Phase::EVERY`] at most.
pub(crate) struct Phase {
    /// When and at which frame and draw counts the last look was.
    at: Instant,
    frame: u64,
    drawn: u64,
    /// When a frame last began.
    frame_at: Instant,
    loading: bool,
}

impl Phase {
    const EVERY: Duration = Duration::from_millis(250);
    /// No frame for this long: the frame stands (loading, or a frame that
    /// waits for its pipelines).
    const STANDS: Duration = Duration::from_secs(1);
    /// Fewer draws a frame than this is a loading screen or a menu (GTA
    /// VI's: 1 to 12; its world: thousands).
    const FEW_DRAWS: u64 = 64;

    pub(crate) fn new(now: Instant, frame: u64, drawn: u64) -> Phase {
        Phase {
            at: now,
            frame,
            drawn,
            frame_at: now,
            loading: true,
        }
    }

    /// Looks again at `now`, with the frames begun and draws run so far.
    pub(crate) fn look(&mut self, now: Instant, frame: u64, drawn: u64) -> bool {
        if now.duration_since(self.at) < Self::EVERY {
            return self.loading;
        }
        let frames = frame.saturating_sub(self.frame);
        let draws = drawn.saturating_sub(self.drawn);
        if let Some(per_frame) = draws.checked_div(frames) {
            self.frame_at = now;
            self.loading = per_frame < Self::FEW_DRAWS;
        } else if now.duration_since(self.frame_at) >= Self::STANDS {
            self.loading = true;
        }
        (self.at, self.frame, self.drawn) = (now, frame, drawn);
        self.loading
    }
}

/// Whether the title loads (or its frame stands) rather than plays.
fn loading() -> bool {
    static PHASE: Mutex<Option<Phase>> = Mutex::new(None);
    /// The last answer, for the callers that find the lock held.
    static LOADING: AtomicBool = AtomicBool::new(true);
    let Ok(mut phase) = PHASE.try_lock() else {
        return LOADING.load(Ordering::Relaxed);
    };
    let (now, frame, drawn) = (Instant::now(), crate::frame::current(), drawn());
    let loading = phase
        .get_or_insert_with(|| Phase::new(now, frame, drawn))
        .look(now, frame, drawn);
    LOADING.store(loading, Ordering::Relaxed);
    loading
}

#[cfg(windows)]
fn drawn() -> u64 {
    crate::draw::drawn()
}

#[cfg(not(windows))]
fn drawn() -> u64 {
    0
}

/// Pipelines for the workers: requested compute first, then requested
/// graphics, then early pre-warms.
static QUEUES: (Mutex<PriorityQueue<Arc<Pending>>>, Condvar) =
    (Mutex::new(PriorityQueue::new()), Condvar::new());

/// Hands `p` to the workers ([`pool`]), started on first use.
fn queue(p: Arc<Pending>, lane: Lane) {
    static WORKERS: OnceLock<usize> = OnceLock::new();
    let workers = *WORKERS.get_or_init(|| {
        let pool = pool();
        (0..pool.loading)
            .filter(|&i| {
                // Those beyond the playing count: any pipeline while the
                // title loads, only those waited for while it plays.
                let extra = i >= pool.play;
                let spawned = std::thread::Builder::new()
                    .name(format!("victory-pipelines-{i}"))
                    .spawn(move || work(extra));
                if let Err(e) = &spawned {
                    tracing::warn!(error = %e, "no pipeline worker");
                }
                spawned.is_ok()
            })
            .count()
    });
    if workers == 0 {
        // No worker: made here instead.
        if !p.taken.swap(true, Ordering::Relaxed) {
            p.make();
            WAITING.fetch_sub(1, Ordering::Relaxed);
        }
        return;
    }
    let (lock, work) = &QUEUES;
    lock.lock().unwrap_or_else(|e| e.into_inner()).push(lane, p);
    work.notify_one();
    if pool().loading > pool().play {
        EXTRA.notify_one();
    }
}

/// Wakes the workers beyond the playing count ([`pool`]), which wait apart
/// from the others: one of them woken for a pipeline it may not take now
/// would have used up the wake of a worker that may.
static EXTRA: Condvar = Condvar::new();

/// A worker: makes queued pipelines, those draws wait for first, and saves
/// the cache when idle (first uses of pipelines made before). An `extra`
/// one ([`pool`]) takes only pipelines waited for or set on a list while
/// the title plays.
fn work(extra: bool) {
    // Below the title's own threads (loading, recording).
    // SAFETY: a plain call on our own thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let (lock, work) = &QUEUES;
    loop {
        let p = {
            let mut queues = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let paused = ahead_paused();
                let next = if paused {
                    // Memory pressure parks every unrequested compile. A
                    // draw or dispatch that is waiting still gets its
                    // pipeline, so first-use behaviour does not change.
                    queues.pop_waited()
                } else if extra && !loading() {
                    queues.pop_requested()
                } else {
                    queues.pop()
                };
                if let Some(p) = next {
                    break p;
                }
                if extra {
                    // Looks again soon: the title may have gone back to
                    // loading with early starts still queued.
                    queues = EXTRA
                        .wait_timeout(queues, Duration::from_millis(500))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                    continue;
                }
                let wake = if ahead_pause_configured() {
                    // The marker can disappear without notifying the
                    // workers; a one-second look resumes with little CPU.
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(20)
                };
                let (held, waited) = work
                    .wait_timeout(queues, wake)
                    .unwrap_or_else(|e| e.into_inner());
                queues = held;
                if waited.timed_out() {
                    drop(queues);
                    super::library::save(false);
                    queues = lock.lock().unwrap_or_else(|e| e.into_inner());
                }
            }
        };
        if p.taken.swap(true, Ordering::Relaxed) {
            continue; // its other queue entry
        }
        p.make();
        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
            drained();
        } else {
            super::library::save(false);
        }
    }
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if AHEAD.load(Ordering::Relaxed) > 0 {
        log_ahead_summary();
    }
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            admitted_when_set = AHEAD.load(Ordering::Relaxed),
            started_when_set = AHEAD_STARTED.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_omission_requires_builder_to_be_permanently_disabled() {
        use CompileOmission::*;
        let cases = [
            (true, 0, 0, false, Some(BuilderDisabled)),
            (false, 0, 1, false, Some(RayPassSkipped)),
            (false, 0, 0, false, None),
            (false, 1, 1, false, None),
            (false, 0, 1, true, None),
            (true, 0, 0, true, None),
        ];
        for (builder, ambient, ray, asked, expected) in cases {
            assert_eq!(compile_omission(builder, ambient, ray, asked), expected);
        }
    }

    /// An early start is queued once; a draw or compute dispatch waiting for
    /// it puts it ahead in its lane, once, unless a worker has taken it.
    #[test]
    fn draws_go_ahead_of_early_starts() {
        let p = Pending::new(
            Vec::new(),
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        assert_eq!(enqueue(&p, false), Some(Lane::Early));
        assert_eq!(enqueue(&p, false), None);
        assert_eq!(enqueue(&p, true), Some(Lane::Graphics));
        assert_eq!(enqueue(&p, true), None);
        let q = Pending::new(
            Vec::new(),
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        assert_eq!(enqueue(&q, false), Some(Lane::Early));
        q.taken.store(true, Ordering::Relaxed);
        assert_eq!(enqueue(&q, true), None);
        let r = Pending::new(
            Vec::new(),
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        assert_eq!(enqueue(&r, true), Some(Lane::Graphics));
        assert_eq!(enqueue(&r, false), None);
        let mut cs = Pending::new(
            Vec::new(),
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        cs.compute = true;
        assert_eq!(enqueue(&cs, false), Some(Lane::Early));
        assert_eq!(enqueue(&cs, true), Some(Lane::Compute));
        assert_eq!(enqueue(&cs, true), None);
        // Counted as waiting by `enqueue`, never handed to a worker.
        WAITING.fetch_sub(4, Ordering::Relaxed);
    }

    /// The pool as before without `VICTORY_PIPELINE_POOL`; with it, all the
    /// Mac's cores but two while loading and the old count while playing.
    #[test]
    fn the_pool_is_sized_from_the_cores_only_when_asked() {
        let pool = |play, loading| Pool { play, loading };
        // As ever: half the logical processors, 2 to 8.
        assert_eq!(sizes(None, 18), pool(8, 8));
        assert_eq!(sizes(None, 10), pool(5, 5));
        assert_eq!(sizes(None, 2), pool(2, 2));
        assert_eq!(sizes(Some("0"), 18), pool(8, 8));
        assert_eq!(sizes(Some("nonsense"), 18), pool(8, 8));
        // auto: an M5 Max (6 Super + 12 Performance), an M4 (4 + 6), two.
        assert_eq!(sizes(Some("auto"), 18), pool(8, 16));
        assert_eq!(sizes(Some("1"), 10), pool(5, 8));
        assert_eq!(sizes(Some("auto"), 2), pool(2, 2));
        // Numbers: loading, or loading/playing; never fewer while loading;
        // 64 at most.
        assert_eq!(sizes(Some("12"), 18), pool(8, 12));
        assert_eq!(sizes(Some("14/6"), 18), pool(6, 14));
        assert_eq!(sizes(Some("4/6"), 18), pool(6, 6));
        assert_eq!(sizes(Some("900"), 18), pool(8, 64));
        assert_eq!(sizes(Some("x/6"), 18), pool(8, 8));
    }

    /// Loading until frames with many draws come; a frame that stands for a
    /// second is loading again; a loading screen's few draws are too.
    #[test]
    fn the_phase_follows_frames_and_draws() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut p = Phase::new(t0, 0, 0);
        assert!(p.look(at(100), 3, 30_000), "not looked at yet: as it began");
        // A loading screen: 30 frames a second, 12 draws each.
        assert!(p.look(at(300), 9, 108));
        assert!(p.look(at(600), 18, 216));
        // The world: thousands of draws a frame.
        assert!(!p.look(at(900), 27, 30_000));
        assert!(
            !p.look(at(1000), 28, 34_000),
            "within the interval: the last answer"
        );
        assert!(!p.look(at(1200), 36, 60_000));
        // The frame stands: still playing for a second, then loading.
        assert!(!p.look(at(1500), 36, 60_100));
        assert!(!p.look(at(2000), 36, 60_200));
        assert!(p.look(at(2300), 36, 60_300));
        assert!(p.look(at(9000), 36, 60_300));
        // Frames again.
        assert!(!p.look(at(9300), 40, 80_000));
    }

    /// A pipeline the title sets on a list goes into its lane once, also
    /// one queued for an early start; not one a draw waits for or a worker
    /// has taken; a draw that comes later still puts it ahead.
    #[test]
    fn a_pipeline_set_on_a_list_is_queued_once_behind_those_waited_for() {
        let new = || {
            Pending::new(
                Vec::new(),
                None,
                #[cfg(feature = "diagnostics")]
                &[],
            )
        };
        let p = new();
        assert!(enqueue_soon(&p));
        assert!(!enqueue_soon(&p));
        assert_eq!(enqueue(&p, true), Some(Lane::Graphics));
        let early = new();
        assert_eq!(enqueue(&early, false), Some(Lane::Early));
        assert!(enqueue_soon(&early));
        let taken = new();
        assert_eq!(enqueue(&taken, false), Some(Lane::Early));
        taken.taken.store(true, Ordering::Relaxed);
        assert!(!enqueue_soon(&taken));
        let waited = new();
        assert_eq!(enqueue(&waited, true), Some(Lane::Graphics));
        assert!(!enqueue_soon(&waited));
        // Counted as waiting by the first `enqueue` of each, never handed
        // to a worker.
        WAITING.fetch_sub(4, Ordering::Relaxed);
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(
            Vec::new(),
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        ));
        assert!(ready(&p).is_none());
        assert!(p.queued.load(Ordering::Relaxed));
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
        assert_eq!(missing(&p).as_deref(), Some("no vertex or mesh shader"));
    }

    #[test]
    fn missing_formats_static_refusal_driver_hresult_and_skipped_shader() {
        let shader = Arc::new(Shader {
            stage: "compute",
            hash: "abcdef0123456789".into(),
            full_hash: [0; 32],
            size: 4,
            container: std::sync::Mutex::new(vec![1, 2, 3, 4]),
            translated: OnceLock::new(),
            spilled: OnceLock::new(),
        });

        // 1. Driver refusal keeps HRESULT (hex) and shader identity.
        let driver = Pending::new(
            vec![shader.clone()],
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        driver
            .refusal
            .set(("compute pipeline refused", Some(0x80070057u32 as i32)))
            .unwrap();
        assert_eq!(missing(&driver).as_deref(), Some("being made"));
        assert!(driver.made.set(None).is_ok());
        assert_eq!(
            missing(&driver).as_deref(),
            Some("compute pipeline refused (0x80070057) [compute abcdef0123456789]")
        );

        // 2. Static refusal with shaders includes reason and shader list; without shaders keeps bare reason.
        let static_with = Pending::new(
            vec![shader.clone()],
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        static_with
            .refusal
            .set((
                "the host GPU has no 64-bit atomics on typed heap resources",
                None,
            ))
            .unwrap();
        assert!(static_with.made.set(None).is_ok());
        assert_eq!(
            missing(&static_with).as_deref(),
            Some(
                "the host GPU has no 64-bit atomics on typed heap resources [compute abcdef0123456789]"
            )
        );

        let static_empty = Pending::new(
            Vec::new(),
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        static_empty
            .refusal
            .set(("no vertex or mesh shader", None))
            .unwrap();
        assert!(static_empty.made.set(None).is_ok());
        assert_eq!(
            missing(&static_empty).as_deref(),
            Some("no vertex or mesh shader")
        );

        // 3. Skipped shader keeps its dedicated label.
        #[cfg(feature = "diagnostics")]
        {
            let hashes = crate::pipeline::parse_skip_hashes("ABCDEF0123456789");
            let skipped = Pending::new(vec![shader], None, &hashes);
            assert_eq!(
                missing(&skipped).as_deref(),
                Some("skipped shader abcdef0123456789")
            );
        }
        #[cfg(not(feature = "diagnostics"))]
        drop(shader);
    }

    #[test]
    fn a_pipeline_for_bound_formats_is_made_once() {
        let p = Arc::new(Pending::new(
            Vec::new(),
            Some(Box::new(GraphicsState::declaring(24))),
            #[cfg(feature = "diagnostics")]
            &[],
        ));
        assert_eq!(p.formats, [24, 0, 0, 0, 0, 0, 0, 0, 0]);
        let g = p.graphics.as_deref().unwrap();
        let (a, b) = ([26, 0, 0, 0, 0, 0, 0, 0, 0], [28, 0, 0, 0, 0, 0, 0, 0, 0]);
        let first = variant(&p, g, &a);
        assert_eq!(first.formats, a);
        assert_ne!(first.key, p.key);
        assert!(Arc::ptr_eq(first, variant(&p, g, &a)));
        let second = variant(&p, g, &b);
        assert_eq!(second.formats, b);
        assert!(!Arc::ptr_eq(first, second));
        assert_ne!(second.key, first.key);
        assert!(Arc::ptr_eq(first, variant(&p, g, &a)));
        assert!(Arc::ptr_eq(second, variant(&p, g, &b)));
        assert!(!first.queued.load(Ordering::Relaxed));
        assert!(!p.queued.load(Ordering::Relaxed));
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn skipped_pipeline_stays_off_the_queue() {
        let hashes = crate::pipeline::parse_skip_hashes(" 0123456789ABCDEF ");
        let shader = Arc::new(Shader {
            stage: "compute",
            hash: "0123456789abcdef".into(),
            full_hash: [0; 32],
            size: 0,
            container: std::sync::Mutex::new(Vec::new()),
            translated: OnceLock::new(),
            spilled: OnceLock::new(),
        });
        let cold = Arc::new(Pending::new(vec![shader.clone()], None, &hashes));
        let warm = Arc::new(Pending::new(vec![shader.clone()], None, &hashes));
        assert!(ready(&cold).is_none());
        crate::pipeline::library::note_used(&warm.key);
        early(&warm);
        assert_eq!(
            (
                cold.queued.load(Ordering::Relaxed),
                warm.queued.load(Ordering::Relaxed)
            ),
            (false, false)
        );
        assert!(matches!(cold.made.get(), Some(None)));
        assert!(matches!(warm.made.get(), Some(None)));
        assert!(shader.translated.get().is_none());
    }

    #[test]
    fn installed_filter_stops_pending_warm_and_direct_host_pipeline() {
        let full_hash = *blake3::hash(b"pipeline filter synthetic unit-test shader").as_bytes();
        crate::pipeline_filter::install(vec![(full_hash, "TEST_PIPELINE_FILTER".into())]).unwrap();
        let hash = blake3::Hash::from_bytes(full_hash).to_hex()[..16].to_owned();
        let shader = Arc::new(Shader {
            stage: "compute",
            hash,
            full_hash,
            size: 4,
            container: std::sync::Mutex::new(vec![0; 4]),
            translated: OnceLock::new(),
            spilled: OnceLock::new(),
        });
        let pending = Arc::new(Pending::new(
            vec![shader.clone()],
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        ));

        assert!(matches!(pending.made.get(), Some(None)));
        early(&pending);
        pending.make();
        assert!(!pending.queued.load(Ordering::Relaxed));
        assert!(shader.translated.get().is_none());
        assert!(
            crate::pipeline::host::HostPipeline::new(
                std::slice::from_ref(&shader),
                None,
                |_, _| {}
            )
            .is_none()
        );
        assert!(shader.translated.get().is_none());
        assert_eq!(
            crate::pipeline_filter::reason(&full_hash),
            Some("TEST_PIPELINE_FILTER")
        );
    }

    #[cfg(windows)]
    #[test]
    fn compile_omission_never_queues_first_use_early_or_format_variant() {
        let shader = Arc::new(Shader {
            stage: "compute",
            hash: "1234567890abcdef".into(),
            full_hash: *blake3::hash(b"synthetic permanently omitted pipeline").as_bytes(),
            size: 4,
            container: std::sync::Mutex::new(vec![0; 4]),
            translated: OnceLock::new(),
            spilled: OnceLock::new(),
        });
        let p = Arc::new(
            Pending::new(
                vec![shader.clone()],
                Some(Box::new(GraphicsState::declaring(24))),
                #[cfg(feature = "diagnostics")]
                &[],
            )
            .with_compile_omission(CompileOmission::BuilderDisabled),
        );

        begin(&p);
        early(&p);
        assert!(ready(&p).is_none());
        let g = p.graphics.as_deref().unwrap();
        let formats = [26, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(Arc::ptr_eq(&p, variant(&p, g, &formats)));
        p.make();

        assert!(!p.queued.load(Ordering::Relaxed));
        assert!(matches!(p.made.get(), Some(None)));
        assert!(p.variant.get().is_none());
        assert!(shader.translated.get().is_none());
    }

    #[test]
    fn ahead_admission_pauses_and_stops_at_its_limit() {
        assert_eq!(ahead_admission(false, 0, 2), AheadAdmission::Admit);
        assert_eq!(ahead_admission(false, 1, 2), AheadAdmission::Admit);
        assert_eq!(ahead_admission(false, 2, 2), AheadAdmission::Full);
        assert_eq!(ahead_admission(true, 0, 2), AheadAdmission::Paused);
        assert_eq!(ahead_admission(true, 2, 2), AheadAdmission::Paused);
    }

    #[test]
    fn duplicate_admission_reserves_one_slot_only() {
        let p = Pending::new(
            Vec::new(),
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        let before = AHEAD_WAITING.load(Ordering::Relaxed);
        assert!(reserve_ahead(&p));
        assert_eq!(AHEAD_WAITING.load(Ordering::Relaxed), before + 1);
        assert!(!reserve_ahead(&p));
        assert_eq!(AHEAD_WAITING.load(Ordering::Relaxed), before + 1);
        release_ahead_slot();
        assert_eq!(AHEAD_WAITING.load(Ordering::Relaxed), before);
        p.ahead_admitted.store(false, Ordering::Relaxed);
    }

    #[test]
    fn an_ahead_job_is_admitted_started_and_counted_once() {
        let shader = Arc::new(Shader {
            stage: "compute",
            hash: "abcdef0123456789".into(),
            full_hash: [0; 32],
            size: 4,
            container: std::sync::Mutex::new(vec![1, 2, 3, 4]),
            translated: OnceLock::new(),
            spilled: OnceLock::new(),
        });
        let p = Arc::new(Pending::new(
            vec![shader],
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        ));
        let admitted_before = AHEAD.load(Ordering::Relaxed);
        force_ahead_for_test(true);
        ahead(&p);
        force_ahead_for_test(false);
        assert_eq!(AHEAD.load(Ordering::Relaxed), admitted_before + 1);
        assert!(p.ahead_admitted.load(Ordering::Relaxed));

        // The worker releases the reserved slot when it starts, not when the
        // job was queued; the pipeline is made or refused, never left queued.
        let started = Instant::now();
        while p.made.get().is_none()
            || !p.ahead_counted.load(Ordering::Relaxed)
        {
            if started.elapsed() >= Duration::from_secs(10) {
                break;
            }
            std::thread::yield_now();
        }
        assert!(p.made.get().is_some());
        // Other pipeline tests use the same process-wide counters, so assert this pipeline's
        // one-shot latches rather than a global delta. The worker's own `make` sets both.
        assert!(p.ahead_started.load(Ordering::Relaxed));
        assert!(p.ahead_counted.load(Ordering::Relaxed));

        // A second title-set call for the same pipeline adds no second job.
        ahead(&p);
        assert_eq!(AHEAD.load(Ordering::Relaxed), admitted_before + 1);
    }

    #[test]
    fn making_an_ahead_pipeline_twice_releases_one_slot() {
        let p = Pending::new(
            Vec::new(),
            None,
            #[cfg(feature = "diagnostics")]
            &[],
        );
        let before = AHEAD_WAITING.load(Ordering::Relaxed);
        assert!(reserve_ahead(&p));
        p.make();
        p.make();
        assert_eq!(AHEAD_WAITING.load(Ordering::Relaxed), before);
        assert!(p.ahead_started.load(Ordering::Relaxed));
    }
}
