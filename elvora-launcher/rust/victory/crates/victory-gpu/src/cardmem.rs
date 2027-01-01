//! The card's memory as one budget for the layer, after larp-more-better
//! (`crates/larp-gpu/src/cardmem.rs`, `cardmem/trim.rs`, `cardmem/commit.rs`
//! and `heaps.rs`; GPL-3.0-or-later). Four things are taken from it:
//!
//! - **One target.** The layer aims to stay under the budget less a margin
//!   ([`Figures::target`]: a sixteenth of the budget, at least 256 MiB), not
//!   under the raw budget: what no pool names (the runtime's and the driver's
//!   own) grows with the budget too. `VICTORY_CARD_BUDGET_MB` asks for a
//!   lower budget (the lower of it and the system's holds), and
//!   `VICTORY_CARD_BUDGET_PERCENT` (50 to 95) caps it to that share of the
//!   system's budget, as larp's `--card-budget` and `LARP_CARD_BUDGET_PERCENT`.
//! - **Tiers.** Use against budget gives a tier: calm under 70 %, steady
//!   from 70 %, warm from 80 %, critical from 88 %, over from 100 %. Leaving
//!   a tier takes 5 points less than entering it (hysteresis). On a computer
//!   whose memory the card shares (this 8 GB Mac: the system's count for the
//!   card said 1520 MB in use while macOS counted 5.2 GB of IOAccelerator
//!   for the process, at 11 GB of footprint), short RAM raises the tier to at
//!   least critical: the card cannot get memory the computer does not have,
//!   whatever the count for the card says.
//! - **The cache goes first.** Empty pool blocks of the layer's texture and
//!   staging pools are its cache: kept at 1 or 2 on a small card (larp's
//!   `LARP_HEAP_SPARES`: 1, or 2 on a card of 20 GiB and more; this fork kept
//!   up to 64 blocks, 4 GiB, below 85 % of the budget), fewer near the
//!   target (0 on a tight budget under 10 GiB; 1 above), none over it or
//!   while RAM is short. Staging blocks (the PC's memory) keep 8 with room,
//!   1 on a tight card or a computer of 32 GiB and less, 0 over the target or
//!   with commit short. New host copies the title's textures could go without
//!   (the texture queue) and new card copies of title buffers stop while RAM
//!   is short or the card is near its target: they are placed in the PC's
//!   memory instead. Whole copies of large title buffers stop while the card
//!   is over its target or RAM is short: the ranges asked of them are served
//!   as windows or in place instead ([`deny_whole_buffers`]).
//! - **Reclaim and one retry.** An allocation refused with
//!   `E_OUTOFMEMORY` (or the commit limit) drops every empty pool block at
//!   once and is tried again strictly once (`VICTORY_COMMIT_GIVE_BACK=0`
//!   turns this off).
//!
//! [`report`] says one line with the figures, the tier and what the layer
//! holds by pool (host textures: the queue and the render targets, card
//! copies and their "before" twins, copies of title memory, the two pools).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// A card whose budget is under this is tight (larp `TIGHT_BUDGET`): 10 GiB.
const TIGHT_BUDGET: u64 = 10 << 30;
/// A card of this budget and more keeps 2 empty blocks (larp `large_card`).
const BIG_CARD: u64 = 20 << 30;
/// The least margin between the budget and the target: 256 MiB.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of the reserve kept before the target: 256 MiB to 1 GiB.
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;
/// Points below a tier's entry at which it is left again.
const HYSTERESIS: u64 = 5;
/// The most empty texture blocks kept (larp `CARD_SPARES_LARGE`).
const CARD_SPARES_BIG: usize = 2;
/// Empty blocks kept with plenty of room, as `crate::pool::STAGING_KEPT`.
const STAGING_SPARES: usize = 8;
/// Empty blocks kept while a pool does not keep its freed blocks
/// (`crate::pool::SPARE`).
const SPARE_BASE: usize = 2;

/// Use against the budget, in tiers (larp `cardmem::trim::rules::Tier`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum Tier {
    /// Under 70 % of the budget: nothing to do.
    Calm = 0,
    /// From 70 %: the cache (empty pool blocks) keeps one block less.
    Steady = 1,
    /// From 80 %.
    Warm = 2,
    /// From 88 %, or while RAM is short: no cache, no new copies the title's
    /// textures could go without.
    Critical = 3,
    /// From 100 %: past the budget the system moves the card's memory into
    /// the PC's, which ended runs 20 and 24.
    Over = 4,
}

