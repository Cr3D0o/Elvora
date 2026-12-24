//! Platform-neutral GPU working-set budgeting and idle-resource caching.
//!
//! The policy adapts the low-VRAM card-memory design published by Tequila: keep a soft target
//! below the device budget, hold back a reserve, raise pressure in five tiers with downward
//! hysteresis, recover for a while after a spill past the budget, and reclaim idle caches once
//! before retrying an allocation that ran out of memory. It also keeps PengVIn's bounded
//! least-recently-used cache of released resources. The cap is soft: live resources are never
//! refused only because they exceed it, and the overflow is reported.
//!
//! This module tracks bytes only. It does not allocate GPU objects, move resources between
//! memory pools, or know about Metal, Vulkan or game resources. Apple silicon has one unified
//! memory pool, so moving data to host memory does not reduce physical memory use here.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::time::{Duration, Instant};

/// Divisor for the default headroom: one thirty-second of the budget.
pub const HEADROOM_DIVISOR: u64 = 32;
/// Minimum default headroom, unless half the budget is smaller. Matches Tequila's 160 MiB
/// margin floor, which keeps small cards from running too close to the budget.
pub const MIN_HEADROOM_BYTES: u64 = 160 << 20;
/// Divisor for the reserve held free under the target: one sixteenth of the budget.
pub const RESERVE_DIVISOR: u64 = 16;
/// Least and most reserve bytes held free for incoming work.
pub const MIN_RESERVE_BYTES: u64 = 256 << 20;
pub const MAX_RESERVE_BYTES: u64 = 1 << 30;
/// Percentage points a lower tier is held before it falls, avoiding boundary chatter.
pub const HYSTERESIS_PERCENT: u64 = 4;
/// Maximum bytes retained in the idle resource cache.
pub const MAX_CACHE_BYTES: u64 = 512 << 20;
/// Idle entries older than this are dropped on the next cache operation, matching PengVIn's
/// ten-second VRAM idle window.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Consecutive calm frames at or under the recovery floor that end recovery.
pub const RECOVERY_CALM_FRAMES: u32 = 120;
/// Most frames a recovery lasts without reaching the floor.
pub const RECOVERY_MAX_FRAMES: u32 = 2400;
/// OOM and commit-limit HRESULTs that qualify for one emergency reclaim and retry.
pub const HRESULT_E_OUTOFMEMORY: u32 = 0x8007_000e;
pub const HRESULT_NOT_ENOUGH_MEMORY: u32 = 0x8007_0008;
pub const HRESULT_COMMITMENT_LIMIT: u32 = 0x8007_05af;

/// A soft budget for GPU-resident resources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidencyPolicy {
    budget_bytes: u64,
    headroom_bytes: u64,
    soft_limit_bytes: u64,
    cache_limit_bytes: u64,
    reserve_bytes: u64,
}

impl ResidencyPolicy {
    /// Derive the policy from a device budget. Headroom is one thirty-second of the budget,
    /// with a 160 MiB minimum capped at half the budget. The idle cache is limited to an eighth
    /// of the soft limit, capped at 512 MiB. A reserve of one sixteenth of the budget, clamped
    /// to 256 MiB..1 GiB and at most half the target, is held free below the target. A zero
    /// budget disables the policy.
    pub fn from_budget(budget_bytes: u64) -> Self {
        if budget_bytes == 0 {
            return Self::disabled();
        }
        let half = budget_bytes / 2;
        let minimum = MIN_HEADROOM_BYTES.min(half);
        let headroom = (budget_bytes / HEADROOM_DIVISOR).max(minimum).min(half);
        let soft_limit = budget_bytes - headroom;
        let cache_limit = (soft_limit / 8).min(MAX_CACHE_BYTES);
        let reserve = (budget_bytes / RESERVE_DIVISOR)
            .clamp(MIN_RESERVE_BYTES, MAX_RESERVE_BYTES)
            .min(soft_limit / 2);
        Self {
            budget_bytes,
            headroom_bytes: headroom,
            soft_limit_bytes: soft_limit,
            cache_limit_bytes: cache_limit,
            reserve_bytes: reserve,
        }
    }

    /// Build a policy from explicit values. Headroom is clamped to the budget and the cache
    /// limit to the resulting soft limit. An explicit policy keeps no extra reserve so a small
    /// test policy behaves exactly as its three numbers say.
    pub fn new(budget_bytes: u64, headroom_bytes: u64, cache_limit_bytes: u64) -> Self {
        let headroom = headroom_bytes.min(budget_bytes);
        let soft_limit = budget_bytes - headroom;
        Self {
            budget_bytes,
            headroom_bytes: headroom,
            soft_limit_bytes: soft_limit,
            cache_limit_bytes: cache_limit_bytes.min(soft_limit),
            reserve_bytes: 0,
        }
    }

    /// A policy that disables budgeting and idle caching.
    pub const fn disabled() -> Self {
        Self {
            budget_bytes: 0,
            headroom_bytes: 0,
            soft_limit_bytes: 0,
            cache_limit_bytes: 0,
            reserve_bytes: 0,
        }
    }

    pub const fn budget_bytes(self) -> u64 {
        self.budget_bytes
    }

    pub const fn headroom_bytes(self) -> u64 {
        self.headroom_bytes
    }

    pub const fn soft_limit_bytes(self) -> u64 {
        self.soft_limit_bytes
    }

    pub const fn cache_limit_bytes(self) -> u64 {
        self.cache_limit_bytes
    }

    /// Target bytes: the budget less the safety margin. This is the same value the earlier
    /// API called the soft limit.
    pub const fn target_bytes(self) -> u64 {
        self.soft_limit_bytes
    }

    /// Bytes held free below the target for incoming work.
    pub const fn reserve_bytes(self) -> u64 {
        self.reserve_bytes
    }

    /// Next pressure tier for `used` bytes, with downward hysteresis from `previous`.
    /// `Over` holds until use is back at or under the target; lower tiers hold for
    /// [`HYSTERESIS_PERCENT`] points before falling.
    pub fn tier_for(self, used: u64, previous: PressureTier) -> PressureTier {
        if self.budget_bytes == 0 {
            return PressureTier::Calm;
        }
        if used >= self.budget_bytes
            || (previous == PressureTier::Over && used > self.soft_limit_bytes)
        {
            return PressureTier::Over;
        }
        let percent = (u128::from(used) * 100 / u128::from(self.budget_bytes)) as u64;
        let band = if percent >= 88 {
            PressureTier::Critical
        } else if percent >= 80 {
            PressureTier::Warm
        } else if percent >= 70 {
            PressureTier::Steady
        } else {
            PressureTier::Calm
        };
        let held = previous.min(PressureTier::Critical);
        if band < held && percent.saturating_add(HYSTERESIS_PERCENT) >= held.entry_percent() {
            held
        } else {
            band
        }
    }

