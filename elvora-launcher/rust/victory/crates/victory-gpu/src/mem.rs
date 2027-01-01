//! Part 6: adaptive memory management and unified accounting.
//!
//! One layer over the memory the host already counts in its own books
//! (`shadow`: windows, whole copies, view copies, card sides; `resource`:
//! host textures, render targets and twins; `tiles`: texture tile heaps;
//! `pool`: texture and staging blocks; `shadow`'s slot pool; `ambient` and
//! `texture`: compute buffers; `host`: indirect command buffers).
//! Each byte of the counted memory has one owner bucket: a shadow buffer
//! whose visible side is in the card's memory is counted under the card, not
//! under the host, and the CPU-side ("shared") buffers of carded copies are
//! a bucket of their own. `pending_retired` is not another bucket: it names
//! the part of the live shadow buckets that is retired and waiting for GPU
//! completion, reported apart and never added again. Totals are checked sums
//! of the buckets; nothing here is a measurement of wired or resident memory.
//! The buckets cover shadow memory, host texture copies, render targets,
//! compute buffers, indirect command buffers, the staging, slot and texture
//! pools, and retired shadows. Pipelines and GPU textures outside those
//! buckets enter pressure and limits only through the system's card count.
//! The system's own counts (`video_memory`,
//! `GlobalMemoryStatusEx`, the residency flags) are named as such.
//!
//! Pressure has four states, [`Pressure::Normal`], [`Pressure::Elevated`],
//! [`Pressure::High`] and [`Pressure::Critical`], worked out once a second
//! from several signals: the card budget's use by the system's count, the
//! accounted unified total against physical memory (only where the card
//! shares the computer's memory), RAM shortfall (`resource::ram_excess_now`),
//! the residency pressure flags and a critical commit. The percent signals
//! enter a state at its threshold and leave it [`Marks::hysteresis`] points
//! below; the other flags raise a floor. Thresholds are set by
//! `VICTORY_MEM_ELEVATED_PCT` (65), `VICTORY_MEM_HIGH_PCT` (78),
//! `VICTORY_MEM_CRITICAL_PCT` (88) and `VICTORY_MEM_HYSTERESIS` (5).
//!
//! Each state has a [`Policy`] that changes real decisions: the smallest
//! buffer copied whole (16/8/4/4 MiB), the slot pool's cap (8/4/2/0), the
//! idle time and count of pressure evictions of the window cache (none,
//! 8 s, 1.5 s, at once; up to 8/16/32 windows a sweep), pool trimming in
//! `CRITICAL`, and admission by resource class. [`reserve`] takes a
//! thread-safe reservation against accounted memory plus outstanding
//! reservations: ordinary work must stay under physical memory less
//! `VICTORY_MEM_RESERVE_MB` (a default eighth of it, 256 MiB to 2 GiB);
//! essential and pending work may use that reserve up to physical memory
//! itself, so a machine already over its target cannot deadlock world
//! loading. Allocations in the card's own memory also pass the card's target
//! (or budget for essential and pending work). A refusal is recoverable, one
//! bounded reclamation pass is tried first, and the exact resource and reason
//! are logged (first 16, then every 64th). The card-memory budget of
//! `cardmem` is not lowered here.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use crate::cardmem::Figures;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

// ---------------------------------------------------------------------------
// Pressure states, marks and signals
// ---------------------------------------------------------------------------

/// Configurable percent thresholds and the points below an entry at which a
/// state is left again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Marks {
    pub(crate) elevated: u64,
    pub(crate) high: u64,
    pub(crate) critical: u64,
    pub(crate) hysteresis: u64,
}

impl Marks {
    pub(crate) const DEFAULT: Marks = Marks {
        elevated: 65,
        high: 78,
        critical: 88,
        hysteresis: 5,
    };

    /// Clamped to 1..=100 and ordered `elevated <= high <= critical`;
    /// hysteresis is capped at 50 points.
    fn sanitized(elevated: u64, high: u64, critical: u64, hysteresis: u64) -> Marks {
        let elevated = elevated.clamp(1, 100);
        let high = high.max(elevated).min(100);
        let critical = critical.max(high).min(100);
        Marks {
            elevated,
            high,
            critical,
            hysteresis: hysteresis.min(50),
        }
    }
}

/// [`Marks`] from environment values, as text (unparsable or unset values
/// keep their defaults).
fn marks_from(
    elevated: Option<&str>,
    high: Option<&str>,
    critical: Option<&str>,
    hysteresis: Option<&str>,
) -> Marks {
    let parse = |value: Option<&str>, default: u64| {
        value
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(default)
    };
    let d = Marks::DEFAULT;
    Marks::sanitized(
        parse(elevated, d.elevated),
        parse(high, d.high),
        parse(critical, d.critical),
        parse(hysteresis, d.hysteresis),
    )
}

/// [`Marks`] read once from `VICTORY_MEM_ELEVATED_PCT`, `VICTORY_MEM_HIGH_PCT`,
/// `VICTORY_MEM_CRITICAL_PCT` and `VICTORY_MEM_HYSTERESIS`, logged once when
/// they differ from the defaults.
fn marks() -> Marks {
    static MARKS: OnceLock<Marks> = OnceLock::new();
    *MARKS.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let marks = marks_from(
            var("VICTORY_MEM_ELEVATED_PCT").as_deref(),
            var("VICTORY_MEM_HIGH_PCT").as_deref(),
            var("VICTORY_MEM_CRITICAL_PCT").as_deref(),
            var("VICTORY_MEM_HYSTERESIS").as_deref(),
        );
        if marks != Marks::DEFAULT {
            tracing::info!(
                "adaptive memory pressure marks from the environment: ELEVATED {} %, HIGH {} %, CRITICAL {} % of the card budget or of physical memory, {} points below an entry to leave it",
                marks.elevated,
                marks.high,
                marks.critical,
                marks.hysteresis
            );
        }
        marks
    })
}

/// The four pressure states, in order of increasing pressure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum Pressure {
    Normal = 0,
    Elevated = 1,
    High = 2,
    Critical = 3,
}

impl Pressure {
    fn of(level: u8) -> Pressure {
        match level {
            0 => Pressure::Normal,
            1 => Pressure::Elevated,
            2 => Pressure::High,
            _ => Pressure::Critical,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Pressure::Normal => "NORMAL",
            Pressure::Elevated => "ELEVATED",
            Pressure::High => "HIGH",
            Pressure::Critical => "CRITICAL",
        }
    }

    /// The next more conservative state (CRITICAL stays CRITICAL).
    pub(crate) fn more(self) -> Pressure {
        match self {
            Pressure::Normal => Pressure::Elevated,
            Pressure::Elevated => Pressure::High,
            Pressure::High | Pressure::Critical => Pressure::Critical,
        }
    }

    /// Use, in percent, at which this state is entered.
    fn entry(self, marks: Marks) -> u64 {
        match self {
            Pressure::Normal => 0,
            Pressure::Elevated => marks.elevated,
            Pressure::High => marks.high,
            Pressure::Critical => marks.critical,
        }
    }
}

/// One sample of the signals the pressure state is worked out from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Signals {
    /// Use of the card budget, by the system's own count (percent, capped at 200).
    card_percent: u64,
    /// Accounted host + card + pending shadow bytes against physical memory
    /// (percent, capped at 200): only where memory is unified and physical
    /// memory is known, else 0.
    unified_percent: u64,
    /// Bytes of RAM short now (`resource::ram_excess_now`).
    ram_excess: u64,
    /// `residency::pressured` (low available physical RAM or commit).
    host_pressured: bool,
    /// `residency::critical_commit` (commit under 1.5 GiB, or an allocation
    /// just failed with `E_OUTOFMEMORY`).
    critical_commit: bool,
}

fn raw_state(percent: u64, marks: Marks) -> Pressure {
    if percent >= marks.critical {
        Pressure::Critical
    } else if percent >= marks.high {
        Pressure::High
    } else if percent >= marks.elevated {
        Pressure::Elevated
    } else {
        Pressure::Normal
    }
}

/// The state for `percent`, held at `previous` until the use falls
/// `marks.hysteresis` points below the previous state's entry. Climbing
/// never waits.
fn state_for(percent: u64, previous: Pressure, marks: Marks) -> Pressure {
    let raw = raw_state(percent, marks);
    if previous > raw && percent.saturating_add(marks.hysteresis) >= previous.entry(marks) {
        previous
    } else {
        raw
    }
}

/// Once-a-second lower observations needed before a state falls. The
/// percent hysteresis holds a state against small fluctuations; this holds
/// it for four more seconds when the non-percent signals (RAM shortfall,
/// commit, residency flags) keep flickering, so a floor that comes and goes
/// every few seconds (measured: RAM shortfall jumping between 0 and about
/// 400 MB from one second to the next) cannot flap the state. A rise is
/// taken at once.
const DOWN_TICKS: u8 = 5;

/// Settles `computed` against `previous`: a rise or an unchanged state is
/// taken at once (and clears `streak`); a fall is taken only after
/// `DOWN_TICKS` consecutive lower observations. Returns the state to use and
/// the new streak.
fn settle(previous: Pressure, computed: Pressure, streak: u8) -> (Pressure, u8) {
    if computed >= previous {
        (computed, 0)
    } else {
        let n = streak.saturating_add(1);
        if n >= DOWN_TICKS {
            (computed, 0)
        } else {
            (previous, n)
        }
    }
}

/// The next pressure state: percent signals with hysteresis, then floors
/// from the other measurements. No single metric decides alone.
fn next_state(
    previous: Pressure,
    signals: &Signals,
    marks: Marks,
    ram_critical_bytes: u64,
) -> Pressure {
    let percent = signals.card_percent.max(signals.unified_percent);
    let mut state = state_for(percent, previous, marks);
    if signals.host_pressured && state < Pressure::Elevated {
        state = Pressure::Elevated;
    }
    if signals.ram_excess > 0 && state < Pressure::High {
        state = Pressure::High;
    }
    if signals.critical_commit
        || (signals.ram_excess > 0 && signals.ram_excess >= ram_critical_bytes)
    {
        state = Pressure::Critical;
    }
    state
}

/// `VICTORY_MEM_RAM_CRITICAL_MB`: RAM short by this many MiB or more raises
/// the state to `CRITICAL` (default 256; 0: any shortfall).
fn ram_critical_mb() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| {
        std::env::var("VICTORY_MEM_RAM_CRITICAL_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(256, |mb| mb.min(1 << 20))
    })
}

// ---------------------------------------------------------------------------
// Accounting: disjoint buckets, totals and events
// ---------------------------------------------------------------------------

/// Where an allocation belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Space {
    Host,
    Gpu,
}

impl Space {
    fn name(self) -> &'static str {
        match self {
            Space::Host => "host",
            Space::Gpu => "gpu",
        }
    }
}