impl Tier {
    const ALL: [Tier; 5] = [Tier::Calm, Tier::Steady, Tier::Warm, Tier::Critical, Tier::Over];

    fn of(level: u8) -> Tier {
        Tier::ALL[usize::from(level).min(Tier::ALL.len() - 1)]
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Tier::Calm => "calm",
            Tier::Steady => "steady",
            Tier::Warm => "warm",
            Tier::Critical => "critical",
            Tier::Over => "over",
        }
    }

    /// Use, in percent of the budget, at which the tier is entered.
    const fn entry(self) -> u64 {
        match self {
            Tier::Calm => 0,
            Tier::Steady => 70,
            Tier::Warm => 80,
            Tier::Critical => 88,
            Tier::Over => 100,
        }
    }

    fn of_percent(percent: u64) -> Tier {
        let mut out = Tier::Calm;
        for t in Tier::ALL {
            if percent >= t.entry() {
                out = t;
            }
        }
        out
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Figures {
    /// The budget: the system's, or the one `VICTORY_CARD_BUDGET_MB` or
    /// `VICTORY_CARD_BUDGET_PERCENT` asks for where it is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of it,
    /// at least 256 MiB.
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The room kept free near the target (larp `Figures::reserve`): a
    /// sixteenth of the budget, 256 MiB to 1 GiB.
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }

    /// Whether the system's count is past the budget itself.
    pub(crate) fn over_budget(&self) -> bool {
        self.budget != 0 && self.used > self.budget
    }

    /// Whether the system's count is past the target ([`Self::target`]).
    pub(crate) fn over_target(&self) -> bool {
        self.budget != 0 && self.used > self.target()
    }

    /// Whether the use is within [`Self::reserve`] of the target.
    pub(crate) fn near_target(&self) -> bool {
        self.used.saturating_add(self.reserve()) >= self.target()
    }

    /// Whether the budget is that of a tight card (under 10 GiB).
    pub(crate) fn tight_budget(&self) -> bool {
        self.budget < TIGHT_BUDGET
    }
}

/// Use in percent of the budget.
fn share_percent(f: &Figures) -> u64 {
    if f.budget == 0 {
        return 0;
    }
    ((u128::from(f.used) * 100) / u128::from(f.budget)).min(u128::from(u64::MAX)) as u64
}

/// The tier for `percent`, held at `previous` until the use falls
/// [`HYSTERESIS`] points below the previous tier's entry; raised to
/// [`Tier::Critical`] while RAM is short (the card shares the computer's
/// memory and the system's count for the card lags behind it).
fn tier_for(percent: u64, previous: Tier, ram_short: bool) -> Tier {
    let raw = Tier::of_percent(percent);
    let mut t = if previous > raw && percent.saturating_add(HYSTERESIS) >= previous.entry() {
        previous
    } else {
        raw
    };
    if ram_short && t < Tier::Critical {
        t = Tier::Critical;
    }
    t
}

/// `VICTORY_CARD_BUDGET_MB`: a lower budget for the card (0 or unset: none).
fn asked_budget() -> Option<u64> {
    static ASKED: OnceLock<Option<u64>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        std::env::var("VICTORY_CARD_BUDGET_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&mb| mb > 0)
            .map(|mb| mb << 20)
    })
}