    /// Largest total use that stays below the Critical entry. Cache room stops here so caching
    /// a resource cannot push the next sample into Critical and immediately evict that entry.
    fn below_critical_limit(self) -> u64 {
        let Some(edge) = (88_u128 * u128::from(self.budget_bytes)).checked_add(99) else {
            return 0;
        };
        let edge = (edge / 100) as u64;
        edge.saturating_sub(1)
    }
}

/// Five-tier GPU memory pressure curve over bytes used against the card budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum PressureTier {
    /// Below 70% of the budget.
    #[default]
    Calm = 0,
    /// At least 70%.
    Steady,
    /// At least 80%.
    Warm,
    /// At least 88%: caches are dropped to keep the reserve free.
    Critical,
    /// At or past the budget: all idle caches go back until use returns under the target.
    Over,
}

impl PressureTier {
    pub const fn name(self) -> &'static str {
        match self {
            PressureTier::Calm => "calm",
            PressureTier::Steady => "steady",
            PressureTier::Warm => "warm",
            PressureTier::Critical => "critical",
            PressureTier::Over => "over_budget",
        }
    }

    pub const fn entry_percent(self) -> u64 {
        match self {
            PressureTier::Calm => 0,
            PressureTier::Steady => 70,
            PressureTier::Warm => 80,
            PressureTier::Critical => 88,
            PressureTier::Over => 100,
        }
    }
}

/// Post-spill recovery state. After use crosses the budget, cache trimming stays tight until
/// use stays at or under the recovery floor for [`RECOVERY_CALM_FRAMES`] samples, or
/// [`RECOVERY_MAX_FRAMES`] samples pass without another over-budget sample.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RecoveryState {
    left: u32,
    calm: u32,
}

impl RecoveryState {
    fn active(self) -> bool {
        self.left != 0
    }

    fn floor(policy: &ResidencyPolicy) -> u64 {
        policy.soft_limit_bytes.saturating_sub(policy.reserve_bytes)
    }

    /// Steps one sample. Returns `Some(true)` on entering recovery and `Some(false)` when it
    /// ends; `None` otherwise. A disabled policy makes no recovery change.
    fn step(&mut self, policy: &ResidencyPolicy, used: u64) -> Option<bool> {
        if policy.budget_bytes == 0 {
            return None;
        }
        if used > policy.budget_bytes {
            let entered = !self.active();
            *self = Self {
                left: RECOVERY_MAX_FRAMES,
                calm: 0,
            };
            return entered.then_some(true);
        }
        if !self.active() {
            return None;
        }
        self.calm = if used <= Self::floor(policy) {
            self.calm.saturating_add(1)
        } else {
            0
        };
        self.left -= 1;
        if self.calm >= RECOVERY_CALM_FRAMES || self.left == 0 {
            *self = Self::default();
            return Some(false);
        }
        None
    }
}

/// Whether `code` is an out-of-memory or commit-limit HRESULT.
pub fn is_commit_oom_hresult(code: u32) -> bool {
    matches!(
        code,
        HRESULT_E_OUTOFMEMORY | HRESULT_NOT_ENOUGH_MEMORY | HRESULT_COMMITMENT_LIMIT
    )
}

/// Parse `ELVORA_ARCANE_COMMIT_GIVE_BACK`: unset or anything except `0`, `off`, `false` or
/// `no` keeps the emergency reclaim and retry enabled.
pub fn commit_give_back_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Counters for the one-shot emergency reclaim and retry on an allocation refusal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitStats {
    pub refused: u64,
    pub recovered: u64,
    pub refused_again: u64,
    pub reclaimed_bytes: u64,
}

/// Emergency reclaim and single retry for an allocation that ran out of memory. The state is a
/// plain copyable counter block so a caller can update it around a borrow of its own cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitRecovery {
    refused: u64,
    recovered: u64,
    refused_again: u64,
    reclaimed_bytes: u64,
}

thread_local! {
    static COMMIT_RECLAIM_ACTIVE: Cell<bool> = const { Cell::new(false) };
}

struct CommitReclaimGuard;

impl CommitReclaimGuard {
    fn enter() -> Option<Self> {
        COMMIT_RECLAIM_ACTIVE.with(|active| {
            if active.replace(true) {
                None
            } else {
                Some(Self)
            }
        })
    }
}

impl Drop for CommitReclaimGuard {
    fn drop(&mut self) {
        COMMIT_RECLAIM_ACTIVE.with(|active| active.set(false));
    }
}

impl CommitRecovery {
    pub fn stats(self) -> CommitStats {
        CommitStats {
            refused: self.refused,
            recovered: self.recovered,
            refused_again: self.refused_again,
            reclaimed_bytes: self.reclaimed_bytes,
        }
    }

    /// Run `attempt`. On an OOM error, when `enabled` and not already reclaiming on this
    /// thread, run `reclaim` once and retry `attempt` exactly once.
    pub fn retry_once<T, E>(
        &mut self,
        enabled: bool,
        is_oom: impl Fn(&E) -> bool,
        reclaim: impl FnOnce() -> u64,
        mut attempt: impl FnMut() -> Result<T, E>,
    ) -> Result<T, E> {
        let error = match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        if !is_oom(&error) {
            return Err(error);
        }
        self.refused = self.refused.saturating_add(1);
        if !enabled {
            return Err(error);
        }
        let Some(_guard) = CommitReclaimGuard::enter() else {
            return Err(error);
        };
        let reclaimed = reclaim();
        match attempt() {
            Ok(value) => {
                self.recovered = self.recovered.saturating_add(1);
                self.reclaimed_bytes = self.reclaimed_bytes.saturating_add(reclaimed);
                Ok(value)
            }
            Err(again) => {
                self.refused_again = self.refused_again.saturating_add(1);
                Err(again)
            }
        }
    }
}

/// One idle resource removed from [`KeptCache`].
pub struct Kept<K, V> {
    pub key: K,
    pub value: V,
    pub bytes: u64,
}

struct CacheEntry<K, V> {
    key: K,
    value: V,
    bytes: u64,
    last_used: Instant,
}