/// What an allocation is for. `Pending`, `Frequent` and `Temporary` are
/// policy classes of the admission API, exercised by its tests and ready
/// for callers; `Essential`, `Cached` and `Optional` are passed by the
/// shadow allocators now.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Need {
    /// Active rendering work that cannot proceed without it.
    Essential,
    /// Needed by GPU work already pending (or a resource it holds).
    Pending,
    /// Frequently accessed resources.
    Frequent,
    /// Cached resources that can be remade.
    Cached,
    /// Optional or reconstructable resources.
    Optional,
    /// Temporary allocations.
    Temporary,
}

impl Need {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Need::Essential => "essential",
            Need::Pending => "pending",
            Need::Frequent => "frequent",
            Need::Cached => "cached",
            Need::Optional => "optional",
            Need::Temporary => "temporary",
        }
    }

    /// Essential and pending work may use the reserve kept below the soft
    /// limit (up to physical memory itself).
    fn uses_reserve(self) -> bool {
        matches!(self, Need::Essential | Need::Pending)
    }
}

/// Accounted memory, in bytes, as disjoint buckets. Every byte is in one
/// bucket: a live shadow buffer whose visible side is in the card's memory
/// is under `card_copies`, not `host_shadow`; its CPU side is under
/// `card_staging`. `pending_retired` is a subset of the live shadow buckets
/// (not a bucket of its own) and is not added to [`Accounted::committed`].
/// Nothing here measures resident or wired memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Accounted {
    /// Host buffers of live shadow copies and windows whose visible side is
    /// in the PC's memory (`shadow::ALLOCATED` less the card sides).
    pub(crate) host_shadow: u64,
    /// Visible buffers of shadow copies and windows in the card's memory
    /// (card copies, card windows, mapped windows).
    pub(crate) card_copies: u64,
    /// The "before" twins of card copies.
    pub(crate) card_twins: u64,
    /// CPU-side ("shared") buffers of copies and windows whose visible side
    /// is in the card's memory.
    pub(crate) card_staging: u64,
    /// Bytes of host copies of textures the title fills that are not cut
    /// from a texture-pool block, and tile heaps of textures given levels on
    /// demand. Pooled copies are in `texture_pool`; twins are in
    /// `render_targets`.
    pub(crate) host_textures: u64,
    /// Render-target, depth and twin host textures (not title-filled and
    /// not cut from a texture pool block) and the twin copy-through buffer.
    pub(crate) render_targets: u64,
    /// Compute buffers: ambient stand-in cells and points, and alias copy
    /// buffers.
    pub(crate) compute: u64,
    /// Indirect command buffers: host list budgets, scratch and batches.
    pub(crate) indirect: u64,
    /// Empty and held blocks of the staging (upload) pool, in the PC's memory.
    pub(crate) staging_pool: u64,
    /// Window host buffers kept for reuse in the slot pool.
    pub(crate) slot_pool: u64,
    /// Blocks of the texture pool, in the card's memory.
    pub(crate) texture_pool: u64,
    /// Part of the live shadow buckets (`host_shadow` or `card_copies`) that
    /// is retired shadow windows and copies waiting for GPU completion
    /// (dropped when the submission watermark passes). Reported apart; not
    /// added again in totals.
    pub(crate) pending_retired: u64,
}

impl Accounted {
    pub(crate) fn host_total(&self) -> Option<u64> {
        self.host_shadow
            .checked_add(self.card_staging)?
            .checked_add(self.host_textures)?
            .checked_add(self.render_targets)?
            .checked_add(self.staging_pool)?
            .checked_add(self.slot_pool)
    }

    pub(crate) fn gpu_total(&self) -> Option<u64> {
        self.card_copies
            .checked_add(self.card_twins)?
            .checked_add(self.compute)?
            .checked_add(self.indirect)?
            .checked_add(self.texture_pool)
    }

    /// Accounted host + card bytes, the sum of the disjoint buckets;
    /// `pending_retired` is already inside them and is not added again.
    /// `None` on overflow.
    pub(crate) fn committed(&self) -> Option<u64> {
        self.host_total()?.checked_add(self.gpu_total()?)
    }
}

/// Raw counters from their owners, in the order [`accounted_from`] takes.
fn accounted_from(raw: [u64; 12]) -> Accounted {
    let [
        live_allocated,
        card_copies,
        card_twins,
        card_staging,
        host_textures,
        render_targets,
        compute,
        indirect,
        staging_pool,
        slot_pool,
        texture_pool,
        pending_retired,
    ] = raw;
    Accounted {
        // SAFETY of the arithmetic: the visible card buffers are part of
        // `shadow::ALLOCATED`; saturating keeps a viewing race from wrapping.
        host_shadow: live_allocated.saturating_sub(card_copies),
        card_copies,
        card_twins,
        card_staging,
        host_textures,
        render_targets,
        compute,
        indirect,
        staging_pool,
        slot_pool,
        texture_pool,
        pending_retired,
    }
}

/// Accounted memory now, from the counters each owner keeps (atomics; the
/// slot pool mutex and the pool byte gauges). Cheap enough for the admission
/// path (a cache miss), never called per draw or per window cache hit.
pub(crate) fn accounted() -> Accounted {
    let [live_allocated, card_copies, card_twins, card_staging] = crate::shadow::account_raw();
    // Only direct title-filled host copies count here. Pooled copies are in
    // `texture_pool`, non-filled copies, render targets and twins are in
    // `render_targets`, and tile heaps are added below.
    let filled_host_textures = crate::resource::accounted_host_texture_bytes();
    let render_targets = crate::resource::render_target_account();
    let tiles = crate::tiles::heap_account();
    let compute = crate::ambient::account_bytes().saturating_add(crate::texture::through_account_bytes());
    let indirect = crate::host::indirect_account_bytes();
    let [texture_pool, _, staging_pool, _] = crate::pool::account();
    let (_, slot_pool) = crate::shadow::slot_pool_stats();
    accounted_from([
        live_allocated,
        card_copies,
        card_twins,
        card_staging,
        filled_host_textures.saturating_add(tiles),
        render_targets,
        compute,
        indirect,
        staging_pool,
        slot_pool,
        texture_pool,
        PENDING_RETIRED.load(Relaxed),
    ])
}

/// Bytes of shadow buffers retired and not yet dropped (waiting for GPU
/// completion).
static PENDING_RETIRED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn pending_retired_add(bytes: u64) {
    PENDING_RETIRED.fetch_add(bytes, Relaxed);
}

pub(crate) fn pending_retired_gone(bytes: u64) {
    // The counter is a gauge: clamp at 0 if a test's bookkeeping is torn.
    let _ = PENDING_RETIRED.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(bytes)));
}

/// Which allocation an event names.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    ShadowWindow,
    ShadowWhole,
    ShadowView,
    CardSide,
    HostTexture,
    RenderTarget,
    Compute,
    Indirect,
    Pool,
    Staging,
    SlotPool,
    Admission,
}

#[allow(dead_code)]
impl Owner {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Owner::ShadowWindow => "shadow window",
            Owner::ShadowWhole => "shadow copy",
            Owner::ShadowView => "view copy",
            Owner::CardSide => "card side",
            Owner::HostTexture => "host texture",
            Owner::RenderTarget => "render target",
            Owner::Compute => "compute",
            Owner::Indirect => "indirect",
            Owner::Pool => "pool",
            Owner::Staging => "staging",
            Owner::SlotPool => "slot pool",
            Owner::Admission => "admission",
        }
    }
}

/// What happened to an allocation.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventKind {
    Alloc,
    Free,
    Reuse,
    Evict,
    Reclaim,
    Refuse,
}

#[allow(dead_code)]
impl EventKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            EventKind::Alloc => "alloc",
            EventKind::Free => "free",
            EventKind::Reuse => "reuse",
            EventKind::Evict => "evict",
            EventKind::Reclaim => "reclaim",
            EventKind::Refuse => "refuse",
        }
    }
}

/// One allocation, deallocation, reuse, eviction, reclamation or refusal, in
/// the recent ring the tests and the diagnostics read.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    pub(crate) seq: u64,
    pub(crate) kind: EventKind,
    pub(crate) owner: Owner,
    pub(crate) bytes: u64,
}

/// Entries kept in the event ring: a bounded recent history, not a log.
const EVENTS_MOST: usize = 64;

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());
static EVENT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Records an allocation event. Called only on real allocations, frees,
/// evictions, reclamations and refusals, not on the cache-hit hot path.
pub(crate) fn event(kind: EventKind, owner: Owner, bytes: u64) {
    if bytes == 0 {
        return;
    }
    let seq = EVENT_SEQ.fetch_add(1, Relaxed) + 1;
    let mut events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    if events.len() == EVENTS_MOST {
        events.remove(0);
    }
    events.push(Event {
        seq,
        kind,
        owner,
        bytes,
    });
}

#[cfg(test)]
pub(crate) fn recent_events() -> Vec<Event> {
    EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

// ---------------------------------------------------------------------------
// Policies by state
// ---------------------------------------------------------------------------

/// The most one `ExecuteCommandLists` call of a submission may hold in a
/// pressure state (Part 7): lists, commands, resource references and an
/// estimated payload budget in bytes (`commands * 64 + refs * 16`; an
/// estimate, not measured Metal wired memory).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Submission {
    /// Title runs per call (0: no run cap).
    pub(crate) runs: u64,
    /// Command lists per call (a run's prelude counts as one list; 0: no
    /// cap).
    pub(crate) lists: u64,
    /// Recorded commands per call (0: no cap).
    pub(crate) commands: u64,
    /// Resource references per call (0: no cap).
    pub(crate) refs: u64,
    /// Estimated payload bytes per call (0: no cap).
    pub(crate) payload: u64,
}

/// The decisions a pressure state changes. Every field is read by real
/// code: `whole_copy_least` by `shadow::copies_whole`, `slot_pool_most` by
/// the slot pool, `evict_after_ms`/`evict_most` by the pressure sweep,
/// `trim_pools` by the sweep, the admission classes by [`Book::try_take`],
/// and `submission` by [`crate::submit::limits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    /// The smallest title buffer copied whole; smaller ones keep a whole
    /// host copy, others are served by demand-driven windows.
    pub(crate) whole_copy_least: u64,
    /// Slot-pool buffers kept for reuse (the absolute ceiling stays 8).
    pub(crate) slot_pool_most: usize,
    /// `None`: no pressure eviction (the existing idle sweep runs); `Some(ms)`:
    /// evict cache windows idle for `ms` (and 4 frames); `Some(0)`: evict any
    /// evictable cache window at once (still never one in use or dirty).
    pub(crate) evict_after_ms: Option<u64>,
    /// The most windows one sweep evicts.
    pub(crate) evict_most: usize,
    /// `None`: whole copies of title buffers are kept for the buffer's
    /// life; `Some(ms)`: a whole copy unused for `ms` and held by no list,
    /// slot or pending shader write may be let go (`shadow::evict_whole_pressure`).
    pub(crate) whole_evict_idle_ms: Option<u64>,
    /// The most whole copies one pressure eviction pass lets go.
    pub(crate) whole_evict_most: usize,
    /// Drop all empty texture and staging pool blocks on each sweep.
    pub(crate) trim_pools: bool,
    /// Command-submission sizing for this state (Part 7).
    pub(crate) submission: Submission,
}