/// `VICTORY_CARD_BUDGET_PERCENT`: share of the system's budget to hold the
/// layer to (50 to 95; 0 or unset: none), as larp's `LARP_CARD_BUDGET_PERCENT`.
fn budget_percent() -> Option<u64> {
    static PERCENT: OnceLock<Option<u64>> = OnceLock::new();
    *PERCENT.get_or_init(|| {
        std::env::var("VICTORY_CARD_BUDGET_PERCENT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&p| p > 0)
            .map(|p| p.clamp(50, 95))
    })
}

/// `VICTORY_HEAP_SPARES`: empty pool blocks kept (1 to 32), as larp's
/// `LARP_HEAP_SPARES` (0 or unset: by the card, [`CARD_SPARES_BIG`] or 1).
fn heap_spares() -> Option<usize> {
    static SPARES: OnceLock<Option<usize>> = OnceLock::new();
    *SPARES.get_or_init(|| {
        std::env::var("VICTORY_HEAP_SPARES")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .map(|n| n.clamp(1, 32))
    })
}

/// The budget the layer goes by, from the system's budget in bytes.
fn capped_budget(system: u64, percent: Option<u64>, asked: Option<u64>) -> u64 {
    let mut budget = system;
    if let Some(p) = percent {
        budget = budget.min((u128::from(system) * u128::from(p) / 100) as u64);
    }
    if let Some(a) = asked {
        budget = budget.min(a);
    }
    budget
}

/// [`Figures`] from the system's reading (`[budget, used, shared budget,
/// shared used]` from `Host::video_memory`), with the budget caps applied.
pub(crate) fn figures_from(memory: Option<[u64; 4]>) -> Option<Figures> {
    let [budget, used, ..] = memory?;
    if budget == 0 {
        return None;
    }
    Some(Figures { budget: capped_budget(budget, budget_percent(), asked_budget()), system: budget, used })
}

/// [`Figures`] now, from the system's reading.
pub(crate) fn figures() -> Option<Figures> {
    figures_from(crate::host::host().and_then(|h| h.video_memory()))
}

/// The tier last worked out by [`tick`].
static TIER: AtomicU8 = AtomicU8::new(Tier::Calm as u8);

pub(crate) fn tier() -> Tier {
    Tier::of(TIER.load(Ordering::Relaxed))
}

/// Bytes of RAM the computer is short of now, as `resource::ram_excess_now`:
/// 0 when its memory is not short.
pub(crate) fn ram_short_mib() -> u64 {
    crate::resource::ram_excess_now() >> 20
}

/// Whether RAM is short now.
pub(crate) fn ram_short() -> bool {
    crate::resource::ram_excess_now() > 0
}

/// Whether new host copies the title's textures could go without (the
/// texture queue) and new card copies of title buffers are refused now:
/// RAM is short, or the card is near its target.
pub(crate) fn deny_new_copies(memory: Option<[u64; 4]>) -> bool {
    ram_short() || figures_from(memory).is_some_and(|f| f.near_target())
}

/// Whether a large title buffer is served as windows or in place rather
/// than copied whole: the card is over its target, or RAM is short.
fn whole_buffers_denied(f: Option<Figures>, ram_short: bool) -> bool {
    ram_short || f.is_some_and(|f| f.over_target())
}

/// [`whole_buffers_denied`] from the system's reading: new whole host copies
/// of large title buffers are not made; the ranges asked of them are served
/// as windows or in place instead.
pub(crate) fn deny_whole_buffers(memory: Option<[u64; 4]>) -> bool {
    whole_buffers_denied(figures_from(memory), ram_short())
}

/// Empty texture blocks the layer keeps for reuse (larp `heaps.rs`
/// `card_spares` and `card_pressure_spare_limit`): none over the target or
/// while RAM is short; 1 near the target on a card that is not tight, none on
/// a tight one; otherwise 1, or 2 on a card of 20 GiB and more
/// (`VICTORY_HEAP_SPARES` overrides). With freed blocks not kept, the pool's
/// own [`SPARE_BASE`]; over target or RAM short drops every empty block first.
pub(crate) fn texture_spares(f: Option<Figures>, keep_freed: bool, pressured: bool, ram_short: bool) -> usize {
    let Some(f) = f else {
        return SPARE_BASE;
    };
    if f.used > f.target() {
        return 0;
    }
    if f.near_target() || ram_short {
        return usize::from(!f.tight_budget() && !ram_short && keep_freed && !pressured);
    }
    if !keep_freed || pressured {
        return SPARE_BASE;
    }
    if let Some(n) = heap_spares() {
        return n;
    }
    if f.budget >= BIG_CARD { CARD_SPARES_BIG } else { 1 }
}

/// Empty staging blocks (the PC's memory) the layer keeps: none with commit
/// short or RAM short; 1 under pressure, on a tight card, on a computer of
/// 32 GiB and less, or near the target; otherwise [`STAGING_SPARES`].
pub(crate) fn staging_spares(
    f: Option<Figures>,
    keep_freed: bool,
    pressured: bool,
    ram_short: bool,
    critical_commit: bool,
    limited_host_ram: bool,
) -> usize {
    if critical_commit || ram_short {
        return 0;
    }
    if !keep_freed {
        return SPARE_BASE;
    }
    if pressured {
        return 1;
    }
    match f {
        Some(f) if f.tight_budget() || limited_host_ram || f.near_target() || f.over_budget() => 1,
        _ => STAGING_SPARES,
    }
}

/// Once a second, from `host::sweep`: works out the tier (with hysteresis
/// and the RAM rule) and says the line when the tier changes.
pub(crate) fn tick() {
    let Some(f) = figures() else {
        return;
    };
    let previous = tier();
    let t = tier_for(share_percent(&f), previous, ram_short());
    TIER.store(t as u8, Ordering::Relaxed);
    if t != previous {
        report(if t > previous { "rose" } else { "fell" });
    }
}

/// Logs the card memory line: the figures, the tier, and what the layer
/// holds by pool. Said at the monitor summary and when the tier changes.
pub(crate) fn report(when: &str) {
    let Some(f) = figures() else {
        return;
    };
    let percent = share_percent(&f);
    let t = tier();
    let [host_textures, host_texture_bytes, queue] = crate::resource::host_texture_account();
    let [card_copies, card_twins] = crate::shadow::card_bytes_now();
    let copies = crate::shadow::copies_bytes_now();
    let [texture_pool, texture_spares, staging_pool, staging_spares] = crate::pool::account();
    let targets = host_texture_bytes.saturating_sub(queue);
    tracing::info!(
        percent,
        budget_mb = f.budget >> 20,
        target_mb = f.target() >> 20,
        used_mb = f.used >> 20,
        host_textures_mb = host_texture_bytes >> 20,
        host_texture_count = host_textures,
        queue_mb = queue >> 20,
        targets_mb = targets >> 20,
        card_copies_mb = card_copies >> 20,
        card_twins_mb = card_twins >> 20,
        copies_mb = copies >> 20,
        texture_pool_mb = texture_pool >> 20,
        texture_spares,
        staging_pool_mb = staging_pool >> 20,
        staging_spares,
        ram_short_mib = ram_short_mib(),
        "card memory {when}: tier {t} ({percent}% of the budget), budget {} MB, target {} MB, in use {} MB; the layer holds: host textures {} MB ({}: queue {} MB, targets {} MB), card copies {} MB (+ {} MB before twins), copies of title memory {} MB, texture pool {} MB ({} spare blocks), staging {} MB ({} spare blocks); RAM short {} MB",
        f.budget >> 20,
        f.target() >> 20,
        f.used >> 20,
        host_texture_bytes >> 20,
        host_textures,
        queue >> 20,
        targets >> 20,
        card_copies >> 20,
        card_twins >> 20,
        copies >> 20,
        texture_pool >> 20,
        texture_spares,
        staging_pool >> 20,
        staging_spares,
        ram_short_mib(),
        t = t.name(),
    );
}

/// Whether an allocation refused is tried again after the emergency reclaim
/// (`VICTORY_COMMIT_GIVE_BACK=0` turns it off; on by default, as larp's
/// `LARP_COMMIT_GIVE_BACK`).
fn give_back_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VICTORY_COMMIT_GIVE_BACK").as_deref(),
            Ok("0") | Ok("off") | Ok("false") | Ok("no")
        )
    })
}