/// An exact-match least-recently-used cache with byte accounting.
///
/// Entries are ordered by insertion tick; an entry taken for reuse is removed, so inserting
/// it again makes it the newest. Eviction always removes the oldest entry first.
pub struct KeptCache<K, V> {
    entries: BTreeMap<u64, CacheEntry<K, V>>,
    index: HashMap<K, u64>,
    next_tick: u64,
    bytes: u64,
}

impl<K: Eq + Hash + Clone, V> KeptCache<K, V> {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            index: HashMap::new(),
            next_tick: 0,
            bytes: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Remove and return an exact-key entry, dropping its bytes from the cache.
    pub fn take(&mut self, key: &K) -> Option<(V, u64)> {
        let tick = self.index.remove(key)?;
        let entry = self.entries.remove(&tick)?;
        self.bytes = self.bytes.saturating_sub(entry.bytes);
        Some((entry.value, entry.bytes))
    }

    /// Insert an entry and evict the oldest entries until it fits under `limit`.
    ///
    /// Returns `None` when caching is disabled or this entry alone is larger than `limit`.
    /// An existing entry with the same key is replaced and returned in the evicted list.
    pub fn insert(&mut self, key: K, value: V, bytes: u64, limit: u64) -> Option<Vec<Kept<K, V>>> {
        self.insert_at(key, value, bytes, limit, Instant::now())
    }

    fn insert_at(
        &mut self,
        key: K,
        value: V,
        bytes: u64,
        limit: u64,
        last_used: Instant,
    ) -> Option<Vec<Kept<K, V>>> {
        if limit == 0 || bytes > limit {
            return None;
        }
        let mut removed = Vec::new();
        if let Some(tick) = self.index.remove(&key) {
            if let Some(old) = self.entries.remove(&tick) {
                self.bytes = self.bytes.saturating_sub(old.bytes);
                removed.push(Kept {
                    key: old.key,
                    value: old.value,
                    bytes: old.bytes,
                });
            }
        }
        while self.bytes.saturating_add(bytes) > limit {
            let Some(entry) = self.evict_oldest() else {
                break;
            };
            removed.push(entry);
        }
        self.next_tick = self.next_tick.wrapping_add(1);
        let tick = self.next_tick;
        self.index.insert(key.clone(), tick);
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.insert(
            tick,
            CacheEntry {
                key,
                value,
                bytes,
                last_used,
            },
        );
        Some(removed)
    }

    /// Evict entries that have been idle for at least `max_age`, oldest first.
    pub fn expire_idle(&mut self, now: Instant, max_age: Duration) -> Vec<Kept<K, V>> {
        let stale: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, entry)| now.saturating_duration_since(entry.last_used) >= max_age)
            .map(|(tick, _)| *tick)
            .collect();
        let mut removed = Vec::with_capacity(stale.len());
        for tick in stale {
            if let Some(entry) = self.entries.remove(&tick) {
                self.index.remove(&entry.key);
                self.bytes = self.bytes.saturating_sub(entry.bytes);
                removed.push(Kept {
                    key: entry.key,
                    value: entry.value,
                    bytes: entry.bytes,
                });
            }
        }
        removed
    }

    /// Evict the oldest entries until the cached bytes are at most `limit`.
    pub fn trim_to(&mut self, limit: u64) -> Vec<Kept<K, V>> {
        let mut removed = Vec::new();
        while self.bytes > limit {
            let Some(entry) = self.evict_oldest() else {
                break;
            };
            removed.push(entry);
        }
        removed
    }

    /// Remove every entry and return them oldest first.
    pub fn clear(&mut self) -> Vec<Kept<K, V>> {
        let entries = std::mem::take(&mut self.entries);
        self.index.clear();
        self.bytes = 0;
        entries
            .into_values()
            .map(|entry| Kept {
                key: entry.key,
                value: entry.value,
                bytes: entry.bytes,
            })
            .collect()
    }

    fn evict_oldest(&mut self) -> Option<Kept<K, V>> {
        let tick = *self.entries.keys().next()?;
        let entry = self.entries.remove(&tick)?;
        self.index.remove(&entry.key);
        self.bytes = self.bytes.saturating_sub(entry.bytes);
        Some(Kept {
            key: entry.key,
            value: entry.value,
            bytes: entry.bytes,
        })
    }
}

impl<K: Eq + Hash + Clone, V> Default for KeptCache<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

/// A snapshot of the residency policy and counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResidencyStats {
    pub budget_bytes: u64,
    pub headroom_bytes: u64,
    pub soft_limit_bytes: u64,
    pub cache_limit_bytes: u64,
    pub live_bytes: u64,
    pub peak_live_bytes: u64,
    pub cached_resources: u64,
    pub cached_bytes: u64,
    pub reuse_hits: u64,
    pub evictions: u64,
    pub evicted_bytes: u64,
    pub overflow_events: u64,
    pub peak_overflow_bytes: u64,
    /// Number of system memory-pressure trims that dropped cached idle resources.
    pub pressure_trims: u64,
    /// Cached idle bytes dropped by system memory-pressure trims.
    pub pressure_trimmed_bytes: u64,
    /// Reserve held free under the target.
    pub reserve_bytes: u64,
    /// Current pressure tier from the five-tier card-memory curve.
    pub pressure_tier: PressureTier,
    /// Whether post-spill recovery is active.
    pub recovering: bool,
    /// Allocation refusals that entered the emergency reclaim path.
    pub commit_refused: u64,
    /// Refusals recovered by reclaiming caches and retrying once.
    pub commit_recovered: u64,
    /// Refusals that remained after the single retry.
    pub commit_refused_again: u64,
    /// Cached bytes reclaimed by the emergency reclaim path.
    pub commit_reclaimed_bytes: u64,
}

/// Tracks live GPU bytes against a [`ResidencyPolicy`] and records cache outcomes.
pub struct ResidencyManager {
    policy: ResidencyPolicy,
    live_bytes: u64,
    peak_live_bytes: u64,
    overflow_events: u64,
    peak_overflow_bytes: u64,
    reuse_hits: u64,
    evictions: u64,
    evicted_bytes: u64,
    tier: PressureTier,
    recovery: RecoveryState,
}

impl ResidencyManager {
    pub fn new(policy: ResidencyPolicy) -> Self {
        Self {
            policy,
            live_bytes: 0,
            peak_live_bytes: 0,
            overflow_events: 0,
            peak_overflow_bytes: 0,
            reuse_hits: 0,
            evictions: 0,
            evicted_bytes: 0,
            tier: PressureTier::Calm,
            recovery: RecoveryState::default(),
        }
    }

