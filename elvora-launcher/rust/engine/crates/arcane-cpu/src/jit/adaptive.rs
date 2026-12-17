//! Bounded adaptive and profile-guided block policy.
//!
//! The profile is deliberately block-level. It records dispatch counts, branch outcomes and
//! fallthrough edges without instrumenting generated code. That keeps the normal translated path
//! unchanged and lets the engine choose a compilation level between dispatches.
//!
//! Level 3 is a real, conservative code-shape change: a hot block that repeatedly exits by
//! fallthrough may be replaced by one larger straight-line block. The existing translator emits
//! that block; no x86 semantics are guessed. If the larger block fails translation, validation or
//! executable-page publication, the previous page stays live.

use crate::arm64::OptimizationLevel;

/// Compilation levels used by the adaptive engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum CompilationLevel {
    /// No native page. The block runs in the interpreter.
    Interpreter = 0,
    /// Direct Part 3 translation without the Part 6 optimisation pass.
    Direct = 1,
    /// Standard Part 6 liveness and peephole optimisation.
    #[default]
    Optimized = 2,
    /// Profile-selected straight-line superblock using the optimised lowering.
    ProfileGuided = 3,
}

impl CompilationLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interpreter => "interpreter",
            Self::Direct => "direct",
            Self::Optimized => "optimized",
            Self::ProfileGuided => "profile-guided",
        }
    }

    /// Lowering used for generated code. `Interpreter` and `ProfileGuided` both use the existing
    /// optimised backend; the latter is a larger block shape, not a new emitter.
    pub const fn optimization(self) -> OptimizationLevel {
        match self {
            Self::Interpreter | Self::Direct => OptimizationLevel::None,
            Self::Optimized | Self::ProfileGuided => OptimizationLevel::Basic,
        }
    }

    pub const fn is_native(self) -> bool {
        !matches!(self, Self::Interpreter)
    }
}

/// Resource and promotion policy for adaptive compilation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdaptiveConfig {
    /// Off by default. The Part 12 execution path is unchanged unless a caller opts in.
    pub enabled: bool,
    /// Level used for the first native publication. `ProfileGuided` is clamped to `Optimized`;
    /// Level 3 needs profile evidence and is only reached by maintenance.
    pub initial_level: CompilationLevel,
    /// Executions at Level 1 before a Level 2 promotion is eligible.
    pub level2_after: u64,
    /// Executions at Level 2 before a Level 3 promotion is eligible.
    pub level3_after: u64,
    /// Minimum decoded instruction count for a Level 3 superblock.
    pub min_level3_instructions: usize,
    /// Maximum decoded instruction count for a Level 3 superblock.
    pub max_level3_instructions: usize,
    /// Maximum source bytes for a Level 3 superblock.
    pub max_level3_bytes: usize,
    /// Hard cap on live Level 3 profiles/pages.
    pub max_level3_blocks: usize,
    /// Profile entries retained. Cold entries are evicted first.
    pub max_profile_blocks: usize,
    /// Run epochs that must pass before another promotion attempt for one block.
    pub cooldown_runs: u64,
    /// Maximum successful promotions attempted by one maintenance pass.
    pub max_recompiles_per_pass: usize,
    /// Maintain automatically at the end of a `run` call.
    pub auto_maintain: bool,
}

impl Default for AdaptiveConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            initial_level: CompilationLevel::Optimized,
            level2_after: 16,
            level3_after: 64,
            min_level3_instructions: 8,
            max_level3_instructions: 64,
            max_level3_bytes: 1024,
            max_level3_blocks: 64,
            max_profile_blocks: 1024,
            cooldown_runs: 64,
            max_recompiles_per_pass: 2,
            auto_maintain: false,
        }
    }
}

/// Per-block profile. Counts saturate and the map is bounded by `max_profile_blocks`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockProfile {
    pub address: u64,
    pub executions: u64,
    pub guest_instructions: u64,
    /// Exits whose runtime kind was `Next`.
    pub fallthroughs: u64,
    /// Exits whose runtime kind was `Jump`.
    pub taken_branches: u64,
    pub calls: u64,
    pub returns: u64,
    /// Last observed fallthrough successor, used only as evidence for a superblock candidate.
    pub fallthrough_target: Option<u64>,
    /// Last observed successor for any exit kind. This records measured block edges, not a
    /// function or symbol claim.
    pub last_successor: Option<u64>,
    pub level: CompilationLevel,
    /// Monotonic run epoch of the last dispatch.
    pub last_seen_epoch: u64,
    /// Monotonic run epoch of the last promotion attempt.
    pub last_attempt_epoch: u64,
    pub recompile_attempts: u32,
    pub failures: u32,
    pub last_failure: Option<String>,
}

impl BlockProfile {
    pub(crate) fn new(address: u64, level: CompilationLevel, epoch: u64) -> Self {
        Self {
            address,
            executions: 0,
            guest_instructions: 0,
            fallthroughs: 0,
            taken_branches: 0,
            calls: 0,
            returns: 0,
            fallthrough_target: None,
            last_successor: None,
            level,
            last_seen_epoch: epoch,
            last_attempt_epoch: 0,
            recompile_attempts: 0,
            failures: 0,
            last_failure: None,
        }
    }
}

/// Cumulative adaptive counters for diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdaptiveStats {
    pub profile_blocks: usize,
    pub executions: u64,
    pub promotions: u64,
    pub recompiles: u64,
    pub failures: u64,
    pub level3_blocks: usize,
    pub cooldown_skips: u64,
    pub budget_skips: u64,
}

/// Bound for one maintenance pass. The pass never scans inactive blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaintenanceBudget {
    pub max_candidates: usize,
    pub max_recompiles: usize,
}

impl Default for MaintenanceBudget {
    fn default() -> Self {
        Self {
            max_candidates: 16,
            max_recompiles: 1,
        }
    }
}

/// One successful page replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecompileOutcome {
    pub address: u64,
    pub from: CompilationLevel,
    pub to: CompilationLevel,
    pub generated_bytes: usize,
    pub guest_instructions: usize,
}

/// Result of a bounded maintenance pass. Failures keep the previous page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    pub examined: usize,
    pub recompiled: usize,
    pub failures: usize,
    pub skipped_cooldown: usize,
    pub skipped_budget: usize,
    pub outcomes: Vec<RecompileOutcome>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_mapping_is_stable() {
        assert_eq!(
            CompilationLevel::Interpreter.optimization(),
            OptimizationLevel::None
        );
        assert_eq!(
            CompilationLevel::Direct.optimization(),
            OptimizationLevel::None
        );
        assert_eq!(
            CompilationLevel::Optimized.optimization(),
            OptimizationLevel::Basic
        );
        assert_eq!(
            CompilationLevel::ProfileGuided.optimization(),
            OptimizationLevel::Basic
        );
        assert!(CompilationLevel::ProfileGuided > CompilationLevel::Optimized);
        assert_eq!(
            AdaptiveConfig::default().initial_level,
            CompilationLevel::Optimized
        );
        assert!(!AdaptiveConfig::default().enabled);
    }
}