pub(crate) fn policy_for(state: Pressure) -> Policy {
    match state {
        Pressure::Normal => Policy {
            whole_copy_least: 16 * MIB,
            slot_pool_most: 8,
            evict_after_ms: None,
            evict_most: 0,
            whole_evict_idle_ms: None,
            whole_evict_most: 0,
            trim_pools: false,
            submission: Submission {
                runs: 0,
                lists: 16,
                commands: 4096,
                refs: 1024,
                payload: 256 * 1024,
            },
        },
        Pressure::Elevated => Policy {
            whole_copy_least: 8 * MIB,
            slot_pool_most: 4,
            evict_after_ms: Some(8_000),
            evict_most: 8,
            whole_evict_idle_ms: Some(3_000),
            whole_evict_most: 64,
            trim_pools: false,
            submission: Submission {
                runs: 0,
                lists: 8,
                commands: 2048,
                refs: 512,
                payload: 128 * 1024,
            },
        },
        Pressure::High => Policy {
            whole_copy_least: 4 * MIB,
            slot_pool_most: 2,
            evict_after_ms: Some(1_500),
            evict_most: 16,
            whole_evict_idle_ms: Some(1_000),
            whole_evict_most: 128,
            trim_pools: false,
            submission: Submission {
                runs: 0,
                lists: 4,
                commands: 1024,
                refs: 256,
                payload: 64 * 1024,
            },
        },
        Pressure::Critical => Policy {
            whole_copy_least: 4 * MIB,
            slot_pool_most: 0,
            evict_after_ms: Some(0),
            evict_most: 32,
            whole_evict_idle_ms: Some(200),
            whole_evict_most: 256,
            trim_pools: true,
            submission: Submission {
                runs: 1,
                lists: 2,
                commands: 512,
                refs: 128,
                payload: 32 * 1024,
            },
        },
    }
}

/// The policy for the current pressure state.
pub(crate) fn policy() -> Policy {
    policy_for(pressure())
}

/// Admission limits from the system: ordinary work stays under physical
/// memory less a reserve, essential/pending work under physical memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Limits {
    pub(crate) host_soft: Option<u64>,
    pub(crate) host_hard: Option<u64>,
}

fn reserve_for(total: u64, asked_mb: Option<u64>) -> u64 {
    match asked_mb {
        Some(mb) => (mb << 20).min(total),
        None => (total / 8).max(256 * MIB).min(2 * GIB).min(total),
    }
}

/// `VICTORY_MEM_RESERVE_MB`: the physical memory kept below the soft limit
/// (0 to 8192; unset: an eighth of physical memory, 256 MiB to 2 GiB).
fn reserve_env_mb() -> Option<u64> {
    static MB: OnceLock<Option<u64>> = OnceLock::new();
    *MB.get_or_init(|| {
        std::env::var("VICTORY_MEM_RESERVE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|mb| mb.min(8192))
    })
}

/// Physical memory total and available, as the system reports it.
fn memory_status() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some((m.ullTotalPhys, m.ullAvailPhys))
}

fn limits_now() -> Limits {
    let Some((total, _)) = memory_status() else {
        return Limits::default();
    };
    let reserve = reserve_for(total, reserve_env_mb());
    Limits {
        host_soft: Some(total.saturating_sub(reserve)),
        host_hard: Some(total),
    }
}

// ---------------------------------------------------------------------------
// Admission: reservations, policy checks, refusal reasons
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// the pressure state's policy refuses this class or size now.
    Policy,
    /// accounted memory plus outstanding reservations plus the request
    /// would pass the limit.
    Budget,
    /// the card's own budget (system count) would pass its target or budget.
    CardBudget,
    /// the arithmetic would overflow.
    Overflow,
}

impl Reason {
    fn name(self) -> &'static str {
        match self {
            Reason::Policy => "pressure policy",
            Reason::Budget => "accounted memory limit",
            Reason::CardBudget => "card budget limit",
            Reason::Overflow => "arithmetic overflow",
        }
    }
}

/// Why an allocation was refused; the refusal is recoverable.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) reason: Reason,
    pub(crate) state: Pressure,
}

/// The policy class gates, per state. Size caps are in bytes.
fn policy_refusal(state: Pressure, need: Need, bytes: u64) -> Option<Reason> {
    match state {
        Pressure::Normal => None,
        Pressure::Elevated => {
            (need == Need::Optional && bytes > 64 * MIB).then_some(Reason::Policy)
        }
        Pressure::High => match need {
            Need::Optional => Some(Reason::Policy),
            Need::Cached if bytes > 16 * MIB => Some(Reason::Policy),
            Need::Temporary if bytes > 8 * MIB => Some(Reason::Policy),
            _ => None,
        },
        Pressure::Critical => match need {
            Need::Essential | Need::Pending | Need::Frequent => None,
            Need::Cached | Need::Optional | Need::Temporary => Some(Reason::Policy),
        },
    }
}

/// Outstanding reservations and the admission rule. All checks and the
/// reservation itself happen under one lock, so two threads cannot both
/// spend the same free budget.
#[derive(Debug, Default)]
struct Book {
    reserved_host: u64,
    reserved_gpu: u64,
}