    pub fn policy(&self) -> ResidencyPolicy {
        self.policy
    }

    /// Replace the policy and re-evaluate overflow, pressure tier and recovery for the
    /// current live bytes.
    pub fn set_policy(&mut self, policy: ResidencyPolicy) {
        self.policy = policy;
        if self.policy.budget_bytes() == 0 {
            self.tier = PressureTier::Calm;
            self.recovery = RecoveryState::default();
            return;
        }
        let overflow = self
            .live_bytes
            .saturating_sub(self.policy.soft_limit_bytes());
        if overflow != 0 {
            self.record_overflow(overflow);
        }
        self.observe_tier(self.live_bytes);
    }

    /// Current pressure tier.
    pub fn tier(&self) -> PressureTier {
        self.tier
    }

    /// Whether the card is recovering after a spill past its budget.
    pub fn recovering(&self) -> bool {
        self.recovery.active()
    }

    /// Whether idle cached resources should be released now. Critical and Over tiers and an
    /// active post-spill recovery keep the reserve free by holding no idle cache.
    pub fn should_drop_cache(&self) -> bool {
        matches!(self.tier, PressureTier::Critical | PressureTier::Over) || self.recovering()
    }

    /// Update only the pressure tier for a usage sample. Allocation-side refreshes use this so
    /// post-spill recovery counts real frame samples, not every resource release.
    pub fn observe_tier(&mut self, used: u64) {
        self.tier = self.policy.tier_for(used, self.tier);
    }

    /// Step the pressure tier and post-spill recovery with a new usage sample. Returns
    /// `Some(true)` when recovery starts and `Some(false)` when it ends.
    pub fn observe_usage(&mut self, used: u64) -> Option<bool> {
        self.observe_tier(used);
        self.recovery.step(&self.policy, used)
    }

    pub fn live_bytes(&self) -> u64 {
        self.live_bytes
    }

    pub fn peak_live_bytes(&self) -> u64 {
        self.peak_live_bytes
    }

    /// Record a new live allocation. The cap is soft: going over it is counted, not refused.
    pub fn admit_live(&mut self, bytes: u64) {
        self.live_bytes = self.live_bytes.saturating_add(bytes);
        self.peak_live_bytes = self.peak_live_bytes.max(self.live_bytes);
        if self.policy.budget_bytes() == 0 {
            return;
        }
        let overflow = self
            .live_bytes
            .saturating_sub(self.policy.soft_limit_bytes());
        if overflow != 0 {
            self.record_overflow(overflow);
        }
    }

    pub fn release_live(&mut self, bytes: u64) {
        self.live_bytes = self.live_bytes.saturating_sub(bytes);
    }

    /// Bytes the idle cache may hold without pushing the working set over the target, into its
    /// reserve, or up to the Critical tier. Critical, Over and recovery states hold no idle
    /// cache.
    pub fn cache_room(&self) -> u64 {
        if self.policy.budget_bytes() == 0 || self.should_drop_cache() {
            return 0;
        }
        self.policy
            .cache_limit_bytes()
            .min(self.cache_headroom_for(self.live_bytes))
    }

    /// The cache limit after admitting `incoming_live` bytes of new live resources.
    pub fn trim_goal_before(&self, incoming_live: u64) -> u64 {
        if self.policy.budget_bytes() == 0 || self.should_drop_cache() {
            return 0;
        }
        self.policy
            .cache_limit_bytes()
            .min(self.cache_headroom_for(self.live_bytes.saturating_add(incoming_live)))
    }

    pub fn record_reuse(&mut self) {
        self.reuse_hits = self.reuse_hits.saturating_add(1);
    }

    pub fn record_evictions(&mut self, count: u64, bytes: u64) {
        self.evictions = self.evictions.saturating_add(count);
        self.evicted_bytes = self.evicted_bytes.saturating_add(bytes);
    }

    /// Snapshot the policy and counters. The caller supplies the idle-cache totals and the
    /// pressure-trim totals from its cache.
    pub fn stats(
        &self,
        cached_resources: u64,
        cached_bytes: u64,
        pressure_trims: u64,
        pressure_trimmed_bytes: u64,
    ) -> ResidencyStats {
        ResidencyStats {
            budget_bytes: self.policy.budget_bytes(),
            headroom_bytes: self.policy.headroom_bytes(),
            soft_limit_bytes: self.policy.soft_limit_bytes(),
            cache_limit_bytes: self.policy.cache_limit_bytes(),
            live_bytes: self.live_bytes,
            peak_live_bytes: self.peak_live_bytes,
            cached_resources,
            cached_bytes,
            reuse_hits: self.reuse_hits,
            evictions: self.evictions,
            evicted_bytes: self.evicted_bytes,
            overflow_events: self.overflow_events,
            peak_overflow_bytes: self.peak_overflow_bytes,
            pressure_trims,
            pressure_trimmed_bytes,
            reserve_bytes: self.policy.reserve_bytes(),
            pressure_tier: self.tier,
            recovering: self.recovery.active(),
            commit_refused: 0,
            commit_recovered: 0,
            commit_refused_again: 0,
            commit_reclaimed_bytes: 0,
        }
    }

    fn cache_headroom_for(&self, used: u64) -> u64 {
        let under_target = self
            .policy
            .soft_limit_bytes()
            .saturating_sub(used.saturating_add(self.policy.reserve_bytes()));
        let below_critical = self.policy.below_critical_limit().saturating_sub(used);
        under_target.min(below_critical)
    }

    fn record_overflow(&mut self, overflow: u64) {
        self.overflow_events = self.overflow_events.saturating_add(1);
        self.peak_overflow_bytes = self.peak_overflow_bytes.max(overflow);
    }
}

/// Parse an optional GPU budget override in MiB and return bytes.
///
/// The text is trimmed; zero, negative, non-numeric and empty values are rejected. A very large
/// value saturates at `u64::MAX`.
pub fn parse_budget_override_bytes(text: Option<&str>) -> Option<u64> {
    let trimmed = text?.trim();
    let megabytes = trimmed.parse::<u64>().ok()?;
    if megabytes == 0 {
        return None;
    }
    Some(megabytes.saturating_mul(1 << 20))
}