/// Whether `error` is one of the refusals the emergency reclaim answers:
/// `E_OUTOFMEMORY`, `ERROR_NOT_ENOUGH_MEMORY` or `ERROR_COMMITMENT_LIMIT`
/// (larp `cardmem/commit.rs`).
fn is_refusal(error: &windows::core::Error) -> bool {
    use windows::Win32::Foundation::E_OUTOFMEMORY;
    use windows::core::HRESULT;
    let code = error.code();
    code == E_OUTOFMEMORY || code == HRESULT::from_win32(8) || code == HRESULT::from_win32(1455)
}

/// Drops every empty pool block now (the layer's cache) and returns the
/// bytes freed. Called when an allocation was refused.
pub(crate) fn reclaim() -> u64 {
    let freed = crate::pool::trim_all();
    tracing::info!(
        freed_mb = freed >> 20,
        tier = tier().name(),
        "card memory: gave the layer's empty pool blocks back after an allocation was refused"
    );
    freed
}

/// Runs `make`; when it is refused for want of memory and the reclaim is on
/// (`VICTORY_COMMIT_GIVE_BACK`), runs [`reclaim`] and runs `make` again,
/// strictly once (larp `cardmem::commit::retry`).
pub(crate) fn retry_oom<T>(mut make: impl FnMut() -> windows::core::Result<T>) -> windows::core::Result<T> {
    match make() {
        Err(e) if give_back_on() && is_refusal(&e) => {
            reclaim();
            let again = make();
            match &again {
                Ok(_) => tracing::info!(error = %e, "card memory: allocation recovered on single retry after emergency reclaim"),
                Err(e2) => tracing::warn!(
                    error = %e2,
                    first = %e,
                    "card memory: allocation still refused after emergency reclaim and single retry"
                ),
            }
            again
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    fn figures(used_mb: u64) -> Figures {
        let budget = 5461 * MIB;
        Figures { budget, system: budget, used: used_mb * MIB }
    }

    #[test]
    fn target_keeps_a_margin_of_a_sixteenth_at_least_256_mib() {
        // The 8 GB Mac's budget: 5461 MB, a sixteenth 341.3 MB, target 5119.7 MB.
        assert_eq!(figures(0).target(), 5461 * MIB - 5461 * MIB / 16);
        // A 2 GiB budget: a sixteenth 128 MB, the least margin 256 MB holds.
        let small = Figures { budget: 2 * GIB, system: 2 * GIB, used: 0 };
        assert_eq!(small.target(), 2 * GIB - 256 * MIB);
        // The reserve: 256 MB to 1 GiB.
        assert_eq!(small.reserve(), 256 * MIB);
        assert_eq!(figures(0).reserve(), 5461 * MIB / 16);
        assert_eq!(Figures { budget: 64 * GIB, system: 64 * GIB, used: 0 }.reserve(), GIB);
    }

    #[test]
    fn budget_caps_hold_the_lower_of_system_percent_and_asked() {
        let system = 16 * GIB;
        assert_eq!(capped_budget(system, None, None), system);
        assert_eq!(capped_budget(system, Some(75), None), 12 * GIB);
        assert_eq!(capped_budget(system, Some(75), Some(8 * GIB)), 8 * GIB);
        assert_eq!(capped_budget(system, Some(75), Some(20 * GIB)), 12 * GIB);
        // Tight under 10 GiB; the 8 GB Mac's 5461 MB is tight, 16 GiB is not.
        assert!(figures(0).tight_budget());
        assert!(!Figures { budget: 12 * GIB, system: 12 * GIB, used: 0 }.tight_budget());
    }

    #[test]
    fn tiers_follow_use_and_leave_with_hysteresis() {
        assert_eq!(Tier::of_percent(0), Tier::Calm);
        assert_eq!(Tier::of_percent(69), Tier::Calm);
        assert_eq!(Tier::of_percent(70), Tier::Steady);
        assert_eq!(Tier::of_percent(79), Tier::Steady);
        assert_eq!(Tier::of_percent(80), Tier::Warm);
        assert_eq!(Tier::of_percent(87), Tier::Warm);
        assert_eq!(Tier::of_percent(88), Tier::Critical);
        assert_eq!(Tier::of_percent(99), Tier::Critical);
        assert_eq!(Tier::of_percent(100), Tier::Over);
        assert_eq!(Tier::of_percent(180), Tier::Over);
        // Holding warm from 77 % (within 5 points of 80), dropping at 74 %.
        assert_eq!(tier_for(77, Tier::Warm, false), Tier::Warm);
        assert_eq!(tier_for(74, Tier::Warm, false), Tier::Steady);
        assert_eq!(tier_for(84, Tier::Critical, false), Tier::Critical);
        assert_eq!(tier_for(82, Tier::Critical, false), Tier::Warm);
        // Climbing never waits.
        assert_eq!(tier_for(88, Tier::Warm, false), Tier::Critical);
        // Shared memory: short RAM raises the tier to critical, never lowers it.
        assert_eq!(tier_for(28, Tier::Calm, true), Tier::Critical);
        assert_eq!(tier_for(99, Tier::Calm, true), Tier::Critical);
        // Over stays while the use is high; with the use fallen far it leaves.
        assert_eq!(tier_for(99, Tier::Over, true), Tier::Over);
        assert_eq!(tier_for(28, Tier::Over, true), Tier::Critical);
    }

    #[test]
    fn near_target_is_one_reserve_below_the_target_and_over_past_the_budget() {
        let f = figures(0);
        // Target 5120 MB, reserve 341 MB: near from 4779 MB on.
        assert!(!Figures { used: 4778 * MIB, ..f }.near_target());
        assert!(Figures { used: 4779 * MIB, ..f }.near_target());
        assert!(Figures { used: 5120 * MIB, ..f }.near_target());
        assert!(!f.over_budget());
        assert!(Figures { used: 5462 * MIB, ..f }.over_budget());
        assert_eq!(share_percent(&Figures { used: 2730 * MIB, ..f }), 49);
    }

    #[test]
    fn whole_buffers_stop_over_the_target_or_with_ram_short() {
        let f = figures(0);
        let target = f.target();
        // Under the target (even within the reserve): whole copies go on.
        assert!(!whole_buffers_denied(Some(figures(0)), false));
        assert!(!whole_buffers_denied(Some(Figures { used: target - MIB, ..f }), false));
        // At the target, not over it.
        assert!(!whole_buffers_denied(Some(Figures { used: target, ..f }), false));
        // Past it, or with RAM short, whatever the card's count says.
        assert!(whole_buffers_denied(Some(Figures { used: target + MIB, ..f }), false));
        assert!(whole_buffers_denied(Some(figures(0)), true));
        assert!(whole_buffers_denied(None, true));
        assert!(!whole_buffers_denied(None, false));
        // Without a budget nothing is over the target.
        assert!(!Figures { budget: 0, system: 0, used: 1 }.over_target());
    }

    #[test]
    fn spares_are_the_cache_and_go_first() {
        let budget = |b: u64, used: u64| Figures { budget: b, system: b, used };
        // Small card with room: 1 empty block (larp: 1; 2 on 20 GiB and more).
        assert_eq!(texture_spares(Some(budget(5461 * MIB, 0)), true, false, false), 1);
        assert_eq!(texture_spares(Some(budget(24 * GIB, 0)), true, false, false), 2);
        // Near target: none on a tight card, one above 10 GiB.
        let f = budget(5461 * MIB, 0);
        let near = Figures { used: f.target() - f.reserve() + MIB, ..f };
        assert_eq!(texture_spares(Some(near), true, false, false), 0);
        let big = budget(24 * GIB, 0);
        let big_near = Figures { used: big.target() - big.reserve() + MIB, ..big };
        assert_eq!(texture_spares(Some(big_near), true, false, false), 1);
        // Over the target: none, even on a big card.
        let over = Figures { used: f.target() + 2 * MIB, ..f };
        assert_eq!(texture_spares(Some(over), true, false, false), 0);
        // RAM short: none on a tight card.
        assert_eq!(texture_spares(Some(f), true, false, true), 0);
        // Not keeping freed blocks, under pressure, or no figures: the old base.
        assert_eq!(texture_spares(Some(f), false, false, false), SPARE_BASE);
        assert_eq!(texture_spares(Some(f), true, true, false), SPARE_BASE);
        assert_eq!(texture_spares(None, true, false, false), SPARE_BASE);
        // Card pressure drops the cache first even when blocks are not kept
        // or host memory is under pressure.
        assert_eq!(texture_spares(Some(over), false, false, false), 0);
        assert_eq!(texture_spares(Some(over), true, true, false), 0);
        assert_eq!(texture_spares(Some(near), false, false, true), 0);
        assert_eq!(texture_spares(Some(big_near), true, true, false), 0);
    }

    #[test]
    fn staging_blocks_are_kept_for_the_pc_memory() {
        let f = Figures { budget: 5461 * MIB, system: 5461 * MIB, used: 1000 * MIB };
        // Tight card or 32 GiB computer: 1 block, 8 with room on a big one.
        assert_eq!(staging_spares(Some(f), true, false, false, false, true), 1);
        assert_eq!(staging_spares(Some(f), true, false, false, false, false), 1);
        let big = Figures { budget: 24 * GIB, system: 24 * GIB, used: 1000 * MIB };
        assert_eq!(staging_spares(Some(big), true, false, false, false, false), STAGING_SPARES);
        // Commit or RAM short: none. Pressure, near target, over budget: 1.
        assert_eq!(staging_spares(Some(big), true, false, false, true, false), 0);
        assert_eq!(staging_spares(Some(big), true, false, true, false, false), 0);
        assert_eq!(staging_spares(Some(big), true, true, false, false, false), 1);
        let near = Figures { used: big.target(), ..big };
        assert_eq!(staging_spares(Some(near), true, false, false, false, false), 1);
        assert_eq!(staging_spares(Some(big), false, false, false, false, false), SPARE_BASE);
    }

    #[test]
    fn refusals_are_e_out_of_memory_and_the_commit_limit() {
        use windows::Win32::Foundation::E_OUTOFMEMORY;
        use windows::core::HRESULT;
        assert!(is_refusal(&windows::core::Error::from(E_OUTOFMEMORY)));
        assert!(is_refusal(&windows::core::Error::from(HRESULT::from_win32(8))));
        assert!(is_refusal(&windows::core::Error::from(HRESULT::from_win32(1455))));
        assert!(!is_refusal(&windows::core::Error::from(HRESULT::from_win32(5))));
    }
}