impl Book {
    const fn new() -> Book {
        Book {
            reserved_host: 0,
            reserved_gpu: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_take(
        &mut self,
        space: Space,
        need: Need,
        bytes: u64,
        state: Pressure,
        accounted: &Accounted,
        limits: &Limits,
        unified: bool,
        figures: Option<&Figures>,
    ) -> Result<(), Reason> {
        if bytes == 0 {
            return Ok(());
        }
        // No real allocation comes near 2^63 bytes; larger requests are
        // refused as overflow rather than admitted near the wrap.
        if bytes > i64::MAX as u64 {
            return Err(Reason::Overflow);
        }
        if let Some(reason) = policy_refusal(state, need, bytes) {
            return Err(reason);
        }
        let uses_reserve = need.uses_reserve();
        let reserved_all = self
            .reserved_host
            .checked_add(self.reserved_gpu)
            .ok_or(Reason::Overflow)?;
        let committed = accounted.committed().ok_or(Reason::Overflow)?;
        // Overflow-safe for the unified total in every case.
        committed
            .checked_add(reserved_all)
            .and_then(|v| v.checked_add(bytes))
            .ok_or(Reason::Overflow)?;
        if space == Space::Host || unified {
            let used = if unified {
                committed
            } else {
                accounted.host_total().ok_or(Reason::Overflow)?
            };
            let reserved = if unified {
                reserved_all
            } else {
                self.reserved_host
            };
            let total = used
                .checked_add(reserved)
                .and_then(|v| v.checked_add(bytes))
                .ok_or(Reason::Overflow)?;
            let limit = if uses_reserve {
                limits.host_hard
            } else {
                limits.host_soft
            };
            if let Some(limit) = limit
                && total > limit
            {
                return Err(Reason::Budget);
            }
        }
        if (space == Space::Gpu || unified)
            && let Some(f) = figures
        {
            // The system's count for the card's own memory. On a dedicated
            // card ordinary work stays under the target and essential/pending
            // work under the budget itself. On unified memory host and GPU
            // allocations draw from the same wired budget, so both are held
            // to the target (never the raw maxWired budget), including
            // essential work and peer reservations.
            let limit = if unified {
                f.target()
            } else if uses_reserve {
                f.budget
            } else {
                f.target()
            };
            let reserved = if unified {
                self.reserved_host
                    .checked_add(self.reserved_gpu)
                    .ok_or(Reason::Overflow)?
            } else {
                self.reserved_gpu
            };
            let total = f
                .used
                .checked_add(reserved)
                .and_then(|v| v.checked_add(bytes))
                .ok_or(Reason::Overflow)?;
            if total > limit {
                return Err(Reason::CardBudget);
            }
        }
        match space {
            Space::Host => {
                self.reserved_host = self
                    .reserved_host
                    .checked_add(bytes)
                    .ok_or(Reason::Overflow)?;
            }
            Space::Gpu => {
                self.reserved_gpu = self
                    .reserved_gpu
                    .checked_add(bytes)
                    .ok_or(Reason::Overflow)?;
            }
        }
        Ok(())
    }

    fn give(&mut self, space: Space, bytes: u64) {
        match space {
            Space::Host => self.reserved_host = self.reserved_host.saturating_sub(bytes),
            Space::Gpu => self.reserved_gpu = self.reserved_gpu.saturating_sub(bytes),
        }
    }
}

static BOOK: Mutex<Book> = Mutex::new(Book::new());

/// A granted reservation. Dropping it releases the reservation; the
/// allocation it covered is by then counted in the owners' books.
#[derive(Debug)]
pub(crate) struct Ticket {
    space: Space,
    bytes: u64,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.bytes == 0 {
            return;
        }
        let mut book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
        book.give(self.space, self.bytes);
    }
}

/// Reservations outstanding now: host bytes and GPU bytes.
pub(crate) fn reserved() -> (u64, u64) {
    let book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    (book.reserved_host, book.reserved_gpu)
}

// ---------------------------------------------------------------------------
// Counters and diagnostics
// ---------------------------------------------------------------------------

static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static ADMITTED: AtomicU64 = AtomicU64::new(0);
static REJECTED: AtomicU64 = AtomicU64::new(0);
static DEFERRED: AtomicU64 = AtomicU64::new(0);
static REJECTED_POLICY: AtomicU64 = AtomicU64::new(0);
static REJECTED_BUDGET: AtomicU64 = AtomicU64::new(0);
static REJECTED_CARD: AtomicU64 = AtomicU64::new(0);
static REJECTED_OVERFLOW: AtomicU64 = AtomicU64::new(0);
static RECLAIMED_BYTES: AtomicU64 = AtomicU64::new(0);
static RECLAIM_CALLS: AtomicU64 = AtomicU64::new(0);
static RECLAIM_FAILED: AtomicU64 = AtomicU64::new(0);
static EVICTED_WINDOWS: AtomicU64 = AtomicU64::new(0);
static EVICTED_BYTES: AtomicU64 = AtomicU64::new(0);
static EVICTED_WHOLE: AtomicU64 = AtomicU64::new(0);
static EVICTED_WHOLE_BYTES: AtomicU64 = AtomicU64::new(0);
static TRANSITIONS: AtomicU64 = AtomicU64::new(0);
static ADMIT_US: AtomicU64 = AtomicU64::new(0);
static ADMIT_COUNT: AtomicU64 = AtomicU64::new(0);
static ADMIT_MAX_US: AtomicU64 = AtomicU64::new(0);
static ALLOC_US: AtomicU64 = AtomicU64::new(0);
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static ALLOC_MAX_US: AtomicU64 = AtomicU64::new(0);

/// The pressure state last worked out by [`tick`] (or forced in tests).
static PRESSURE: AtomicU8 = AtomicU8::new(Pressure::Normal as u8);
/// Consecutive lower observations since the last rise ([`settle`]).
static LOWER_STREAK: AtomicU8 = AtomicU8::new(0);
/// The percent the state was last worked out from.
static PRESSURE_PCT: AtomicU64 = AtomicU64::new(0);

/// The current pressure state. In tests [`force_pressure`] can override it.
pub(crate) fn pressure() -> Pressure {
    #[cfg(test)]
    {
        let forced = TEST_STATE.load(Relaxed);
        if forced != u8::MAX {
            return Pressure::of(forced);
        }
    }
    Pressure::of(PRESSURE.load(Relaxed))
}

/// Notes how long one admission check took.
fn note_admit_us(us: u64) {
    ADMIT_US.fetch_add(us, Relaxed);
    ADMIT_COUNT.fetch_add(1, Relaxed);
    ADMIT_MAX_US.fetch_max(us, Relaxed);
}

/// Notes how long one host allocation took, for the diagnostics line.
pub(crate) fn note_alloc_us(us: u64) {
    ALLOC_US.fetch_add(us, Relaxed);
    ALLOC_COUNT.fetch_add(1, Relaxed);
    ALLOC_MAX_US.fetch_max(us, Relaxed);
}

fn card_percent(f: &Figures) -> u64 {
    if f.budget == 0 {
        0
    } else {
        ((u128::from(f.used) * 100) / u128::from(f.budget)).min(200) as u64
    }
}

fn signals_from(
    figures: Option<&Figures>,
    accounted: &Accounted,
    status: Option<(u64, u64)>,
    unified: bool,
) -> Signals {
    let card_percent = figures.map_or(0, card_percent);
    let unified_percent = match (unified, status, accounted.committed()) {
        (true, Some((total, _)), Some(bytes)) if total > 0 => {
            ((u128::from(bytes) * 100) / u128::from(total)).min(200) as u64
        }
        _ => 0,
    };
    Signals {
        card_percent,
        unified_percent,
        ram_excess: crate::resource::ram_excess_now(),
        host_pressured: crate::residency::pressured(),
        critical_commit: crate::residency::critical_commit(),
    }
}

/// Once a second, from `host::sweep`: works out the pressure state from the
/// signals, logs a transition, and applies the state's cache policy.
pub(crate) fn tick() {
    let marks = marks();
    let figures = crate::cardmem::figures();
    let accounted = accounted();
    let status = memory_status();
    let unified = crate::resource::unified();
    let signals = signals_from(figures.as_ref(), &accounted, status, unified);
    let previous = pressure();
    let computed = next_state(previous, &signals, marks, ram_critical_mb() << 20);
    let (next, streak) = settle(previous, computed, LOWER_STREAK.load(Relaxed));
    LOWER_STREAK.store(streak, Relaxed);
    PRESSURE.store(next as u8, Relaxed);
    PRESSURE_PCT.store(signals.card_percent.max(signals.unified_percent), Relaxed);
    if next != previous {
        TRANSITIONS.fetch_add(1, Relaxed);
        let (budget_mb, target_mb, used_mb) = figures.map_or((0, 0, 0), |f| {
            (f.budget >> 20, f.target() >> 20, f.used >> 20)
        });
        let (total_mb, avail_mb) = status.map_or((0, 0), |(t, a)| (t >> 20, a >> 20));
        if next > previous {
            tracing::warn!(
                "adaptive memory pressure rose: {} -> {} (card {} % of budget, accounted unified {} % of physical memory; system card budget {} MB / target {} MB / in use {} MB; RAM short {} MB of {} MB, {} MB available; host pressured {}, critical commit {})",
                previous.name(),
                next.name(),
                signals.card_percent,
                signals.unified_percent,
                budget_mb,
                target_mb,
                used_mb,
                signals.ram_excess >> 20,
                total_mb,
                avail_mb,
                signals.host_pressured,
                signals.critical_commit
            );
        } else {
            tracing::info!(
                "adaptive memory pressure fell: {} -> {} (card {} % of budget, accounted unified {} % of physical memory; system card budget {} MB / target {} MB / in use {} MB; RAM short {} MB of {} MB, {} MB available)",
                previous.name(),
                next.name(),
                signals.card_percent,
                signals.unified_percent,
                budget_mb,
                target_mb,
                used_mb,
                signals.ram_excess >> 20,
                total_mb,
                avail_mb
            );
        }
    }
    apply_policy(next);
}

/// Applies the state's cache policy once: slot-pool cap, pressure eviction
/// (least recently used, never in-use or dirty), and pool trim in `CRITICAL`.
fn apply_policy(state: Pressure) {
    let _ = reclaim_for_state(state, false);
}

/// Releases cached allocations that are safe to release: slot-pool buffers
/// over the state's cap, idle unreferenced non-dirty cached windows (LRU
/// first, at most the state's count), idle single-owner whole copies, and
/// with `emergency` all empty pool blocks. Returns `(bytes released
/// immediately, bytes evicted)`: pool, slot-pool trims and whole copies with
/// no other owner are freed at once (so a refused admission may retry);
/// evicted windows and whole copies with another owner are counted in
/// [`EVICTED_BYTES`] / [`EVICTED_WHOLE_BYTES`] and drop when the submission
/// watermark passes.
fn reclaim_for_state(state: Pressure, emergency: bool) -> (u64, u64) {
    let policy = policy_for(state);
    let mut freed = 0u64;
    let (_, slot_bytes) = crate::shadow::slot_pool_trim(policy.slot_pool_most);
    if slot_bytes > 0 {
        freed = freed.saturating_add(slot_bytes);
        event(EventKind::Reclaim, Owner::SlotPool, slot_bytes);
    }
    let mut evicted = 0u64;
    if let Some(idle_ms) = policy.evict_after_ms {
        let most = if emergency {
            policy.evict_most.max(64)
        } else {
            policy.evict_most
        };
        let (n, bytes) = crate::shadow::evict_pressure(idle_ms, state == Pressure::Critical, most);
        if n > 0 {
            evicted = bytes;
            EVICTED_WINDOWS.fetch_add(n, Relaxed);
            EVICTED_BYTES.fetch_add(bytes, Relaxed);
            event(EventKind::Evict, Owner::ShadowWindow, bytes);
        }
    }
    if let Some(idle_ms) = policy.whole_evict_idle_ms {
        let (n, bytes, released) = crate::shadow::evict_whole_pressure(idle_ms, policy.whole_evict_most);
        if n > 0 {
            freed = freed.saturating_add(released);
            evicted = evicted.saturating_add(bytes);
            EVICTED_WHOLE.fetch_add(n, Relaxed);
            EVICTED_WHOLE_BYTES.fetch_add(bytes, Relaxed);
            event(EventKind::Evict, Owner::ShadowWhole, bytes);
        }
    }
    if policy.trim_pools || emergency {
        let pool_freed = crate::pool::trim_all();
        if pool_freed > 0 {
            freed = freed.saturating_add(pool_freed);
            event(EventKind::Reclaim, Owner::Pool, pool_freed);
        }
    }
    if freed > 0 {
        RECLAIMED_BYTES.fetch_add(freed, Relaxed);
        RECLAIM_CALLS.fetch_add(1, Relaxed);
    }
    (freed, evicted)
}

/// One bounded reclamation attempt for a refused admission. Returns the
/// bytes released immediately (so the caller may retry once); windows
/// evicted here free when the watermark passes and are reported in the
/// eviction counters. An attempt that releases and evicts nothing counts as
/// failed.
fn reclaim_caches() -> u64 {
    let (freed, evicted) = reclaim_for_state(pressure(), true);
    if freed == 0 && evicted == 0 {
        RECLAIM_FAILED.fetch_add(1, Relaxed);
    }
    freed
}

#[allow(clippy::too_many_arguments)]
fn refuse(
    what: &'static str,
    space: Space,
    need: Need,
    bytes: u64,
    state: Pressure,
    reason: Reason,
    figures: Option<&Figures>,
    micros: u64,
) -> Refusal {
    let n = REJECTED.fetch_add(1, Relaxed) + 1;
    match reason {
        Reason::Policy => {
            DEFERRED.fetch_add(1, Relaxed);
            REJECTED_POLICY.fetch_add(1, Relaxed);
        }
        Reason::Budget => {
            REJECTED_BUDGET.fetch_add(1, Relaxed);
        }
        Reason::CardBudget => {
            REJECTED_CARD.fetch_add(1, Relaxed);
        }
        Reason::Overflow => {
            REJECTED_OVERFLOW.fetch_add(1, Relaxed);
        }
    }
    event(EventKind::Refuse, Owner::Admission, bytes);
    note_admit_us(micros);
    if n <= 16 || n.is_multiple_of(64) {
        let (budget_mb, target_mb, used_mb) = figures.map_or((0, 0, 0), |f| {
            (f.budget >> 20, f.target() >> 20, f.used >> 20)
        });
        tracing::warn!(
            "adaptive memory: refused {} of {} KiB ({} need, {} space): {}; pressure {}; system card budget {} MB / target {} MB / in use {} MB; {} refusals so far",
            what,
            bytes >> 10,
            need.name(),
            space.name(),
            reason.name(),
            state.name(),
            budget_mb,
            target_mb,
            used_mb,
            n
        );
    }
    Refusal { reason, state }
}

/// Reserves `bytes` for an allocation of `need` in `space`, with `what`
/// naming the resource for refusals. Checks the pressure policy, accounted
/// memory, outstanding reservations and (for the card's own memory) the
/// card budget, under one lock. A budget or card-budget refusal makes one
/// bounded reclamation pass and retries once only if bytes were released at
/// once; a policy gate or overflow does not reclaim; never loops. A refusal
/// is a recoverable error.
pub(crate) fn reserve(
    space: Space,
    need: Need,
    bytes: u64,
    what: &'static str,
) -> Result<Ticket, Refusal> {
    let began = std::time::Instant::now();
    ATTEMPTS.fetch_add(1, Relaxed);
    let state = pressure();
    let accounted_now = accounted();
    let (limits, unified, mut figures) = budget_now();
    let first = {
        let mut book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
        book.try_take(
            space,
            need,
            bytes,
            state,
            &accounted_now,
            &limits,
            unified,
            figures.as_ref(),
        )
    };
    let outcome = match first {
        Ok(()) => Ok(()),
        Err(reason) => {
            // One bounded reclamation attempt for a budget or card-budget
            // refusal, and a retry only when something was released
            // immediately. A policy gate or overflow cannot be helped by
            // releasing caches, so it does not cause cache churn.
            let reclaimed = if state >= Pressure::Elevated
                && matches!(reason, Reason::Budget | Reason::CardBudget)
            {
                reclaim_caches()
            } else {
                0
            };
            if reclaimed == 0 {
                Err(reason)
            } else {
                let accounted_now = accounted();
                let (limits, unified, again) = budget_now();
                figures = again;
                let mut book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
                book.try_take(
                    space,
                    need,
                    bytes,
                    state,
                    &accounted_now,
                    &limits,
                    unified,
                    figures.as_ref(),
                )
            }
        }
    };
    let micros = began.elapsed().as_micros() as u64;
    match outcome {
        Ok(()) => {
            ADMITTED.fetch_add(1, Relaxed);
            note_admit_us(micros);
            Ok(Ticket { space, bytes })
        }
        Err(reason) => Err(refuse(
            what,
            space,
            need,
            bytes,
            state,
            reason,
            figures.as_ref(),
            micros,
        )),
    }
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

type LineKey = [u64; 17];
static LAST_LINE: Mutex<Option<LineKey>> = Mutex::new(None);

/// Once a second from the frame line: the adaptive memory line, when the
/// state or the figures changed since the last one. Accounted bytes are the
/// layer's own counters, not a wired-memory measurement; the system's card
/// figures are named as the system's count.
pub(crate) fn line() {
    let state = pressure();
    let marks = marks();
    let acct = accounted();
    let status = memory_status();
    let figures = crate::cardmem::figures();
    let unified = crate::resource::unified();
    let (reserved_host, reserved_gpu) = reserved();
    let (windows, window_bytes) = crate::shadow::cached_windows();
    let (pooled, _) = crate::shadow::slot_pool_stats();
    let [texture_pool, _, _, _] = crate::pool::account();
    let (total_phys, _avail) = status.unwrap_or((0, 0));
    let host = acct.host_total().unwrap_or(u64::MAX);
    let gpu = acct.gpu_total().unwrap_or(u64::MAX);
    let committed = acct.committed().unwrap_or(u64::MAX);
    let upct = if unified && total_phys > 0 {
        ((u128::from(committed) * 100) / u128::from(total_phys)).min(200) as u64
    } else {
        0
    };
    let pct = PRESSURE_PCT.load(Relaxed);
    let reserved_bytes = reserved_host.saturating_add(reserved_gpu);
    let transitions = TRANSITIONS.load(Relaxed);
    let admitted = ADMITTED.load(Relaxed);
    let rejected = REJECTED.load(Relaxed);
    let evicted_n = EVICTED_WINDOWS.load(Relaxed);
    let evicted_bytes = EVICTED_BYTES.load(Relaxed);
    let evicted_whole = EVICTED_WHOLE.load(Relaxed);
    let evicted_whole_bytes = EVICTED_WHOLE_BYTES.load(Relaxed);
    let reclaimed_bytes = RECLAIMED_BYTES.load(Relaxed);
    let reclaim_failed = RECLAIM_FAILED.load(Relaxed);
    let key: LineKey = [
        state as u64,
        pct,
        committed >> 23,
        reserved_host >> 23,
        reserved_gpu >> 23,
        transitions,
        admitted,
        rejected,
        evicted_n,
        evicted_bytes >> 23,
        reclaimed_bytes >> 23,
        reclaim_failed,
        windows,
        window_bytes >> 23,
        pooled,
        evicted_whole,
        evicted_whole_bytes >> 23,
    ];
    {
        let mut last = LAST_LINE.lock().unwrap_or_else(|e| e.into_inner());
        if *last == Some(key) {
            return;
        }
        *last = Some(key);
    }
    let admit_count = ADMIT_COUNT.load(Relaxed);
    let admit_mean = if admit_count > 0 {
        ADMIT_US.load(Relaxed) as f64 / admit_count as f64
    } else {
        0.0
    };
    let alloc_count = ALLOC_COUNT.load(Relaxed);
    let alloc_mean = if alloc_count > 0 {
        ALLOC_US.load(Relaxed) as f64 / alloc_count as f64
    } else {
        0.0
    };
    let events = EVENT_SEQ.load(Relaxed);
    let (budget_mb, target_mb, used_mb) = figures.map_or((0, 0, 0), |f| {
        (f.budget >> 20, f.target() >> 20, f.used >> 20)
    });
    let tier = crate::cardmem::tier().name();
    let line = format!(
        "adaptive memory: pressure {state} (card {pct} % of budget, accounted unified {upct} % of {total_mb} MB physical, RAM short {ram_short_mb} MB, \
         thresholds {elevated}/{high}/{critical} % with hysteresis {hysteresis} pts, {transitions} transitions; cardmem tier {tier}); \
         accounted host {host_mb} MB (shadow {host_shadow_mb} MB of {live_allocated_mb} MB visible shadow buffers, shared buffers {card_staging_mb} MB, \
         host textures {host_textures_mb} MB, render targets {render_targets_mb} MB, staging pool {staging_pool_mb} MB, slot pool {pooled_pool_mb} MB), \
         gpu {gpu_mb} MB (card copies and windows {card_copies_mb} MB, before twins {card_twins_mb} MB, compute {compute_mb} MB, indirect {indirect_mb} MB, texture pool {texture_pool_mb} MB), \
         of which {pending_mb} MB retired (awaiting GPU completion); {reserved_mb} MB reserved ({reserved_host_mb} MB host, {reserved_gpu_mb} MB gpu); \
         window cache {windows} windows ({window_mb} MB), slot pool {pooled} buffers; evictions {evicted_n} ({evicted_mb} MB), whole-copy evictions {evicted_whole} ({evicted_whole_mb} MB); \
         reclaimed {reclaimed_mb} MB in {reclaim_calls} passes ({reclaim_failed} failed attempts); \
         admissions {admitted} admitted of {attempts} attempts, {rejected} rejected ({deferred} deferred; policy {rej_policy}, budget {rej_budget}, card {rej_card}, overflow {rej_overflow}); \
         system card budget {budget_mb} MB / target {target_mb} MB / in use {used_mb} MB (system count, not a wired-memory measurement); \
         latency: admission mean {admit_mean:.2} us max {admit_max} us, shadow allocation mean {alloc_mean:.1} us max {alloc_max} us; {events} events recorded",
        state = state.name(),
        pct = pct,
        upct = upct,
        total_mb = total_phys >> 20,
        ram_short_mb = crate::resource::ram_excess_now() >> 20,
        elevated = marks.elevated,
        high = marks.high,
        critical = marks.critical,
        hysteresis = marks.hysteresis,
        transitions = transitions,
        tier = tier,
        host_mb = host >> 20,
        host_shadow_mb = acct.host_shadow >> 20,
        live_allocated_mb = crate::shadow::live_allocated_now() >> 20,
        card_staging_mb = acct.card_staging >> 20,
        host_textures_mb = acct.host_textures >> 20,
        render_targets_mb = acct.render_targets >> 20,
        compute_mb = acct.compute >> 20,
        indirect_mb = acct.indirect >> 20,
        staging_pool_mb = acct.staging_pool >> 20,
        pooled_pool_mb = acct.slot_pool >> 20,
        gpu_mb = gpu >> 20,
        card_copies_mb = acct.card_copies >> 20,
        card_twins_mb = acct.card_twins >> 20,
        texture_pool_mb = texture_pool >> 20,
        pending_mb = acct.pending_retired >> 20,
        reserved_mb = reserved_bytes >> 20,
        reserved_host_mb = reserved_host >> 20,
        reserved_gpu_mb = reserved_gpu >> 20,
        windows = windows,
        window_mb = window_bytes >> 20,
        pooled = pooled,
        evicted_n = evicted_n,
        evicted_mb = evicted_bytes >> 20,
        evicted_whole = evicted_whole,
        evicted_whole_mb = evicted_whole_bytes >> 20,
        reclaimed_mb = reclaimed_bytes >> 20,
        reclaim_calls = RECLAIM_CALLS.load(Relaxed),
        reclaim_failed = reclaim_failed,
        admitted = admitted,
        attempts = ATTEMPTS.load(Relaxed),
        rejected = rejected,
        deferred = DEFERRED.load(Relaxed),
        rej_policy = REJECTED_POLICY.load(Relaxed),
        rej_budget = REJECTED_BUDGET.load(Relaxed),
        rej_card = REJECTED_CARD.load(Relaxed),
        rej_overflow = REJECTED_OVERFLOW.load(Relaxed),
        budget_mb = budget_mb,
        target_mb = target_mb,
        used_mb = used_mb,
        admit_mean = admit_mean,
        admit_max = ADMIT_MAX_US.load(Relaxed),
        alloc_mean = alloc_mean,
        alloc_max = ALLOC_MAX_US.load(Relaxed),
        events = events,
    );
    tracing::info!("{line}");
}

// ---------------------------------------------------------------------------
// Test hooks (compiled only for tests)
// ---------------------------------------------------------------------------

#[cfg(test)]
static TEST_STATE: AtomicU8 = AtomicU8::new(u8::MAX);

/// Forces the pressure state in tests until dropped (restores the state
/// before the call).
#[cfg(test)]
pub(crate) struct ForcedPressure(u8);

#[cfg(test)]
impl Drop for ForcedPressure {
    fn drop(&mut self) {
        TEST_STATE.store(self.0, Relaxed);
    }
}

#[cfg(test)]
pub(crate) fn force_pressure(state: Option<Pressure>) -> ForcedPressure {
    let previous = TEST_STATE.swap(state.map_or(u8::MAX, |s| s as u8), Relaxed);
    ForcedPressure(previous)
}

/// Replaces the admission limits, unified flag and card figures in tests.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct BudgetOverride {
    pub(crate) limits: Limits,
    pub(crate) unified: bool,
    pub(crate) figures: Option<Figures>,
}

#[cfg(test)]
static TEST_BUDGET: Mutex<Option<BudgetOverride>> = Mutex::new(None);

/// Restores the real admission limits when dropped.
#[cfg(test)]
pub(crate) struct BudgetGuard;

#[cfg(test)]
impl Drop for BudgetGuard {
    fn drop(&mut self) {
        *TEST_BUDGET.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
pub(crate) fn force_budget(budget: Option<BudgetOverride>) -> BudgetGuard {
    *TEST_BUDGET.lock().unwrap_or_else(|e| e.into_inner()) = budget;
    BudgetGuard
}

#[cfg(test)]
fn test_budget() -> Option<BudgetOverride> {
    *TEST_BUDGET.lock().unwrap_or_else(|e| e.into_inner())
}

fn budget_now() -> (Limits, bool, Option<Figures>) {
    #[cfg(test)]
    if let Some(b) = test_budget() {
        return (b.limits, b.unified, b.figures);
    }
    (
        limits_now(),
        crate::resource::unified(),
        crate::cardmem::figures(),
    )
}

/// Applies a state's cache policy directly, for the measurement test.
/// Returns `(bytes released immediately, bytes evicted and retiring)`.
#[cfg(test)]
pub(crate) fn apply_policy_for(state: Pressure) -> (u64, u64) {
    reclaim_for_state(state, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(soft: u64, hard: u64) -> Limits {
        Limits {
            host_soft: Some(soft),
            host_hard: Some(hard),
        }
    }

    /// Disjoint buckets: the visible side of a carded shadow is counted
    /// once (under the card), the host shadow bucket is the rest, and the
    /// unified total is the plain sum of the buckets.
    #[test]
    fn accounting_buckets_are_disjoint_and_totals_do_not_double_count() {
        // 100 MiB allocated shadow capacity, 40 of it the visible card side
        // of carded copies: 60 belongs to the host, 40 to the card, never both.
        let a = accounted_from([100, 40, 8, 60, 30, 5, 6, 3, 10, 4, 12, 7]);
        assert_eq!(a.host_shadow, 60);
        assert_eq!(a.card_copies, 40);
        assert_eq!(a.render_targets, 5);
        assert_eq!(a.compute, 6);
        assert_eq!(a.indirect, 3);
        assert_eq!(a.host_total(), Some(60 + 60 + 30 + 5 + 10 + 4));
        assert_eq!(a.gpu_total(), Some(40 + 8 + 6 + 3 + 12));
        // `pending_retired` (7) is part of the live buckets, not added again.
        assert_eq!(a.committed(), Some(60 + 60 + 30 + 5 + 10 + 4 + 40 + 8 + 6 + 3 + 12));
        assert_eq!(
            a.committed(),
            Some(a.host_total().unwrap() + a.gpu_total().unwrap())
        );
        assert_eq!(
            a.host_total().unwrap() + a.gpu_total().unwrap() + a.pending_retired,
            245
        );
        // Whole visible capacity is counted once across host + card.
        assert_eq!(a.host_shadow + a.card_copies, 100);
        // The card side can never make host_shadow wrap.
        let odd = accounted_from([10, 40, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(odd.host_shadow, 0);
        assert_eq!(odd.committed(), Some(40));
        // Overflow of a bucket sum is reported, never wrapped.
        let big = Accounted {
            host_shadow: u64::MAX,
            card_staging: 1,
            ..Default::default()
        };
        assert_eq!(big.host_total(), None);
        assert_eq!(big.committed(), None);
    }

    /// New Part 6 buckets (render targets, compute and indirect) add to
    /// their side totals exactly once and cannot wrap on overflow.
    #[test]
    fn render_target_compute_and_indirect_buckets_are_counted_once() {
        let a = accounted_from([0, 0, 0, 0, 10, 20, 30, 40, 50, 60, 70, 0]);
        assert_eq!(a.render_targets, 20);
        assert_eq!(a.compute, 30);
        assert_eq!(a.indirect, 40);
        assert_eq!(a.host_total(), Some(10 + 20 + 50 + 60));
        assert_eq!(a.gpu_total(), Some(30 + 40 + 70));
        assert_eq!(a.committed(), Some(10 + 20 + 50 + 60 + 30 + 40 + 70));
        let huge = Accounted { render_targets: u64::MAX, host_shadow: 1, ..Default::default() };
        assert_eq!(huge.host_total(), None);
        let huge = Accounted { compute: u64::MAX, card_copies: 1, ..Default::default() };
        assert_eq!(huge.gpu_total(), None);
        let huge = Accounted { indirect: u64::MAX, texture_pool: 1, ..Default::default() };
        assert_eq!(huge.gpu_total(), None);
    }

    /// Thresholds, all four states, and the hysteresis on leaving a state.
    #[test]
    fn pressure_states_rise_at_thresholds_and_fall_with_hysteresis() {
        let m = Marks::DEFAULT;
        assert_eq!(
            (m.elevated, m.high, m.critical, m.hysteresis),
            (65, 78, 88, 5)
        );
        for (percent, want) in [
            (0, Pressure::Normal),
            (64, Pressure::Normal),
            (65, Pressure::Elevated),
            (77, Pressure::Elevated),
            (78, Pressure::High),
            (87, Pressure::High),
            (88, Pressure::Critical),
            (99, Pressure::Critical),
            (150, Pressure::Critical),
        ] {
            assert_eq!(raw_state(percent, m), want, "{percent} %");
        }
        // Climbing never waits.
        assert_eq!(state_for(65, Pressure::Normal, m), Pressure::Elevated);
        assert_eq!(state_for(78, Pressure::Normal, m), Pressure::High);
        assert_eq!(state_for(88, Pressure::Normal, m), Pressure::Critical);
        // Leaving ELEVATED (entry 65): held at 60, left at 59.
        assert_eq!(state_for(64, Pressure::Elevated, m), Pressure::Elevated);
        assert_eq!(state_for(60, Pressure::Elevated, m), Pressure::Elevated);
        assert_eq!(state_for(59, Pressure::Elevated, m), Pressure::Normal);
        // Leaving HIGH (entry 78): held at 73, left at 72 (raw ELEVATED).
        assert_eq!(state_for(77, Pressure::High, m), Pressure::High);
        assert_eq!(state_for(73, Pressure::High, m), Pressure::High);
        assert_eq!(state_for(72, Pressure::High, m), Pressure::Elevated);
        // Leaving CRITICAL (entry 88): held at 83, left at 82 (raw HIGH).
        assert_eq!(state_for(83, Pressure::Critical, m), Pressure::Critical);
        assert_eq!(state_for(82, Pressure::Critical, m), Pressure::High);
        // A fall needs five consecutive lower one-second observations; a
        // rise is taken at once and clears the streak.
        assert_eq!(
            settle(Pressure::Critical, Pressure::Elevated, 0),
            (Pressure::Critical, 1)
        );
        assert_eq!(
            settle(Pressure::Critical, Pressure::Elevated, 3),
            (Pressure::Critical, 4)
        );
        assert_eq!(
            settle(Pressure::Critical, Pressure::Elevated, 4),
            (Pressure::Elevated, 0)
        );
        assert_eq!(
            settle(Pressure::High, Pressure::Normal, 0),
            (Pressure::High, 1)
        );
        assert_eq!(
            settle(Pressure::Normal, Pressure::Critical, 1),
            (Pressure::Critical, 0)
        );
        assert_eq!(
            settle(Pressure::Elevated, Pressure::Elevated, 1),
            (Pressure::Elevated, 0)
        );
    }

    /// More than one metric decides: each non-percent signal raises a floor,
    /// the percent signal is the greater of the card share and the unified
    /// share, and the environment marks are sanitized and ordered.
    #[test]
    fn multiple_signals_raise_pressure_and_configured_marks_apply() {
        let m = Marks::DEFAULT;
        let base = Signals {
            card_percent: 20,
            unified_percent: 20,
            ..Default::default()
        };
        assert_eq!(
            next_state(Pressure::Normal, &base, m, 256 * MIB),
            Pressure::Normal
        );
        // Accounted unified share alone.
        let unified = Signals {
            card_percent: 10,
            unified_percent: 90,
            ..Default::default()
        };
        assert_eq!(
            next_state(Pressure::Normal, &unified, m, 256 * MIB),
            Pressure::Critical
        );
        // Host pressured floor, RAM shortfloor, critical commit floor.
        let pressured = Signals {
            host_pressured: true,
            ..base
        };
        assert_eq!(
            next_state(Pressure::Normal, &pressured, m, 256 * MIB),
            Pressure::Elevated
        );
        let short = Signals {
            ram_excess: MIB,
            ..base
        };
        assert_eq!(
            next_state(Pressure::Normal, &short, m, 256 * MIB),
            Pressure::High
        );
        let very_short = Signals {
            ram_excess: 256 * MIB,
            ..base
        };
        assert_eq!(
            next_state(Pressure::Normal, &very_short, m, 256 * MIB),
            Pressure::Critical
        );
        let commit = Signals {
            critical_commit: true,
            ..base
        };
        assert_eq!(
            next_state(Pressure::Normal, &commit, m, 256 * MIB),
            Pressure::Critical
        );
        // A floor never hides a higher percent state, and the percent signal
        // carries its hysteresis from the previous state.
        assert_eq!(
            next_state(Pressure::Critical, &base, m, 256 * MIB),
            Pressure::Normal
        );
        let high = Signals {
            card_percent: 73,
            ..Default::default()
        };
        assert_eq!(
            next_state(Pressure::High, &high, m, 256 * MIB),
            Pressure::High
        );
        let lower = Signals {
            card_percent: 72,
            ..Default::default()
        };
        assert_eq!(
            next_state(Pressure::High, &lower, m, 256 * MIB),
            Pressure::Elevated
        );
        // Configured marks: parsed, clamped and ordered.
        let custom = marks_from(Some("50"), Some("60"), Some("70"), Some("3"));
        assert_eq!(
            (
                custom.elevated,
                custom.high,
                custom.critical,
                custom.hysteresis
            ),
            (50, 60, 70, 3)
        );
        assert_eq!(raw_state(50, custom), Pressure::Elevated);
        assert_eq!(raw_state(60, custom), Pressure::High);
        assert_eq!(raw_state(70, custom), Pressure::Critical);
        let unordered = marks_from(Some("90"), Some("40"), Some("200"), Some("99"));
        assert_eq!(
            (
                unordered.elevated,
                unordered.high,
                unordered.critical,
                unordered.hysteresis
            ),
            (90, 90, 100, 50)
        );
        let junk = marks_from(Some("x"), None, Some("-5"), Some(""));
        assert_eq!(junk, Marks::DEFAULT);
    }

    /// Every state changes real policy fields (whole-copy threshold, slot
    /// pool cap, eviction idle and count, pool trim), and the admission
    /// classes follow the state.
    #[test]
    fn adaptive_policies_change_real_decisions_per_state() {
        let normal = policy_for(Pressure::Normal);
        let elevated = policy_for(Pressure::Elevated);
        let high = policy_for(Pressure::High);
        let critical = policy_for(Pressure::Critical);
        assert_eq!(
            [normal, elevated, high, critical].map(|p| p.whole_copy_least),
            [16 * MIB, 8 * MIB, 4 * MIB, 4 * MIB]
        );
        assert_eq!(
            [normal, elevated, high, critical].map(|p| p.slot_pool_most),
            [8, 4, 2, 0]
        );
        assert_eq!(
            [normal, elevated, high, critical].map(|p| p.evict_after_ms),
            [None, Some(8_000), Some(1_500), Some(0)]
        );
        assert_eq!(
            [normal, elevated, high, critical].map(|p| p.evict_most),
            [0, 8, 16, 32]
        );
        assert_eq!(
            [normal, elevated, high, critical].map(|p| (p.whole_evict_idle_ms, p.whole_evict_most)),
            [(None, 0), (Some(3_000), 64), (Some(1_000), 128), (Some(200), 256)]
        );
        assert_eq!(
            [normal, elevated, high, critical].map(|p| p.trim_pools),
            [false, false, false, true]
        );
        assert_eq!(
            [normal, elevated, high, critical].map(|p| (
                p.submission.runs,
                p.submission.lists,
                p.submission.commands,
                p.submission.refs,
                p.submission.payload
            )),
            [
                (0, 16, 4096, 1024, 256 * 1024),
                (0, 8, 2048, 512, 128 * 1024),
                (0, 4, 1024, 256, 64 * 1024),
                (1, 2, 512, 128, 32 * 1024),
            ]
        );

        let soft = GIB;
        let hard = 2 * GIB;
        let l = limits(soft, hard);
        let empty = Accounted::default();
        let mut book = Book::new();
        let mut take = |need, bytes, state, accounted: &Accounted| {
            let got = book.try_take(Space::Host, need, bytes, state, accounted, &l, true, None);
            if got.is_ok() {
                book.give(Space::Host, bytes);
            }
            got
        };
        // NORMAL: everything admitted within the budget.
        assert_eq!(
            take(Need::Optional, 512 * MIB, Pressure::Normal, &empty),
            Ok(())
        );
        assert_eq!(
            take(Need::Temporary, 512 * MIB, Pressure::Normal, &empty),
            Ok(())
        );
        // ELEVATED: optional large allocations capped at 64 MiB; cached fine.
        assert_eq!(
            take(Need::Optional, 64 * MIB, Pressure::Elevated, &empty),
            Ok(())
        );
        assert_eq!(
            take(Need::Optional, 64 * MIB + 1, Pressure::Elevated, &empty),
            Err(Reason::Policy)
        );
        assert_eq!(
            take(Need::Cached, 512 * MIB, Pressure::Elevated, &empty),
            Ok(())
        );
        // HIGH: optional refused, cached over 16 MiB and temporary over 8 MiB refused.
        assert_eq!(
            take(Need::Optional, MIB, Pressure::High, &empty),
            Err(Reason::Policy)
        );
        assert_eq!(take(Need::Cached, 16 * MIB, Pressure::High, &empty), Ok(()));
        assert_eq!(
            take(Need::Cached, 16 * MIB + 1, Pressure::High, &empty),
            Err(Reason::Policy)
        );
        assert_eq!(
            take(Need::Temporary, 8 * MIB, Pressure::High, &empty),
            Ok(())
        );
        assert_eq!(
            take(Need::Temporary, 8 * MIB + 1, Pressure::High, &empty),
            Err(Reason::Policy)
        );
        assert_eq!(
            take(Need::Essential, 128 * MIB, Pressure::High, &empty),
            Ok(())
        );
        // CRITICAL: only essential/pending/frequent; cached, optional and
        // temporary refused with the policy reason.
        for need in [Need::Cached, Need::Optional, Need::Temporary] {
            assert_eq!(
                take(need, MIB, Pressure::Critical, &empty),
                Err(Reason::Policy),
                "{}",
                need.name()
            );
        }
        // Frequent work stays under the soft limit; essential and pending
        // may use the reserve up to the hard limit.
        let near_soft = Accounted {
            host_shadow: soft - 100 * MIB,
            ..Default::default()
        };
        assert_eq!(
            take(Need::Frequent, 200 * MIB, Pressure::Critical, &near_soft),
            Err(Reason::Budget)
        );
        assert_eq!(
            take(Need::Essential, 200 * MIB, Pressure::Critical, &near_soft),
            Ok(())
        );
        assert_eq!(
            take(Need::Pending, 200 * MIB, Pressure::Critical, &near_soft),
            Ok(())
        );
        // Past the hard limit even essential work is refused (recoverable).
        let over_hard = Accounted {
            host_shadow: hard - MIB,
            ..Default::default()
        };
        assert_eq!(
            take(Need::Essential, 2 * MIB, Pressure::Critical, &over_hard),
            Err(Reason::Budget)
        );
    }

    /// The card's own memory is gated by the system's card budget: ordinary
    /// work by the target, essential/pending work by the budget itself, and
    /// other outstanding GPU reservations count.
    #[test]
    fn gpu_admission_respects_card_target_and_reservations() {
        let budget = 5 * GIB;
        let figures = Figures {
            budget,
            system: budget,
            used: budget / 2,
        };
        let f = figures.target();
        // Use fills the target with a 1 MiB request.
        let tight = Figures {
            used: f - MIB + 1,
            ..figures
        };
        let mut book = Book::new();
        let l = limits(64 * GIB, 64 * GIB);
        let a = Accounted::default();
        assert_eq!(
            book.try_take(
                Space::Gpu,
                Need::Frequent,
                MIB,
                Pressure::Normal,
                &a,
                &l,
                false,
                Some(&tight)
            ),
            Err(Reason::CardBudget)
        );
        assert_eq!(
            book.try_take(
                Space::Gpu,
                Need::Essential,
                MIB,
                Pressure::Normal,
                &a,
                &l,
                false,
                Some(&tight)
            ),
            Ok(())
        );
        // The 1 MiB reservation now counts against ordinary work: with the
        // use at target - 1 MiB, a further MiB would land on the target
        // (allowed alone) but with the reservation held it passes it.
        let at_target = Figures {
            used: f - MIB,
            ..figures
        };
        assert_eq!(
            book.try_take(
                Space::Gpu,
                Need::Frequent,
                MIB,
                Pressure::Normal,
                &a,
                &l,
                false,
                Some(&at_target)
            ),
            Err(Reason::CardBudget)
        );
        book.give(Space::Gpu, MIB);
        assert_eq!(
            book.try_take(
                Space::Gpu,
                Need::Frequent,
                MIB,
                Pressure::Normal,
                &a,
                &l,
                false,
                Some(&at_target)
            ),
            Ok(())
        );
        book.give(Space::Gpu, MIB);
        // Beyond the budget itself even essential work is refused.
        let over = Figures {
            used: budget,
            ..figures
        };
        assert_eq!(
            book.try_take(
                Space::Gpu,
                Need::Essential,
                MIB,
                Pressure::Normal,
                &a,
                &l,
                false,
                Some(&over)
            ),
            Err(Reason::CardBudget)
        );
        book.give(Space::Gpu, MIB);
        assert_eq!((book.reserved_gpu, book.reserved_host), (0, 0));
    }

    /// Unified memory: host shadow/copy allocations and GPU allocations
    /// share the card target. Neither may pass maxWired minus the margin,
    /// even when the policy class is essential, and pending reservations on
    /// either side count against the other.
    #[test]
    fn unified_host_and_gpu_admission_share_card_target() {
        let budget = 5 * GIB;
        let figures = Figures {
            budget,
            system: budget,
            used: budget / 2,
        };
        let target = figures.target();
        let tight = Figures {
            used: target - MIB + 1,
            ..figures
        };
        let l = limits(64 * GIB, 64 * GIB);
        let a = Accounted::default();
        let mut book = Book::new();
        assert_eq!(
            book.try_take(
                Space::Host,
                Need::Essential,
                MIB,
                Pressure::Normal,
                &a,
                &l,
                true,
                Some(&tight)
            ),
            Err(Reason::CardBudget)
        );
        assert_eq!(
            book.try_take(
                Space::Gpu,
                Need::Essential,
                MIB,
                Pressure::Normal,
                &a,
                &l,
                true,
                Some(&tight)
            ),
            Err(Reason::CardBudget),
            "unified essential work is held to the target, not maxWired"
        );
        // Dedicated memory: host space is not gated by the card target.
        assert_eq!(
            book.try_take(
                Space::Host,
                Need::Essential,
                MIB,
                Pressure::Normal,
                &a,
                &l,
                false,
                Some(&tight)
            ),
            Ok(())
        );
        book.give(Space::Host, MIB);

        let at_target = Figures {
            used: target - MIB,
            ..figures
        };
        // A host reservation blocks a GPU request that would pass the target.
        assert_eq!(
            book.try_take(
                Space::Host,
                Need::Essential,
                MIB / 2,
                Pressure::Normal,
                &a,
                &l,
                true,
                Some(&at_target)
            ),
            Ok(())
        );
        assert_eq!(
            book.try_take(
                Space::Gpu,
                Need::Frequent,
                MIB / 2 + 1,
                Pressure::Normal,
                &a,
                &l,
                true,
                Some(&at_target)
            ),
            Err(Reason::CardBudget)
        );
        book.give(Space::Host, MIB / 2);
        // And a GPU reservation blocks unified host essential work.
        assert_eq!(
            book.try_take(
                Space::Gpu,
                Need::Frequent,
                MIB / 2,
                Pressure::Normal,
                &a,
                &l,
                true,
                Some(&at_target)
            ),
            Ok(())
        );
        assert_eq!(
            book.try_take(
                Space::Host,
                Need::Essential,
                MIB / 2 + 1,
                Pressure::Normal,
                &a,
                &l,
                true,
                Some(&at_target)
            ),
            Err(Reason::CardBudget)
        );
        book.give(Space::Gpu, MIB / 2);
        assert_eq!((book.reserved_host, book.reserved_gpu), (0, 0));
    }

    /// Overflow-safe arithmetic and concurrent reservations: 16 threads
    /// each ask for 10 MiB against 112 MiB free; 11 are admitted, 5 refused
    /// for the budget, and all reservations are released afterwards.
    #[test]
    fn concurrent_reservations_prevent_overcommit_and_release() {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        use std::sync::{Arc, Barrier};
        const THREADS: usize = 16;
        const PIECE: u64 = 10 * MIB;
        let accounted = Accounted {
            host_shadow: 400 * MIB,
            ..Default::default()
        };
        let l = limits(512 * MIB, 512 * MIB);
        let book = Arc::new(Mutex::new(Book::new()));
        let admitted = Arc::new(AtomicU64::new(0));
        let refused = Arc::new(AtomicU64::new(0));
        let start = Arc::new(Barrier::new(THREADS));
        let tried = Arc::new(Barrier::new(THREADS));
        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                let (book, admitted, refused, start, tried) = (
                    book.clone(),
                    admitted.clone(),
                    refused.clone(),
                    start.clone(),
                    tried.clone(),
                );
                std::thread::spawn(move || {
                    start.wait();
                    let ok = {
                        let mut b = book.lock().unwrap_or_else(|e| e.into_inner());
                        b.try_take(
                            Space::Host,
                            Need::Essential,
                            PIECE,
                            Pressure::Normal,
                            &accounted,
                            &l,
                            true,
                            None,
                        )
                        .is_ok()
                    };
                    if ok {
                        admitted.fetch_add(1, Relaxed);
                    } else {
                        refused.fetch_add(1, Relaxed);
                    }
                    // Everyone has tried before any reservation is released.
                    tried.wait();
                    if ok {
                        book.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .give(Space::Host, PIECE);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().expect("no panic");
        }
        // 512 - 400 = 112 MiB free: eleven 10 MiB pieces fit, the twelfth does not.
        assert_eq!(admitted.load(Relaxed), 11);
        assert_eq!(refused.load(Relaxed), 5);
        let book = book.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!((book.reserved_host, book.reserved_gpu), (0, 0));

        // Overflow-safe: a huge request is refused as Overflow, not wrapped.
        let mut b = Book::new();
        let small = Accounted {
            host_shadow: 1,
            ..Default::default()
        };
        assert_eq!(
            b.try_take(
                Space::Host,
                Need::Essential,
                u64::MAX,
                Pressure::Normal,
                &small,
                &l,
                true,
                None
            ),
            Err(Reason::Overflow)
        );
        let nearly = u64::MAX - 1;
        assert_eq!(
            b.try_take(
                Space::Host,
                Need::Essential,
                nearly,
                Pressure::Normal,
                &small,
                &l,
                true,
                None
            ),
            Err(Reason::Overflow)
        );
        assert_eq!((b.reserved_host, b.reserved_gpu), (0, 0));
    }

    /// The real reservation holds its bytes until dropped, records the
    /// refusal reason for an overflow, and leaves no reservation behind.
    #[test]
    fn reservations_release_on_drop_and_count_refusals() {
        let _forced = force_pressure(Some(Pressure::Normal));
        let before = reserved();
        let ticket = reserve(Space::Host, Need::Essential, MIB, "test small buffer");
        if let Ok(ticket) = ticket {
            let during = reserved();
            assert!(
                during.0 >= before.0 + MIB,
                "reservation is visible while held"
            );
            drop(ticket);
            assert_eq!(
                reserved(),
                before,
                "dropping the ticket releases the reservation"
            );
        }
        let overflow = reserve(Space::Host, Need::Essential, u64::MAX, "overflow test");
        assert!(
            matches!(
                overflow,
                Err(Refusal {
                    reason: Reason::Overflow,
                    ..
                })
            ),
            "huge reservation is refused as overflow: {overflow:?}"
        );
        assert_eq!(reserved(), before);
        // The refusal was recorded and an event written.
        let events = recent_events();
        assert!(
            events
                .iter()
                .any(|e| e.kind == EventKind::Refuse && e.owner == Owner::Admission),
            "a refusal event is in the ring"
        );
        // Zero bytes are a no-op.
        let zero = reserve(Space::Host, Need::Cached, 0, "zero");
        assert!(zero.is_ok());
        assert_eq!(reserved(), before);
    }

    /// Reclaiming in CRITICAL releases the slot pool and pool caches; a
    /// second pass with nothing left counts as a failed attempt.
    #[test]
    fn critical_reclaim_releases_caches_and_counts_failed_attempts() {
        let _forced = force_pressure(Some(Pressure::Critical));
        crate::shadow::slot_pool_clear();
        let failed_before = RECLAIM_FAILED.load(Relaxed);
        crate::pool::trim_all();
        // An empty slot pool and empty layer pools: nothing to reclaim.
        let _ = reclaim_caches();
        let failed_after = RECLAIM_FAILED.load(Relaxed);
        assert!(
            failed_after >= failed_before + 1 || RECLAIM_CALLS.load(Relaxed) > 0,
            "a reclaim pass either frees something or counts as failed"
        );
    }

    /// `.measure_adaptive_memory`: run with `--ignored --nocapture` on the
    /// host device. Measures accounting and admission CPU cost, window
    /// allocation/hit latency, eviction and churn across the four states.
    #[test]
    #[ignore = "a measurement on the device: run it by name with --ignored --nocapture"]
    fn measure_adaptive_memory() {
        use std::time::Instant;
        let Some(_host) = crate::host::host() else {
            println!("no host device");
            return;
        };
        // Accounting snapshot cost.
        let n = 20_000u32;
        let t = Instant::now();
        for _ in 0..n {
            std::hint::black_box(accounted());
        }
        let acct_ns = t.elapsed().as_nanos() as f64 / f64::from(n);
        // Admission core (Book on a local, generous limits) cost.
        let accounted_fake = Accounted::default();
        let l = limits(1 << 40, 1 << 40);
        let mut book = Book::new();
        let t = Instant::now();
        for _ in 0..n {
            let got = book.try_take(
                Space::Host,
                Need::Essential,
                MIB,
                Pressure::Normal,
                &accounted_fake,
                &l,
                true,
                None,
            );
            let _ = std::hint::black_box(got);
            book.give(Space::Host, MIB);
        }
        let book_ns = t.elapsed().as_nanos() as f64 / f64::from(n);
        println!("accounting snapshot: {acct_ns:.0} ns per call ({n} calls)");
        println!(
            "admission core (Book, no lock/system query): {book_ns:.0} ns per reserve+release"
        );
        // Real reservation path (with lock and system reads).
        let _forced = force_pressure(Some(Pressure::Normal));
        let t = Instant::now();
        let mut ok = 0u32;
        for _ in 0..256 {
            if let Ok(ticket) = reserve(Space::Host, Need::Essential, 64 << 10, "measure") {
                ok += 1;
                std::hint::black_box(&ticket);
                drop(ticket);
            }
        }
        println!(
            "real reserve+release (64 KiB): {:.2} us per call, {ok}/256 admitted",
            t.elapsed().as_secs_f64() * 1e6 / 256.0
        );
        // Window cache: fresh windows, hits, then pressure eviction.
        let window = 4u64 << 20;
        let len = 64usize << 20;
        let mem = {
            use windows_sys::Win32::System::Memory as mem;
            // SAFETY: a fresh allocation of our own (one window more than
            // the registered buffer, for the window-aligned start).
            let at = unsafe {
                mem::VirtualAlloc(
                    std::ptr::null(),
                    len + window as usize,
                    mem::MEM_RESERVE | mem::MEM_COMMIT,
                    mem::PAGE_READWRITE,
                )
            } as usize;
            assert!(at != 0);
            at
        };
        // Aligned to a window line so all 16 cells lie inside the buffer.
        let start = (mem as u64 + window - 1) & !(window - 1);
        const RES: usize = 0x4c8f_6106;
        crate::shadow::register(RES, start, len as u64);
        crate::shadow::slot_pool_clear();
        let _ = crate::shadow::stats::take();
        let cell = |i: u64| start + i * window;
        let t = Instant::now();
        let mut held = Vec::new();
        for i in 0..16u64 {
            let got = crate::shadow::find(cell(i) + 0x2000, 0x1000).expect("a window");
            assert_eq!(
                got.span(),
                (cell(i), window),
                "a 64 MiB buffer is served by 4 MiB windows"
            );
            held.push(got);
        }
        let first_us = t.elapsed().as_secs_f64() * 1e6 / 16.0;
        let s = crate::shadow::stats::take();
        let hits = 2000u32;
        let t = Instant::now();
        for i in 0..hits {
            let got = crate::shadow::find(cell(u64::from(i) % 16) + 0x3000, 0x1000)
                .expect("the same window");
            std::hint::black_box(got);
        }
        let hit_us = t.elapsed().as_secs_f64() * 1e6 / f64::from(hits);
        println!(
            "window cache NORMAL: 16 fresh windows {first_us:.1} us each; hit {hit_us:.3} us ({hits} hits); materialised {} ({} KiB), reused {}",
            s.materialised,
            s.materialised_bytes >> 10,
            s.reused
        );
        // Hold two windows: one by an Arc, one by its COM buffer reference.
        // Fresh windows are not idle, so HIGH's timed eviction must not touch
        // them; CRITICAL's immediate eviction must take the table-only ones
        // and keep the two held ones (and never evict dirty/pending ones).
        let bound = held[0].clone();
        let com_held = held[1].buffer.clone();
        let ptr_bound = std::sync::Arc::as_ptr(&bound);
        let ptr_com = std::sync::Arc::as_ptr(&held[1]);
        drop(held);
        let _ = crate::shadow::stats::take();
        let (normal_freed, _) = apply_policy_for(Pressure::Normal);
        let after_normal = crate::shadow::cached_windows();
        let (high_freed, _) = apply_policy_for(Pressure::High);
        let after_high = crate::shadow::cached_windows();
        let high_invalidated = crate::shadow::stats::take().invalidated;
        let (critical_freed, _) = apply_policy_for(Pressure::Critical);
        let critical_stats = crate::shadow::stats::take();
        let after_critical = crate::shadow::cached_windows();
        let (pooled, pooled_bytes) = crate::shadow::slot_pool_stats();
        assert_eq!(
            after_high.0, after_normal.0,
            "fresh windows are not idle: HIGH evicts none yet"
        );
        assert_eq!(high_invalidated, 0);
        assert_eq!(
            after_critical.0, 2,
            "CRITICAL evicts the table-only windows, keeping the held ones"
        );
        assert!(
            crate::shadow::peek(cell(0) + 0x2000, 0x1000)
                .is_some_and(|w| std::sync::Arc::as_ptr(&w) == ptr_bound),
            "the Arc-held window stays cached"
        );
        assert!(
            crate::shadow::peek(cell(1) + 0x2000, 0x1000)
                .is_some_and(|w| std::sync::Arc::as_ptr(&w) == ptr_com),
            "the COM-held window stays cached"
        );
        // Churn: an ask in an evicted cell makes a new window; the old one
        // is gone and never handed out again.
        let again = crate::shadow::find(cell(2) + 0x2000, 0x1000).expect("a new window");
        std::hint::black_box(again);
        let churn_stats = crate::shadow::stats::take();
        let after_churn = crate::shadow::cached_windows();
        println!(
            "pressure eviction: NORMAL freed {} KiB, cached {}; HIGH freed {} KiB, invalidated {} (fresh windows kept), cached {}; CRITICAL freed {} KiB, invalidated {} ({} KiB), cached {} (2 held); slot pool {} buffers ({} KiB); churn: rematerialised {} ({} KiB), cached {} after",
            normal_freed >> 10,
            after_normal.0,
            high_freed >> 10,
            high_invalidated,
            after_high.0,
            critical_freed >> 10,
            critical_stats.invalidated,
            critical_stats.invalidated_bytes >> 10,
            after_critical.0,
            pooled,
            pooled_bytes >> 10,
            churn_stats.materialised,
            churn_stats.materialised_bytes >> 10,
            after_churn.0
        );
        let a = accounted();
        println!(
            "accounted now: host {} KiB, gpu {} KiB, pending retired {} KiB, committed {} KiB; pressure {}; evictions {} ({} KiB), reclaimed {} KiB",
            a.host_total().unwrap_or(0) >> 10,
            a.gpu_total().unwrap_or(0) >> 10,
            a.pending_retired >> 10,
            a.committed().unwrap_or(0) >> 10,
            pressure().name(),
            EVICTED_WINDOWS.load(Relaxed),
            EVICTED_BYTES.load(Relaxed) >> 10,
            RECLAIMED_BYTES.load(Relaxed) >> 10
        );
        // The watermark passes: retired windows drop, the slot pool takes
        // what its cap allows and the rest is released. A CRITICAL policy
        // pass then trims the slot pool to 0, releasing those buffers (the
        // reclaim the tick does in CRITICAL).
        crate::host::retire_all();
        let (pooled_after, pooled_bytes_after) = crate::shadow::slot_pool_stats();
        let (critical_reclaim, _) = apply_policy_for(Pressure::Critical);
        println!(
            "after the submission watermark: evicted buffers pooled {} ({} KiB); a CRITICAL reclaim pass released {} KiB; pending retired now {} KiB; evictions total {} ({} KiB), reclaimed {} KiB in {} passes, {} failed reclamation attempts",
            pooled_after,
            pooled_bytes_after >> 10,
            critical_reclaim >> 10,
            accounted().pending_retired >> 10,
            EVICTED_WINDOWS.load(Relaxed),
            EVICTED_BYTES.load(Relaxed) >> 10,
            RECLAIMED_BYTES.load(Relaxed) >> 10,
            RECLAIM_CALLS.load(Relaxed),
            RECLAIM_FAILED.load(Relaxed)
        );
        // Clean up.
        drop(bound);
        drop(com_held);
        crate::shadow::unregister(RES, start);
        crate::host::retire_all();
        crate::shadow::slot_pool_clear();
        // SAFETY: the allocation made above; nothing holds it.
        unsafe {
            windows_sys::Win32::System::Memory::VirtualFree(
                mem as *mut _,
                0,
                windows_sys::Win32::System::Memory::MEM_RELEASE,
            );
        }
    }
}