/// Use the lower of the device's own budget and a valid positive override. A zero device
/// budget accepts the override; without a valid override the device budget is unchanged.
pub fn resolve_budget_bytes(device_budget_bytes: u64, override_text: Option<&str>) -> u64 {
    match parse_budget_override_bytes(override_text) {
        Some(override_bytes) if device_budget_bytes == 0 => override_bytes,
        Some(override_bytes) => device_budget_bytes.min(override_bytes),
        None => device_budget_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    fn manager(budget: u64, headroom: u64, cache: u64) -> ResidencyManager {
        ResidencyManager::new(ResidencyPolicy::new(budget, headroom, cache))
    }

    #[test]
    fn a_ten_gib_budget_reserves_one_thirty_second() {
        let policy = ResidencyPolicy::from_budget(10 * GIB);
        assert_eq!(policy.budget_bytes(), 10 * GIB);
        assert_eq!(policy.headroom_bytes(), 320 * MIB);
        assert_eq!(policy.soft_limit_bytes(), 9_920 * MIB);
        assert_eq!(policy.target_bytes(), 9_920 * MIB);
        assert_eq!(policy.cache_limit_bytes(), 512 * MIB);
        assert_eq!(policy.reserve_bytes(), 640 * MIB);
    }

    #[test]
    fn small_budgets_use_the_floor_capped_at_half_then_the_ratio() {
        let one_gib = ResidencyPolicy::from_budget(GIB);
        assert_eq!(one_gib.headroom_bytes(), 160 * MIB);
        assert_eq!(one_gib.soft_limit_bytes(), 864 * MIB);
        assert_eq!(one_gib.cache_limit_bytes(), 108 * MIB);
        assert_eq!(one_gib.reserve_bytes(), 256 * MIB);

        let sixty_four_mib = ResidencyPolicy::from_budget(64 * MIB);
        assert_eq!(sixty_four_mib.headroom_bytes(), 32 * MIB);
        assert_eq!(sixty_four_mib.soft_limit_bytes(), 32 * MIB);
        assert_eq!(sixty_four_mib.cache_limit_bytes(), 4 * MIB);
        assert_eq!(sixty_four_mib.reserve_bytes(), 16 * MIB);

        let one_mib = ResidencyPolicy::from_budget(MIB);
        assert_eq!(one_mib.headroom_bytes(), 512 * 1024);
        assert_eq!(one_mib.soft_limit_bytes(), 512 * 1024);
        assert_eq!(one_mib.cache_limit_bytes(), 64 * 1024);
        assert_eq!(one_mib.reserve_bytes(), 256 * 1024);

        let ratio_wins = ResidencyPolicy::from_budget(8 * GIB);
        assert_eq!(ratio_wins.headroom_bytes(), 256 * MIB);
        assert_eq!(ratio_wins.soft_limit_bytes(), 7_936 * MIB);
        assert_eq!(ratio_wins.cache_limit_bytes(), 512 * MIB);
        assert_eq!(ratio_wins.reserve_bytes(), 512 * MIB);
    }

    #[test]
    fn a_zero_budget_and_disabled_policy_are_zero() {
        assert_eq!(ResidencyPolicy::from_budget(0), ResidencyPolicy::disabled());
        let disabled = ResidencyPolicy::disabled();
        assert_eq!(disabled.budget_bytes(), 0);
        assert_eq!(disabled.headroom_bytes(), 0);
        assert_eq!(disabled.soft_limit_bytes(), 0);
        assert_eq!(disabled.cache_limit_bytes(), 0);
        assert_eq!(disabled.reserve_bytes(), 0);
    }

    #[test]
    fn explicit_policy_values_are_clamped() {
        let clamped = ResidencyPolicy::new(1000, 2000, 500);
        assert_eq!(clamped.budget_bytes(), 1000);
        assert_eq!(clamped.headroom_bytes(), 1000);
        assert_eq!(clamped.soft_limit_bytes(), 0);
        assert_eq!(clamped.cache_limit_bytes(), 0);
        assert_eq!(clamped.reserve_bytes(), 0);

        let cache_clamped = ResidencyPolicy::new(1000, 100, 5000);
        assert_eq!(cache_clamped.headroom_bytes(), 100);
        assert_eq!(cache_clamped.soft_limit_bytes(), 900);
        assert_eq!(cache_clamped.cache_limit_bytes(), 900);
        assert_eq!(cache_clamped.reserve_bytes(), 0);
    }

    #[test]
    fn cache_reuses_exact_keys_and_evicts_oldest_first() {
        let mut cache = KeptCache::new();
        assert!(cache.is_empty());
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.bytes(), 0);

        assert!(cache.insert("a", 1, 10, 25).expect("fits").is_empty());
        assert!(cache.insert("b", 2, 10, 25).expect("fits").is_empty());
        assert_eq!(cache.bytes(), 20);

        let evicted = cache.insert("c", 3, 10, 25).expect("fits after eviction");
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].key, "a");
        assert_eq!(evicted[0].value, 1);
        assert_eq!(evicted[0].bytes, 10);
        assert_eq!(cache.bytes(), 20);
        assert_eq!(cache.len(), 2);

        let (value, bytes) = cache.take(&"b").expect("exact key");
        assert_eq!((value, bytes), (2, 10));
        assert_eq!(cache.bytes(), 10);
        assert!(cache.take(&"b").is_none());
        assert!(cache.take(&"missing").is_none());

        assert!(cache.insert("d", 4, 15, 25).expect("exact fit").is_empty());
        assert_eq!(cache.bytes(), 25);
        let evicted = cache.insert("e", 5, 1, 25).expect("evicts c");
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].key, "c");
        assert_eq!(cache.bytes(), 16);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn cache_replaces_an_existing_key_and_reports_the_old_value() {
        let mut cache = KeptCache::new();
        cache.insert("a", 1, 10, 100).expect("a");
        cache.insert("b", 2, 10, 100).expect("b");
        let evicted = cache.insert("a", 3, 20, 100).expect("replacement fits");
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].key, "a");
        assert_eq!(evicted[0].value, 1);
        assert_eq!(evicted[0].bytes, 10);
        assert_eq!(cache.bytes(), 30);
        assert_eq!(cache.len(), 2);
        let (value, bytes) = cache.take(&"a").expect("new a");
        assert_eq!((value, bytes), (3, 20));
        assert_eq!(cache.bytes(), 10);
    }

    #[test]
    fn cache_refuses_entries_larger_than_the_limit_or_with_no_limit() {
        let mut cache = KeptCache::new();
        assert!(cache.insert("big", 1, 11, 10).is_none());
        assert!(cache.insert("off", 1, 0, 0).is_none());
        assert!(cache.is_empty());
        assert_eq!(cache.bytes(), 0);

        cache.insert("a", 1, 10, 20).expect("a");
        assert!(cache.insert("too-big", 2, 21, 20).is_none());
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bytes(), 10);
        assert_eq!(cache.take(&"a").expect("a remains").0, 1);
    }

    #[test]
    fn cache_trim_and_clear_keep_byte_accounting_exact() {
        let mut cache = KeptCache::new();
        for (key, bytes) in [("a", 10), ("b", 10), ("c", 10), ("d", 10)] {
            cache.insert(key, key, bytes, 100).expect("fits");
        }
        assert_eq!(cache.bytes(), 40);
        let removed = cache.trim_to(25);
        assert_eq!(removed.len(), 2);
        assert_eq!(removed[0].key, "a");
        assert_eq!(removed[1].key, "b");
        assert_eq!(cache.bytes(), 20);
        assert_eq!(cache.len(), 2);

        let removed = cache.clear();
        assert_eq!(removed.len(), 2);
        assert_eq!(removed[0].key, "c");
        assert_eq!(removed[1].key, "d");
        assert_eq!(cache.bytes(), 0);
        assert!(cache.is_empty());
        assert!(cache.take(&"c").is_none());
        assert!(cache.clear().is_empty());
    }

    #[test]
    fn manager_tracks_live_peak_overflow_room_and_trim_goals() {
        let mut residency = manager(1000, 200, 300);
        assert_eq!(residency.policy().soft_limit_bytes(), 800);
        assert_eq!(residency.live_bytes(), 0);
        assert_eq!(residency.peak_live_bytes(), 0);
        assert_eq!(residency.cache_room(), 300);
        assert_eq!(residency.trim_goal_before(100), 300);
        assert_eq!(residency.trim_goal_before(600), 200);

        residency.admit_live(300);
        assert_eq!(residency.live_bytes(), 300);
        assert_eq!(residency.peak_live_bytes(), 300);
        assert_eq!(residency.cache_room(), 300);
        assert_eq!(residency.trim_goal_before(600), 0);
        let stats = residency.stats(2, 50, 0, 0);
        assert_eq!(stats.live_bytes, 300);
        assert_eq!(stats.peak_live_bytes, 300);
        assert_eq!(stats.cached_resources, 2);
        assert_eq!(stats.cached_bytes, 50);
        assert_eq!(stats.overflow_events, 0);
        assert_eq!(stats.peak_overflow_bytes, 0);
        assert_eq!(stats.pressure_trims, 0);
        assert_eq!(stats.pressure_trimmed_bytes, 0);

        residency.admit_live(600);
        assert_eq!(residency.live_bytes(), 900);
        assert_eq!(residency.peak_live_bytes(), 900);
        assert_eq!(residency.cache_room(), 0);
        assert_eq!(residency.trim_goal_before(1), 0);
        let stats = residency.stats(0, 0, 0, 0);
        assert_eq!(stats.overflow_events, 1);
        assert_eq!(stats.peak_overflow_bytes, 100);

        residency.release_live(400);
        assert_eq!(residency.live_bytes(), 500);
        assert_eq!(residency.peak_live_bytes(), 900);
        assert_eq!(residency.cache_room(), 300);
        residency.admit_live(200);
        let stats = residency.stats(0, 0, 0, 0);
        assert_eq!(stats.overflow_events, 1, "back under the soft limit");
        assert_eq!(stats.peak_overflow_bytes, 100);

        let stats = residency.stats(2, 50, 3, 4096);
        assert_eq!(stats.pressure_trims, 3);
        assert_eq!(stats.pressure_trimmed_bytes, 4096);
    }

    #[test]
    fn manager_re_evaluates_overflow_when_the_policy_changes() {
        let mut residency = manager(1000, 200, 300);
        residency.admit_live(500);
        residency.set_policy(ResidencyPolicy::new(1000, 400, 100));
        let stats = residency.stats(0, 0, 0, 0);
        assert_eq!(stats.overflow_events, 0, "soft limit is now 600");
        assert_eq!(stats.peak_overflow_bytes, 0);

        residency.set_policy(ResidencyPolicy::new(1000, 700, 100));
        let stats = residency.stats(0, 0, 0, 0);
        assert_eq!(stats.soft_limit_bytes, 300);
        assert_eq!(stats.overflow_events, 1);
        assert_eq!(stats.peak_overflow_bytes, 200);

        residency.set_policy(ResidencyPolicy::new(1000, 900, 0));
        let stats = residency.stats(0, 0, 0, 0);
        assert_eq!(stats.soft_limit_bytes, 100);
        assert_eq!(stats.overflow_events, 2);
        assert_eq!(stats.peak_overflow_bytes, 400);
        assert_eq!(stats.cache_limit_bytes, 0);
    }

    #[test]
    fn manager_records_reuse_evictions_and_saturates_live_bytes() {
        let mut residency = manager(1000, 200, 300);
        residency.record_reuse();
        residency.record_reuse();
        residency.record_evictions(3, 128);
        let stats = residency.stats(1, 64, 0, 0);
        assert_eq!(stats.reuse_hits, 2);
        assert_eq!(stats.evictions, 3);
        assert_eq!(stats.evicted_bytes, 128);

        residency.admit_live(u64::MAX);
        residency.admit_live(10);
        assert_eq!(residency.live_bytes(), u64::MAX);
        let stats = residency.stats(0, 0, 0, 0);
        assert_eq!(stats.peak_live_bytes, u64::MAX);
        assert_eq!(stats.overflow_events, 2);
        assert_eq!(stats.peak_overflow_bytes, u64::MAX - 800);
        residency.release_live(u64::MAX);
        residency.release_live(1);
        assert_eq!(residency.live_bytes(), 0);
    }

    #[test]
    fn cache_expires_entries_that_stayed_idle_past_the_timeout() {
        let base = Instant::now();
        let mut cache = KeptCache::new();
        cache.insert_at("old", 1, 10, 100, base).expect("old entry");
        cache
            .insert_at("new", 2, 10, 100, base + Duration::from_secs(6))
            .expect("new entry");
        assert!(cache
            .expire_idle(base + Duration::from_secs(9), IDLE_TIMEOUT)
            .is_empty());
        let removed = cache.expire_idle(base + Duration::from_secs(11), IDLE_TIMEOUT);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].key, "old");
        assert_eq!(removed[0].bytes, 10);
        assert_eq!(cache.bytes(), 10);
        assert_eq!(cache.len(), 1);
        let removed = cache.expire_idle(base + Duration::from_secs(16), IDLE_TIMEOUT);
        assert_eq!(removed.len(), 1, "the timeout is inclusive");
        assert_eq!(removed[0].key, "new");
        assert!(cache.is_empty());
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn budget_resolution_uses_the_lower_of_device_and_a_valid_positive_override() {
        assert_eq!(resolve_budget_bytes(5 * GIB, None), 5 * GIB);
        assert_eq!(resolve_budget_bytes(5 * GIB, Some("10240")), 5 * GIB);
        assert_eq!(resolve_budget_bytes(5 * GIB, Some("4096")), 4 * GIB);
        assert_eq!(resolve_budget_bytes(5 * GIB, Some("0")), 5 * GIB);
        assert_eq!(resolve_budget_bytes(5 * GIB, Some("bad")), 5 * GIB);
        assert_eq!(resolve_budget_bytes(0, Some("512")), 512 * MIB);
    }

    #[test]
    fn budget_bands_follow_thresholds_with_a_drop_guard() {
        // 25 GiB divides evenly by 100, so each sample is exactly that percent of budget.
        let policy = ResidencyPolicy::from_budget(25 * GIB);
        let sample = |fraction: u64| policy.budget_bytes() / 100 * fraction;
        let cases = [
            (sample(40), PressureTier::Calm, PressureTier::Calm),
            (sample(70), PressureTier::Calm, PressureTier::Steady),
            (sample(80), PressureTier::Calm, PressureTier::Warm),
            (sample(88), PressureTier::Calm, PressureTier::Critical),
            (
                policy.budget_bytes(),
                PressureTier::Calm,
                PressureTier::Over,
            ),
            // 86 + 4 still guards Critical; 83 falls to Warm.
            (sample(86), PressureTier::Critical, PressureTier::Critical),
            (sample(83), PressureTier::Critical, PressureTier::Warm),
            // Above 70 but inside Warm's guard: stays Warm instead of falling to Steady.
            (sample(77), PressureTier::Warm, PressureTier::Warm),
            (sample(75), PressureTier::Warm, PressureTier::Steady),
            // Over persists past target and releases at the target.
            (
                policy.target_bytes() + 1,
                PressureTier::Over,
                PressureTier::Over,
            ),
            (
                policy.target_bytes(),
                PressureTier::Over,
                PressureTier::Critical,
            ),
        ];
        for (used, before, expected) in cases {
            assert_eq!(
                policy.tier_for(used, before),
                expected,
                "used={used} before={before:?}"
            );
        }
        assert_eq!(
            ResidencyPolicy::disabled().tier_for(u64::MAX, PressureTier::Over),
            PressureTier::Calm
        );
        assert_eq!(PressureTier::Calm.name(), "calm");
        assert_eq!(PressureTier::Over.name(), "over_budget");
    }

    #[test]
    fn warm_cache_room_never_reaches_critical_and_high_tiers_hold_no_idle_cache() {
        let policy = ResidencyPolicy::from_budget(8 * GIB);
        let mut residency = ResidencyManager::new(policy);
        let live = (policy.budget_bytes() as u128 * 85 / 100) as u64;
        residency.admit_live(live);
        residency.observe_usage(live);
        assert_eq!(residency.tier(), PressureTier::Warm);
        assert!(!residency.should_drop_cache());

        let critical_edge = (88_u128 * u128::from(policy.budget_bytes())).div_ceil(100) as u64;
        let under_critical = critical_edge - 1 - live;
        let under_target = policy.target_bytes() - live - policy.reserve_bytes();
        let expected = policy
            .cache_limit_bytes()
            .min(under_critical)
            .min(under_target);
        assert_eq!(residency.cache_room(), expected);
        assert!(under_critical < under_target);
        assert!(residency.cache_room() < policy.cache_limit_bytes());
        assert!(
            u128::from(live + residency.cache_room()) * 100
                < 88_u128 * u128::from(policy.budget_bytes())
        );

        let mut critical = ResidencyManager::new(policy);
        let critical_live = (policy.budget_bytes() as u128 * 89 / 100) as u64;
        critical.admit_live(critical_live);
        critical.observe_usage(critical_live);
        assert_eq!(critical.tier(), PressureTier::Critical);
        assert!(critical.should_drop_cache());
        assert_eq!(critical.cache_room(), 0);
        assert_eq!(critical.trim_goal_before(0), 0);

        let mut at_budget = ResidencyManager::new(policy);
        at_budget.admit_live(policy.budget_bytes());
        at_budget.observe_usage(policy.budget_bytes());
        assert_eq!(at_budget.tier(), PressureTier::Over);
        assert!(at_budget.should_drop_cache());
        assert_eq!(at_budget.cache_room(), 0);
        assert!(!at_budget.recovering());
    }

    #[test]
    fn spill_window_needs_consecutive_calm_samples_under_the_floor() {
        let policy = ResidencyPolicy::from_budget(9 * GIB);
        let floor = policy.target_bytes() - policy.reserve_bytes();
        let over = policy.budget_bytes() + 128 * MIB;
        let mut residency = ResidencyManager::new(policy);
        assert_eq!(residency.observe_usage(over), Some(true));
        assert_eq!(
            residency.observe_usage(over),
            None,
            "a second spill does not restart as a new entry"
        );
        // Above the floor, even under target, the window stays open.
        for _ in 0..180 {
            assert_eq!(residency.observe_usage(floor + MIB), None);
        }
        assert!(residency.recovering());
        assert!(residency.should_drop_cache());
        // Build most of a calm run, bounce above the floor, then complete a full run.
        for _ in 0..100 {
            assert_eq!(residency.observe_usage(floor - MIB), None);
        }
        assert_eq!(residency.observe_usage(floor + 1), None);
        for _ in 0..RECOVERY_CALM_FRAMES - 1 {
            assert_eq!(residency.observe_usage(floor - 2 * MIB), None);
        }
        assert_eq!(residency.observe_usage(floor - 2 * MIB), Some(false));
        assert!(!residency.recovering());
        assert_eq!(residency.observe_usage(over), Some(true));
    }

    #[test]
    fn spill_window_times_out_and_a_new_spill_restarts_it() {
        let policy = ResidencyPolicy::from_budget(12 * GIB);
        let over = policy.budget_bytes() + 1;
        let high_but_under = policy.target_bytes() - MIB;
        let mut residency = ResidencyManager::new(policy);
        assert_eq!(residency.observe_usage(over), Some(true));
        for _ in 0..RECOVERY_MAX_FRAMES - 1 {
            assert_eq!(residency.observe_usage(high_but_under), None);
        }
        assert_eq!(residency.observe_usage(over), None);
        for _ in 0..RECOVERY_MAX_FRAMES - 1 {
            assert_eq!(residency.observe_usage(high_but_under), None);
        }
        assert!(residency.recovering());
        assert_eq!(residency.observe_usage(high_but_under), Some(false));
        assert!(!residency.recovering());
    }

    #[test]
    fn commit_reclaim_retries_once_and_blocks_reentry() {
        assert!(commit_give_back_enabled(None));
        assert!(commit_give_back_enabled(Some("yes")));
        assert!(!commit_give_back_enabled(Some("0")));
        assert!(!commit_give_back_enabled(Some(" OFF ")));
        assert!(is_commit_oom_hresult(HRESULT_E_OUTOFMEMORY));
        assert!(is_commit_oom_hresult(HRESULT_NOT_ENOUGH_MEMORY));
        assert!(is_commit_oom_hresult(HRESULT_COMMITMENT_LIMIT));
        assert!(!is_commit_oom_hresult(0x8007_0057));
        assert!(!is_commit_oom_hresult(0x887a_0005));

        let mut recovery = CommitRecovery::default();
        let (mut calls, mut reclaims) = (0, 0);
        let got: Result<u32, u32> = recovery.retry_once(
            true,
            |code| is_commit_oom_hresult(*code),
            || {
                reclaims += 1;
                4096
            },
            || {
                calls += 1;
                if calls == 1 {
                    Err(HRESULT_E_OUTOFMEMORY)
                } else {
                    Ok(5)
                }
            },
        );
        assert_eq!((got, calls, reclaims), (Ok(5), 2, 1));
        assert_eq!(
            recovery.stats(),
            CommitStats {
                refused: 1,
                recovered: 1,
                refused_again: 0,
                reclaimed_bytes: 4096,
            }
        );

        let mut recovery = CommitRecovery::default();
        let (mut calls, mut reclaims) = (0, 0);
        let got: Result<u32, u32> = recovery.retry_once(
            true,
            |code| is_commit_oom_hresult(*code),
            || {
                reclaims += 1;
                0
            },
            || {
                calls += 1;
                Err(HRESULT_E_OUTOFMEMORY)
            },
        );
        assert_eq!((got, calls, reclaims), (Err(HRESULT_E_OUTOFMEMORY), 2, 1));
        assert_eq!(
            recovery.stats(),
            CommitStats {
                refused: 1,
                recovered: 0,
                refused_again: 1,
                reclaimed_bytes: 0,
            }
        );

        for (enabled, code) in [(false, HRESULT_E_OUTOFMEMORY), (true, 0x8007_0057)] {
            let mut recovery = CommitRecovery::default();
            let mut calls = 0;
            let got: Result<u32, u32> = recovery.retry_once(
                enabled,
                |code| is_commit_oom_hresult(*code),
                || panic!("no reclaim"),
                || {
                    calls += 1;
                    Err(code)
                },
            );
            assert_eq!((got, calls), (Err(code), 1));
        }

        // A nested reclaim on the same thread must not run its own reclaim or retry.
        let mut outer = CommitRecovery::default();
        let mut inner = CommitRecovery::default();
        let (mut outer_calls, mut inner_calls, mut inner_reclaims) = (0, 0, 0);
        let got: Result<u32, u32> = outer.retry_once(
            true,
            |code| is_commit_oom_hresult(*code),
            || {
                let nested: Result<u32, u32> = inner.retry_once(
                    true,
                    |code| is_commit_oom_hresult(*code),
                    || {
                        inner_reclaims += 1;
                        1
                    },
                    || {
                        inner_calls += 1;
                        Err(HRESULT_E_OUTOFMEMORY)
                    },
                );
                assert_eq!(nested, Err(HRESULT_E_OUTOFMEMORY));
                777
            },
            || {
                outer_calls += 1;
                if outer_calls == 1 {
                    Err(HRESULT_E_OUTOFMEMORY)
                } else {
                    Ok(9)
                }
            },
        );
        assert_eq!(
            (got, outer_calls, inner_calls, inner_reclaims),
            (Ok(9), 2, 1, 0)
        );
        assert_eq!(outer.stats().reclaimed_bytes, 777);
        assert_eq!(inner.stats().refused, 1);
        assert_eq!(inner.stats().recovered, 0);
    }

    #[test]
    fn a_disabled_policy_never_records_overflow() {
        let mut residency = ResidencyManager::new(ResidencyPolicy::disabled());
        residency.admit_live(1000);
        assert_eq!(residency.live_bytes(), 1000);
        assert_eq!(residency.peak_live_bytes(), 1000);
        assert_eq!(residency.cache_room(), 0);
        assert_eq!(residency.trim_goal_before(10), 0);
        residency.set_policy(ResidencyPolicy::disabled());
        let stats = residency.stats(0, 0, 0, 0);
        assert_eq!(stats.overflow_events, 0);
        assert_eq!(stats.peak_overflow_bytes, 0);

        let mut residency = manager(1000, 200, 300);
        residency.admit_live(900);
        assert_eq!(residency.stats(0, 0, 0, 0).overflow_events, 1);
        residency.set_policy(ResidencyPolicy::disabled());
        let stats = residency.stats(0, 0, 0, 0);
        assert_eq!(stats.overflow_events, 1, "disabling adds no overflow event");
        assert_eq!(stats.peak_overflow_bytes, 100);
    }

    #[test]
    fn budget_override_parsing_accepts_only_positive_megabytes() {
        assert_eq!(parse_budget_override_bytes(None), None);
        assert_eq!(parse_budget_override_bytes(Some("")), None);
        assert_eq!(parse_budget_override_bytes(Some("   ")), None);
        assert_eq!(parse_budget_override_bytes(Some("0")), None);
        assert_eq!(parse_budget_override_bytes(Some("-1")), None);
        assert_eq!(parse_budget_override_bytes(Some("abc")), None);
        assert_eq!(parse_budget_override_bytes(Some("1.5")), None);
        assert_eq!(parse_budget_override_bytes(Some("10240")), Some(10 * GIB));
        assert_eq!(parse_budget_override_bytes(Some(" 512 ")), Some(512 * MIB));
        assert_eq!(
            parse_budget_override_bytes(Some(&u64::MAX.to_string())),
            Some(u64::MAX)
        );
    }
}
