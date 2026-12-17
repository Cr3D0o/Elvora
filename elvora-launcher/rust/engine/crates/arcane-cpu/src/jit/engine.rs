//! Basic-block JIT: plan, compile, cache and dispatch.
//!
//! This is deliberately a small dynamic compiler, not a whole-program optimizer. A block is
//! decoded with Part 2, translated once with Part 3, and executed by the interpreter until its
//! hotness threshold is reached. Only then is its already-translated word buffer copied to an RX
//! page. A block that executes once therefore never obtains executable memory.
//!
//! The engine owns no guest mappings. The caller supplies the [`Memory`] implementation used for
//! decode and cold execution, and a host pointer for guest address zero used by generated memory
//! operands. Generated code therefore runs only against a mapping the caller has committed; this
//! module does not guess or expand guest memory.

use super::adaptive::{
    AdaptiveConfig, AdaptiveStats, BlockProfile, CompilationLevel, MaintenanceBudget,
    MaintenanceReport, RecompileOutcome,
};
use super::cache::{
    source_sha256, CacheEntry, CacheHit, CacheIdentity, CacheLimits, CacheStats,
    InstructionBoundary, TranslationCache, CACHE_FORMAT_VERSION, JIT_ABI_VERSION,
    JIT_TRANSLATION_VERSION,
};
use super::error::JitError;
use super::memory::{ExecutablePage, JitPageLease};
use super::scheduler::TranslationPool;
use crate::arm64::{
    translate_with_options, BlockEnd, BlockExitKind, GuestContext, OptimizationLevel,
    OptimizationOptions, TranslatedBlock, TranslationErrorKind,
};
use crate::x86::{decode_at, ControlFlow, Instruction, MAX_INSTRUCTION_LEN};
use crate::{CpuError, GuestState, Interpreter, Memory};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Bounds and policy for one JIT engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitConfig {
    /// Number of interpreter executions before a block is published as native code. The first
    /// `hot_threshold` encounters stay cold; the next encounter compiles and runs the block.
    pub hot_threshold: u32,
    /// Maximum guest instructions decoded into one block.
    pub max_block_instructions: usize,
    /// Maximum source bytes decoded into one block.
    pub max_block_bytes: usize,
    /// Maximum blocks dispatched by one [`JitEngine::run`] call.
    pub max_blocks_per_run: usize,
    /// Maximum guest instructions attempted by one [`JitEngine::run`] call.
    pub max_instructions_per_run: u64,
    /// Maximum cached plans. This bounds translation work and retained source metadata; native
    /// pages are additionally bounded by one page per compiled plan.
    pub max_cached_blocks: usize,
    /// ARM64 lowering level. `Basic` is the safe Part 6 peephole/liveness pass; `None` keeps the
    /// original Part 3 fixed-shape output for differential measurements.
    pub optimization: OptimizationLevel,
    /// When the backend rejects a hot block, run that block through the existing interpreter
    /// instead of stopping. This changes performance, never instruction semantics, and is on by
    /// default for application compatibility. Decode and unsupported-control failures remain
    /// hard errors.
    pub interpreter_fallback: bool,
    /// Opt-in adaptive profiling and recompilation policy. Disabled by default, so the Part 12
    /// behaviour and cache identity are unchanged.
    pub adaptive: AdaptiveConfig,
}

impl Default for JitConfig {
    fn default() -> Self {
        Self {
            hot_threshold: 2,
            max_block_instructions: 128,
            max_block_bytes: 512,
            max_blocks_per_run: 100_000,
            max_instructions_per_run: 1_000_000,
            max_cached_blocks: 4096,
            optimization: OptimizationLevel::Basic,
            interpreter_fallback: true,
            adaptive: AdaptiveConfig::default(),
        }
    }
}

/// Compute the cache namespace identity for a JIT configuration and guest image.
///
/// Only block-boundary inputs, the instruction-length bound, the optimisation level and the
/// ABI/translation versions are hashed. Hotness, run budgets and cache limits do not change
/// generated code and are excluded.
pub fn cache_identity(config: &JitConfig, image_sha256: [u8; 32]) -> CacheIdentity {
    let max_block_instructions = config.max_block_instructions.max(1);
    let max_block_bytes = config.max_block_bytes.max(MAX_INSTRUCTION_LEN);
    let mut hasher = Sha256::new();
    hasher.update(b"elvora-jit-cache-config-v1");
    hasher.update((max_block_instructions as u64).to_le_bytes());
    hasher.update((max_block_bytes as u64).to_le_bytes());
    hasher.update((MAX_INSTRUCTION_LEN as u64).to_le_bytes());
    hasher.update([match config.optimization {
        OptimizationLevel::None => 0_u8,
        OptimizationLevel::Basic => 1_u8,
    }]);
    // Adaptive mode changes the code shape and the persistent cache has one entry per address.
    // Hash only code-shape inputs, not hotness thresholds or maintenance policy. Recompiled
    // profile-guided pages are intentionally not stored in the persistent cache.
    if config.adaptive.enabled {
        hasher.update([1_u8, config.adaptive.initial_level as u8]);
        hasher.update((config.adaptive.min_level3_instructions as u64).to_le_bytes());
        hasher.update((config.adaptive.max_level3_instructions as u64).to_le_bytes());
        hasher.update((config.adaptive.max_level3_bytes as u64).to_le_bytes());
    }
    hasher.update(JIT_TRANSLATION_VERSION.to_le_bytes());
    hasher.update(JIT_ABI_VERSION.to_le_bytes());
    let config_hash: [u8; 32] = hasher.finalize().into();
    CacheIdentity::new(
        CACHE_FORMAT_VERSION,
        JIT_TRANSLATION_VERSION,
        JIT_ABI_VERSION,
        config_hash,
        image_sha256,
    )
}

/// Why a run stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitStop {
    /// A top-level return completed.
    Return,
    /// The per-run instruction budget was reached before the next block.
    InstructionLimit,
    /// The per-run block budget was reached.
    BlockLimit,
}

/// The result of one controlled JIT execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitRun {
    pub state: GuestState,
    pub instructions: u64,
    pub blocks: u64,
    pub cold_blocks: u64,
    pub hot_blocks: u64,
    pub compilations: u64,
    /// Blocks that used interpreter fallback because the backend rejected their translation.
    pub fallback_blocks: u64,
    /// Guest instructions executed through interpreter fallback in this run.
    pub fallback_instructions: u64,
    /// Result of the bounded maintenance pass automatically requested by this run, if enabled.
    pub maintenance: Option<MaintenanceReport>,
    /// Current resident generated bytes in this engine after the run.
    pub executable_bytes: usize,
    pub stop: JitStop,
}

/// Diagnostic state for one planned block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitBlockInfo {
    pub source_start: u64,
    pub source_bytes: usize,
    pub guest_instructions: usize,
    /// Host address of the generated RX page, or zero when the block is not compiled yet.
    pub generated_start: usize,
    pub generated_bytes: usize,
    pub generated_words: usize,
    /// Virtual page reservation for this block. One page per block is the Part 4 MVP policy.
    pub reserved_bytes: usize,
    pub end: BlockEnd,
    pub encounters: u32,
    pub compiled: bool,
    /// True when this live block uses the interpreter because translation was rejected.
    pub fallback: bool,
    /// The backend reason when `fallback` is true. It is not a guest fault.
    pub fallback_reason: Option<String>,
    /// True when this live block was restored from the persistent cache rather than translated.
    pub cached: bool,
    /// Current adaptive level for this live block.
    pub compilation_level: CompilationLevel,
    /// Dispatches observed by the adaptive profiler, including compiled dispatches.
    pub executions: u64,
    pub taken_branches: u64,
    pub fallthroughs: u64,
}

/// Opt-in cumulative JIT phase timings. Register allocation is included in translation time; it is
/// not measured separately. These values are diagnostics, not a promise about game performance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitTimings {
    pub decode_ns: u64,
    pub translation_ns: u64,
    pub cache_lookup_ns: u64,
    pub cache_load_ns: u64,
    pub publish_ns: u64,
    pub execution_ns: u64,
    pub timed_blocks: u64,
    pub timed_runs: u64,
}

/// Cumulative engine statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitStats {
    pub translations: u64,
    pub compilations: u64,
    pub cold_blocks: u64,
    pub hot_blocks: u64,
    pub cached_blocks: usize,
    pub executable_pages: usize,
    pub executable_bytes: usize,
    pub reserved_bytes: usize,
    pub fallback_blocks: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_invalidations: u64,
    pub cache_stores: u64,
    pub cache_store_errors: u64,
    pub adaptive_recompiles: u64,
    pub adaptive_failures: u64,
    pub level3_blocks: usize,
}

#[derive(Clone, Debug)]
struct BlockPlan {
    address: u64,
    instructions: Vec<Instruction>,
    end: BlockEnd,
    /// Translation is lazy: a cold block pays only decode and planning cost.
    translated: Option<TranslatedBlock>,
    instruction_count: usize,
    boundaries: Vec<InstructionBoundary>,
    source_len: usize,
    /// Bytes hashed for invalidation: the block plus up to one maximum-length instruction of
    /// lookahead. The lookahead catches a changed boundary byte in a fallthrough plan.
    validation_len: usize,
    fingerprint: u64,
    /// SHA-256 of the exact decoded source snapshot plus lookahead, captured before compilation.
    /// It is `None` when no persistent cache is attached.
    source_sha256: Option<[u8; 32]>,
    from_cache: bool,
}

#[derive(Debug)]
struct CachedBlock {
    plan: BlockPlan,
    encounters: u32,
    page: Option<Arc<ExecutablePage>>,
    fallback: Option<String>,
    level: CompilationLevel,
}

enum Prepared {
    Cold {
        instruction_count: usize,
        end: BlockEnd,
    },
    Fallback {
        instruction_count: usize,
        end: BlockEnd,
    },
    Hot {
        code: *const u8,
        instruction_count: usize,
    },
}

#[derive(Clone, Copy, Default)]
struct RunTotals {
    instructions: u64,
    blocks: u64,
    cold_blocks: u64,
    hot_blocks: u64,
    fallback_blocks: u64,
    fallback_instructions: u64,
}

/// A bounded, single-threaded block cache and dispatcher.
///
/// `JitEngine` is not internally synchronised. Executable pages are immutable after publication;
/// a caller that shares an engine between threads must serialise calls to [`Self::run`],
/// [`Self::invalidate`] and [`Self::invalidate_all`].
pub struct JitEngine {
    config: JitConfig,
    blocks: HashMap<u64, CachedBlock>,
    stats: JitStats,
    cache: Option<Arc<TranslationCache>>,
    timing_enabled: bool,
    timings: JitTimings,
    profiles: HashMap<u64, BlockProfile>,
    adaptive_stats: AdaptiveStats,
    run_epoch: u64,
}

impl JitEngine {
    pub fn new(config: JitConfig) -> Self {
        let config = Self::sanitize_config(config);
        Self {
            config,
            blocks: HashMap::new(),
            stats: JitStats::default(),
            cache: None,
            timing_enabled: false,
            timings: JitTimings::default(),
            profiles: HashMap::new(),
            adaptive_stats: AdaptiveStats::default(),
            run_epoch: 0,
        }
    }

    /// Attach a persistent cache. The cache identity must match this engine's block bounds and
    /// the current translation/ABI versions. Use one cache namespace per guest image.
    pub fn with_cache(config: JitConfig, cache: Arc<TranslationCache>) -> Result<Self, JitError> {
        let config = Self::sanitize_config(config);
        let expected = cache_identity(&config, cache.identity().image_sha256);
        if cache.identity() != expected {
            return Err(JitError::Cache {
                detail: "cache identity does not match the JIT configuration".to_string(),
            });
        }
        Ok(Self {
            config,
            blocks: HashMap::new(),
            stats: JitStats::default(),
            cache: Some(cache),
            timing_enabled: false,
            timings: JitTimings::default(),
            profiles: HashMap::new(),
            adaptive_stats: AdaptiveStats::default(),
            run_epoch: 0,
        })
    }

    /// Open a persistent cache for an unversioned image and attach it to a new engine.
    pub fn open_cache(
        config: JitConfig,
        path: impl AsRef<Path>,
        limits: CacheLimits,
    ) -> Result<Self, JitError> {
        Self::open_cache_with_image(config, path, limits, [0; 32])
    }

    /// Open a persistent cache for an image with a known SHA-256.
    pub fn open_cache_with_image(
        config: JitConfig,
        path: impl AsRef<Path>,
        limits: CacheLimits,
        image_sha256: [u8; 32],
    ) -> Result<Self, JitError> {
        let config = Self::sanitize_config(config);
        let identity = cache_identity(&config, image_sha256);
        let cache =
            TranslationCache::open(path, identity, limits).map_err(|error| JitError::Cache {
                detail: error.to_string(),
            })?;
        Self::with_cache(config, Arc::new(cache))
    }

    pub fn config(&self) -> JitConfig {
        self.config
    }

    /// Enable phase timing for this engine. Timing is off by default, so the normal execution
    /// path performs no clock reads.
    pub fn enable_timing(&mut self) {
        self.timing_enabled = true;
    }

    /// Consume and return an engine with phase timing enabled.
    pub fn with_timing(mut self) -> Self {
        self.enable_timing();
        self
    }

    pub fn timing_enabled(&self) -> bool {
        self.timing_enabled
    }

    pub fn timings(&self) -> JitTimings {
        self.timings
    }

    pub fn reset_timings(&mut self) {
        self.timings = JitTimings::default();
    }

    pub fn cache_stats(&self) -> Option<CacheStats> {
        self.cache.as_ref().map(|cache| cache.stats())
    }

    /// Current adaptive profile snapshot, sorted by source address. Cloning the snapshot does not
    /// expose the internal map or enable profiling.
    pub fn profile_snapshot(&self) -> Vec<BlockProfile> {
        let mut profiles: Vec<_> = self.profiles.values().cloned().collect();
        profiles.sort_by_key(|profile| profile.address);
        profiles
    }

    /// Current adaptive counters. These are cumulative for this engine.
    pub fn adaptive_stats(&self) -> AdaptiveStats {
        AdaptiveStats {
            profile_blocks: self.profiles.len(),
            level3_blocks: self.level3_blocks(),
            ..self.adaptive_stats
        }
    }

    fn level3_blocks(&self) -> usize {
        self.blocks
            .values()
            .filter(|block| block.level == CompilationLevel::ProfileGuided)
            .count()
    }

    fn initial_publication_level(&self) -> CompilationLevel {
        if self.config.adaptive.enabled {
            self.config.adaptive.initial_level
        } else {
            match self.config.optimization {
                OptimizationLevel::None => CompilationLevel::Direct,
                OptimizationLevel::Basic => CompilationLevel::Optimized,
            }
        }
    }

    pub fn stats(&self) -> JitStats {
        JitStats {
            translations: self.stats.translations,
            compilations: self.stats.compilations,
            cold_blocks: self.stats.cold_blocks,
            hot_blocks: self.stats.hot_blocks,
            cached_blocks: self.blocks.len(),
            executable_pages: self.compiled_blocks(),
            executable_bytes: self.executable_bytes(),
            reserved_bytes: self.reserved_bytes(),
            fallback_blocks: self.stats.fallback_blocks,
            cache_hits: self.stats.cache_hits,
            cache_misses: self.stats.cache_misses,
            cache_invalidations: self.stats.cache_invalidations,
            cache_stores: self.stats.cache_stores,
            cache_store_errors: self.stats.cache_store_errors,
            adaptive_recompiles: self.stats.adaptive_recompiles,
            adaptive_failures: self.stats.adaptive_failures,
            level3_blocks: self.level3_blocks(),
        }
    }

    fn sanitize_config(config: JitConfig) -> JitConfig {
        let mut adaptive = config.adaptive;
        adaptive.level2_after = adaptive.level2_after.max(1);
        adaptive.level3_after = adaptive.level3_after.max(1);
        adaptive.min_level3_instructions = adaptive.min_level3_instructions.max(1);
        adaptive.max_level3_instructions = adaptive
            .max_level3_instructions
            .max(adaptive.min_level3_instructions)
            .min(1024);
        adaptive.max_level3_bytes = adaptive.max_level3_bytes.max(MAX_INSTRUCTION_LEN);
        adaptive.max_level3_blocks = adaptive.max_level3_blocks.max(1);
        adaptive.max_profile_blocks = adaptive.max_profile_blocks.max(1);
        adaptive.cooldown_runs = adaptive.cooldown_runs.max(1);
        adaptive.max_recompiles_per_pass = adaptive.max_recompiles_per_pass.clamp(1, 8);
        adaptive.initial_level = match adaptive.initial_level {
            CompilationLevel::Interpreter => CompilationLevel::Direct,
            CompilationLevel::ProfileGuided => CompilationLevel::Optimized,
            level => level,
        };
        JitConfig {
            hot_threshold: config.hot_threshold.max(1),
            max_block_instructions: config.max_block_instructions.max(1),
            max_block_bytes: config.max_block_bytes.max(MAX_INSTRUCTION_LEN),
            max_blocks_per_run: config.max_blocks_per_run.max(1),
            max_instructions_per_run: config.max_instructions_per_run.max(1),
            max_cached_blocks: config.max_cached_blocks.max(1),
            optimization: config.optimization,
            interpreter_fallback: config.interpreter_fallback,
            adaptive,
        }
    }

    pub fn compiled_blocks(&self) -> usize {
        self.blocks
            .values()
            .filter(|block| block.page.is_some())
            .count()
    }

    pub fn executable_bytes(&self) -> usize {
        self.blocks
            .values()
            .filter_map(|block| block.page.as_ref())
            .map(|page| page.code_len())
            .sum()
    }

    /// Approximate heap storage retained for decoded IR and instruction boundaries.
    ///
    /// This excludes `Vec` headers, allocator slack, page mappings and persistent cache storage.
    pub fn metadata_bytes(&self) -> usize {
        self.blocks
            .values()
            .map(|block| {
                block.plan.instructions.capacity() * std::mem::size_of::<Instruction>()
                    + block.plan.boundaries.capacity()
                        * std::mem::size_of::<super::cache::InstructionBoundary>()
            })
            .sum()
    }

    /// Virtual address space reserved by compiled pages. One page is mapped per compiled block.
    pub fn reserved_bytes(&self) -> usize {
        self.blocks
            .values()
            .filter_map(|block| block.page.as_ref())
            .map(|page| page.page_len())
            .sum()
    }

    /// Source and generated addresses for all cached blocks, sorted by source address.
    pub fn block_infos(&self) -> Vec<JitBlockInfo> {
        let mut infos: Vec<_> = self
            .blocks
            .values()
            .map(|block| JitBlockInfo {
                source_start: block.plan.address,
                source_bytes: block.plan.source_len,
                guest_instructions: block.plan.instruction_count,
                generated_start: block
                    .page
                    .as_ref()
                    .map_or(0, |page| page.code_ptr() as usize),
                generated_bytes: block.page.as_ref().map_or(0, |page| page.code_len()),
                generated_words: block.page.as_ref().map_or_else(
                    || {
                        block
                            .plan
                            .translated
                            .as_ref()
                            .map_or(0, TranslatedBlock::instruction_words)
                    },
                    |page| page.code_len() / 4,
                ),
                reserved_bytes: block.page.as_ref().map_or(0, |page| page.page_len()),
                end: block.plan.end,
                encounters: block.encounters,
                compiled: block.page.is_some(),
                fallback: block.fallback.is_some(),
                fallback_reason: block.fallback.clone(),
                cached: block.plan.from_cache,
                compilation_level: block.level,
                executions: self
                    .profiles
                    .get(&block.plan.address)
                    .map_or(0, |profile| profile.executions),
                taken_branches: self
                    .profiles
                    .get(&block.plan.address)
                    .map_or(0, |profile| profile.taken_branches),
                fallthroughs: self
                    .profiles
                    .get(&block.plan.address)
                    .map_or(0, |profile| profile.fallthroughs),
            })
            .collect();
        infos.sort_by_key(|info| info.source_start);
        infos
    }

    /// Acquire a lease for a compiled block. The page stays mapped until the last lease drops.
    pub fn lease(&self, source_start: u64) -> Option<JitPageLease> {
        self.blocks.get(&source_start).and_then(|block| {
            block
                .page
                .as_ref()
                .map(|page| JitPageLease::new(Arc::clone(page), source_start))
        })
    }

    /// Remove one block. Its RX page is unmapped after the last lease drops, and a matching
    /// persistent entry is removed as well.
    pub fn invalidate(&mut self, source_start: u64) -> bool {
        self.profiles.remove(&source_start);
        let live = self.blocks.remove(&source_start).is_some();
        let persistent = self
            .cache
            .as_ref()
            .is_some_and(|cache| cache.remove(source_start));
        if persistent {
            self.stats.cache_invalidations = self.stats.cache_invalidations.saturating_add(1);
        }
        live || persistent
    }

    /// Remove every live block and persistent entry owned by this engine's cache.
    pub fn invalidate_all(&mut self) {
        self.blocks.clear();
        self.profiles.clear();
        if let Some(cache) = &self.cache {
            if cache.clear().is_ok() {
                self.stats.cache_invalidations = self.stats.cache_invalidations.saturating_add(1);
            }
        }
    }

    /// Plan independent blocks on this thread, translate them in parallel, and publish every
    /// result atomically from the engine owner thread.
    ///
    /// Planning stays serial because [`Memory`] is not required to be `Sync`. Translation runs in
    /// `pool` with no engine lock held. Pages are staged first and inserted only after every result
    /// and source fingerprint validates, so a failed batch does not publish half a working set.
    /// Existing blocks and duplicate addresses are skipped. The returned count is the number of
    /// newly published blocks. This explicit precompile path is fail-fast: it does not create
    /// interpreter-fallback entries. `run` applies `interpreter_fallback` when a hot block is
    /// encountered at execution time.
    pub fn compile_blocks(
        &mut self,
        memory: &dyn Memory,
        addresses: &[u64],
        pool: &TranslationPool,
    ) -> Result<usize, JitError> {
        let mut seen = HashSet::with_capacity(addresses.len());
        let mut pending: Vec<BlockPlan> = Vec::new();
        for &address in addresses {
            if !seen.insert(address) || self.blocks.contains_key(&address) {
                continue;
            }
            if self.blocks.len().saturating_add(pending.len()) >= self.config.max_cached_blocks {
                return Err(JitError::CacheFull {
                    limit: self.config.max_cached_blocks,
                });
            }
            pending.push(self.plan_block(memory, address)?);
        }
        if pending.is_empty() {
            return Ok(0);
        }

        let mut jobs = Vec::with_capacity(pending.len());
        for plan in &mut pending {
            jobs.push(std::mem::take(&mut plan.instructions));
        }
        let translated =
            pool.translate_batch(jobs, self.initial_publication_level().optimization())?;
        if translated.len() != pending.len() {
            return Err(JitError::Worker {
                detail: "parallel batch returned the wrong block count".to_string(),
            });
        }

        struct Staged {
            plan: BlockPlan,
            page: Arc<ExecutablePage>,
            code_bytes: Option<Vec<u8>>,
        }
        let mut staged = Vec::with_capacity(pending.len());
        for (plan, translated) in pending.into_iter().zip(translated) {
            if translated.instruction_count != plan.instruction_count
                || translated.guest_bytes != plan.source_len
            {
                return Err(JitError::InvalidGeneratedCode {
                    address: plan.address,
                    detail: "translated block length disagrees with decode",
                });
            }
            let (current, current_len) =
                fingerprint_with_lookahead(memory, plan.address, plan.source_len)?;
            if current != plan.fingerprint || current_len != plan.validation_len {
                return Err(JitError::SourceChanged {
                    address: plan.address,
                });
            }
            let page = Arc::new(ExecutablePage::new(&translated.code, plan.address)?);
            let code_bytes = if self.cache.is_some() {
                Some(translated.to_bytes())
            } else {
                None
            };
            staged.push(Staged {
                plan,
                page,
                code_bytes,
            });
        }

        let published = staged.len();
        for staged in staged {
            let Staged {
                mut plan,
                page,
                code_bytes,
            } = staged;
            let address = plan.address;
            let source_len = plan.source_len;
            let validation_len = plan.validation_len;
            let instruction_count = plan.instruction_count;
            let end = plan.end;
            let boundaries = std::mem::take(&mut plan.boundaries);
            let source_hash = plan.source_sha256;
            let cache = self.cache.clone();
            if let Some(cache) = cache {
                match (source_hash, code_bytes) {
                    (Some(source_hash), Some(code_bytes)) => self.store_cache(
                        memory,
                        &cache,
                        address,
                        source_len,
                        validation_len,
                        instruction_count,
                        end,
                        &boundaries,
                        source_hash,
                        code_bytes,
                    ),
                    _ => {
                        self.stats.cache_store_errors =
                            self.stats.cache_store_errors.saturating_add(1);
                    }
                }
            }
            plan.instructions = Vec::new();
            plan.translated = None;
            plan.boundaries = Vec::new();
            self.blocks.insert(
                address,
                CachedBlock {
                    plan,
                    encounters: self.config.hot_threshold,
                    page: Some(page),
                    fallback: None,
                    level: self.initial_publication_level(),
                },
            );
            self.stats.translations = self.stats.translations.saturating_add(1);
            self.stats.compilations = self.stats.compilations.saturating_add(1);
        }
        Ok(published)
    }

    /// Execute guest code until a top-level return or a configured budget.
    ///
    /// `memory_base` is the host address corresponding to guest address zero. It must point to
    /// the same committed mapping inspected by `memory`; generated integer memory operands use it
    /// directly. A null base is rejected even when the block has no memory operand, so a missing
    /// caller setup cannot silently become a null dereference later.
    pub fn run(
        &mut self,
        memory: &mut dyn Memory,
        mut state: GuestState,
        memory_base: u64,
    ) -> Result<JitRun, JitError> {
        if memory_base == 0 {
            return Err(JitError::MemoryBaseNull);
        }

        self.run_epoch = self.run_epoch.saturating_add(1);
        let run_started = self.timing_enabled.then(Instant::now);
        let start_stats = self.stats;
        let mut totals = RunTotals::default();
        let mut call_depth = 0_u64;

        loop {
            if totals.instructions >= self.config.max_instructions_per_run {
                return Ok(self.finish(
                    memory,
                    state,
                    totals,
                    start_stats,
                    JitStop::InstructionLimit,
                    run_started,
                ));
            }
            if totals.blocks >= self.config.max_blocks_per_run as u64 {
                return Ok(self.finish(
                    memory,
                    state,
                    totals,
                    start_stats,
                    JitStop::BlockLimit,
                    run_started,
                ));
            }

            let address = state.rip;
            let prepared = self.prepare(memory, address)?;
            let instruction_count = match prepared {
                Prepared::Cold {
                    instruction_count, ..
                }
                | Prepared::Fallback {
                    instruction_count, ..
                }
                | Prepared::Hot {
                    instruction_count, ..
                } => instruction_count,
            };

            if totals.instructions.saturating_add(instruction_count as u64)
                > self.config.max_instructions_per_run
            {
                return Ok(self.finish(
                    memory,
                    state,
                    totals,
                    start_stats,
                    JitStop::InstructionLimit,
                    run_started,
                ));
            }

            let exit = match prepared {
                Prepared::Cold {
                    instruction_count,
                    end,
                } => {
                    self.execute_cold(memory, &mut state, address, instruction_count)?;
                    totals.cold_blocks += 1;
                    self.stats.cold_blocks = self.stats.cold_blocks.saturating_add(1);
                    cold_exit(end, state.rip, address)?
                }
                Prepared::Fallback {
                    instruction_count,
                    end,
                } => {
                    self.execute_cold(memory, &mut state, address, instruction_count)?;
                    totals.fallback_blocks += 1;
                    totals.fallback_instructions = totals
                        .fallback_instructions
                        .saturating_add(instruction_count as u64);
                    self.stats.fallback_blocks = self.stats.fallback_blocks.saturating_add(1);
                    cold_exit(end, state.rip, address)?
                }
                Prepared::Hot {
                    code,
                    instruction_count,
                } => {
                    let mut context = context_from_state(&state, memory_base);
                    // SAFETY: the page was published only after Part 3 produced a complete function
                    // with the AAPCS64 prologue/epilogue, its bounds were checked, it is RX, and
                    // the instruction cache was synchronised. `run` holds `&mut self`, so no
                    // invalidation can remove the page while this raw pointer is in use.
                    let function: unsafe extern "C" fn(*mut GuestContext) =
                        unsafe { std::mem::transmute(code) };
                    unsafe {
                        function(&mut context);
                    }
                    context_to_state(&mut state, &context);
                    totals.hot_blocks += 1;
                    self.stats.hot_blocks = self.stats.hot_blocks.saturating_add(1);
                    let _ = instruction_count;
                    context.exit().ok_or(JitError::InvalidExit {
                        address,
                        kind: context.exit_kind,
                    })?
                }
            };

            totals.instructions = totals.instructions.saturating_add(instruction_count as u64);
            totals.blocks += 1;
            self.record_execution(address, instruction_count, exit, state.rip);

            match exit {
                BlockExitKind::Next | BlockExitKind::Jump => {}
                BlockExitKind::Call => {
                    call_depth = call_depth.saturating_add(1);
                }
                BlockExitKind::Return => {
                    if call_depth == 0 {
                        return Ok(self.finish(
                            memory,
                            state,
                            totals,
                            start_stats,
                            JitStop::Return,
                            run_started,
                        ));
                    }
                    call_depth -= 1;
                }
            }
        }
    }

    fn finish(
        &mut self,
        memory: &dyn Memory,
        state: GuestState,
        totals: RunTotals,
        start_stats: JitStats,
        stop: JitStop,
        run_started: Option<Instant>,
    ) -> JitRun {
        if let Some(started) = run_started {
            self.timings.execution_ns = self
                .timings
                .execution_ns
                .saturating_add(elapsed_ns(started));
            self.timings.timed_runs = self.timings.timed_runs.saturating_add(1);
        }
        let maintenance = if self.config.adaptive.enabled && self.config.adaptive.auto_maintain {
            Some(
                self.maintain(
                    memory,
                    MaintenanceBudget {
                        max_candidates: self
                            .config
                            .adaptive
                            .max_recompiles_per_pass
                            .saturating_mul(4),
                        max_recompiles: self.config.adaptive.max_recompiles_per_pass,
                    },
                ),
            )
        } else {
            None
        };
        JitRun {
            state,
            instructions: totals.instructions,
            blocks: totals.blocks,
            cold_blocks: totals.cold_blocks,
            hot_blocks: totals.hot_blocks,
            fallback_blocks: totals.fallback_blocks,
            fallback_instructions: totals.fallback_instructions,
            maintenance,
            compilations: self.stats.compilations - start_stats.compilations,
            executable_bytes: self.executable_bytes(),
            stop,
        }
    }

    /// Record one completed block dispatch. This is called only when adaptive profiling is
    /// enabled, so the normal JIT path does not pay for a map lookup.
    fn record_execution(
        &mut self,
        address: u64,
        instruction_count: usize,
        exit: BlockExitKind,
        next_rip: u64,
    ) {
        if !self.config.adaptive.enabled {
            return;
        }
        let level = self
            .blocks
            .get(&address)
            .map_or(CompilationLevel::Interpreter, |block| block.level);
        if !self.profiles.contains_key(&address)
            && self.profiles.len() >= self.config.adaptive.max_profile_blocks
        {
            let victim = self
                .profiles
                .iter()
                .min_by_key(|(_, profile)| {
                    (profile.last_seen_epoch, profile.executions, profile.address)
                })
                .map(|(address, _)| *address);
            if let Some(victim) = victim {
                self.profiles.remove(&victim);
            }
        }
        let profile = self
            .profiles
            .entry(address)
            .or_insert_with(|| BlockProfile::new(address, level, self.run_epoch));
        profile.executions = profile.executions.saturating_add(1);
        profile.guest_instructions = profile
            .guest_instructions
            .saturating_add(instruction_count as u64);
        profile.last_seen_epoch = self.run_epoch;
        profile.level = level;
        profile.last_successor = Some(next_rip);
        match exit {
            BlockExitKind::Next => {
                profile.fallthroughs = profile.fallthroughs.saturating_add(1);
                profile.fallthrough_target = Some(next_rip);
            }
            BlockExitKind::Jump => {
                profile.taken_branches = profile.taken_branches.saturating_add(1);
            }
            BlockExitKind::Call => {
                profile.calls = profile.calls.saturating_add(1);
            }
            BlockExitKind::Return => {
                profile.returns = profile.returns.saturating_add(1);
            }
        }
        self.adaptive_stats.executions = self.adaptive_stats.executions.saturating_add(1);
    }

    fn mark_recompile_failure(&mut self, address: u64, error: &JitError) {
        self.stats.adaptive_failures = self.stats.adaptive_failures.saturating_add(1);
        self.adaptive_stats.failures = self.adaptive_stats.failures.saturating_add(1);
        if let Some(profile) = self.profiles.get_mut(&address) {
            profile.recompile_attempts = profile.recompile_attempts.saturating_add(1);
            profile.last_attempt_epoch = self.run_epoch;
            profile.failures = profile.failures.saturating_add(1);
            profile.last_failure = Some(error.to_string());
        }
    }

    /// Run one bounded profile-guided maintenance pass. Only recently seen profiles with a live
    /// native page are candidates. A failed candidate leaves the old page and starts a cooldown.
    pub fn maintain(
        &mut self,
        memory: &dyn Memory,
        budget: MaintenanceBudget,
    ) -> MaintenanceReport {
        let mut report = MaintenanceReport::default();
        if !self.config.adaptive.enabled {
            return report;
        }
        let mut candidates: Vec<(u64, u64, CompilationLevel)> = self
            .profiles
            .values()
            .filter_map(|profile| {
                let block = self.blocks.get(&profile.address)?;
                if block.page.is_none()
                    || block.fallback.is_some()
                    || profile.last_seen_epoch != self.run_epoch
                {
                    return None;
                }
                let target = if block.level == CompilationLevel::Direct
                    && profile.executions >= self.config.adaptive.level2_after
                {
                    CompilationLevel::Optimized
                } else if block.level == CompilationLevel::Optimized
                    && profile.executions >= self.config.adaptive.level3_after
                    && profile.fallthroughs > 0
                    && matches!(
                        block.plan.end,
                        BlockEnd::Fallthrough { next } if profile.fallthrough_target == Some(next)
                    )
                {
                    CompilationLevel::ProfileGuided
                } else {
                    return None;
                };
                Some((profile.executions, profile.address, target))
            })
            .collect();
        candidates
            .sort_by_key(|(executions, address, _)| (std::cmp::Reverse(*executions), *address));

        for (_, address, target) in candidates.into_iter().take(budget.max_candidates.max(1)) {
            report.examined = report.examined.saturating_add(1);
            if report.recompiled + report.failures
                >= budget
                    .max_recompiles
                    .max(1)
                    .min(self.config.adaptive.max_recompiles_per_pass)
            {
                report.skipped_budget = report.skipped_budget.saturating_add(1);
                continue;
            }
            let Some(profile) = self.profiles.get(&address) else {
                continue;
            };
            if profile.last_attempt_epoch != 0
                && self.run_epoch.saturating_sub(profile.last_attempt_epoch)
                    < self.config.adaptive.cooldown_runs
            {
                report.skipped_cooldown = report.skipped_cooldown.saturating_add(1);
                continue;
            }
            if target == CompilationLevel::ProfileGuided
                && self.level3_blocks() >= self.config.adaptive.max_level3_blocks
            {
                report.skipped_budget = report.skipped_budget.saturating_add(1);
                continue;
            }
            match self.recompile_block(memory, address, target) {
                Ok(outcome) => {
                    report.recompiled = report.recompiled.saturating_add(1);
                    report.outcomes.push(outcome);
                }
                Err(_) => report.failures = report.failures.saturating_add(1),
            }
        }
        if report.skipped_cooldown > 0 {
            self.adaptive_stats.cooldown_skips = self
                .adaptive_stats
                .cooldown_skips
                .saturating_add(report.skipped_cooldown as u64);
        }
        if report.skipped_budget > 0 {
            self.adaptive_stats.budget_skips = self
                .adaptive_stats
                .budget_skips
                .saturating_add(report.skipped_budget as u64);
        }
        report
    }

    /// Replace one live page with a translation at a higher level. Publication is staged: the
    /// old page is dropped only after the new page is validated and installed. Lease holders keep
    /// the old page alive. This method never writes a profile-guided entry to the persistent cache.
    pub fn recompile_block(
        &mut self,
        memory: &dyn Memory,
        address: u64,
        target: CompilationLevel,
    ) -> Result<RecompileOutcome, JitError> {
        if !self.config.adaptive.enabled {
            return Err(JitError::InvalidConfig {
                detail: "adaptive compilation is disabled",
            });
        }
        let (from, old_end, old_instructions, old_source_len, has_page, fallback) = {
            let block = self.blocks.get(&address).ok_or(JitError::InvalidConfig {
                detail: "adaptive recompile requires a planned block",
            })?;
            (
                block.level,
                block.plan.end,
                block.plan.instruction_count,
                block.plan.source_len,
                block.page.is_some(),
                block.fallback.is_some(),
            )
        };
        if !has_page || fallback {
            let error = JitError::InvalidConfig {
                detail: "adaptive recompile requires a live native page",
            };
            self.mark_recompile_failure(address, &error);
            return Err(error);
        }
        if target <= from {
            let error = JitError::InvalidConfig {
                detail: "adaptive recompile must increase the level",
            };
            self.mark_recompile_failure(address, &error);
            return Err(error);
        }
        if target == CompilationLevel::ProfileGuided
            && self.level3_blocks() >= self.config.adaptive.max_level3_blocks
        {
            let error = JitError::InvalidConfig {
                detail: "profile-guided page budget is full",
            };
            self.mark_recompile_failure(address, &error);
            return Err(error);
        }
        if target == CompilationLevel::ProfileGuided {
            let Some(profile) = self.profiles.get(&address) else {
                let error = JitError::InvalidConfig {
                    detail: "profile-guided compilation requires a profile",
                };
                self.mark_recompile_failure(address, &error);
                return Err(error);
            };
            let BlockEnd::Fallthrough { next } = old_end else {
                let error = JitError::InvalidConfig {
                    detail: "profile-guided compilation requires a fallthrough block",
                };
                self.mark_recompile_failure(address, &error);
                return Err(error);
            };
            if profile.fallthroughs == 0 || profile.fallthrough_target != Some(next) {
                let error = JitError::InvalidConfig {
                    detail: "profile-guided compilation requires repeated fallthrough evidence",
                };
                self.mark_recompile_failure(address, &error);
                return Err(error);
            }
        }

        let (max_instructions, max_bytes) = if target == CompilationLevel::ProfileGuided {
            (
                self.config.adaptive.max_level3_instructions,
                self.config.adaptive.max_level3_bytes,
            )
        } else {
            (
                self.config.max_block_instructions,
                self.config.max_block_bytes,
            )
        };
        let plan = match self.plan_block_with_limits(memory, address, max_instructions, max_bytes) {
            Ok(plan) => plan,
            Err(error) => {
                self.mark_recompile_failure(address, &error);
                return Err(error);
            }
        };
        if target == CompilationLevel::ProfileGuided
            && (plan.instruction_count < self.config.adaptive.min_level3_instructions
                || plan.instruction_count <= old_instructions
                || plan.source_len <= old_source_len)
        {
            let error = JitError::InvalidConfig {
                detail: "profile-guided superblock is smaller than its configured minimum",
            };
            self.mark_recompile_failure(address, &error);
            return Err(error);
        }

        let translated = match translate_with_options(
            &plan.instructions,
            OptimizationOptions {
                level: target.optimization(),
            },
        ) {
            Ok(translated) => translated,
            Err(source) => {
                let error = JitError::Translation {
                    address: source.address,
                    source,
                };
                self.mark_recompile_failure(address, &error);
                return Err(error);
            }
        };
        if translated.instruction_count != plan.instruction_count
            || translated.guest_bytes != plan.source_len
        {
            let error = JitError::InvalidGeneratedCode {
                address,
                detail: "translated block length disagrees with decode",
            };
            self.mark_recompile_failure(address, &error);
            return Err(error);
        }
        let (current, current_len) =
            match fingerprint_with_lookahead(memory, address, plan.source_len) {
                Ok(value) => value,
                Err(error) => {
                    self.mark_recompile_failure(address, &error);
                    return Err(error);
                }
            };
        if current != plan.fingerprint || current_len != plan.validation_len {
            let error = JitError::SourceChanged { address };
            self.mark_recompile_failure(address, &error);
            // A changed source must not leave the old page dispatchable.
            self.invalidate(address);
            return Err(error);
        }
        let page = match ExecutablePage::new(&translated.code, address) {
            Ok(page) => Arc::new(page),
            Err(error) => {
                self.mark_recompile_failure(address, &error);
                return Err(error);
            }
        };
        let generated_bytes = page.code_len();
        let new_instructions = plan.instruction_count;
        let mut plan = plan;
        plan.instructions = Vec::new();
        plan.boundaries = Vec::new();
        plan.translated = None;
        plan.from_cache = false;
        let block = self.blocks.get_mut(&address).expect("block still exists");
        block.plan = plan;
        block.page = Some(page);
        block.level = target;
        block.fallback = None;
        self.stats.translations = self.stats.translations.saturating_add(1);
        self.stats.compilations = self.stats.compilations.saturating_add(1);
        self.stats.adaptive_recompiles = self.stats.adaptive_recompiles.saturating_add(1);
        self.adaptive_stats.recompiles = self.adaptive_stats.recompiles.saturating_add(1);
        self.adaptive_stats.promotions = self.adaptive_stats.promotions.saturating_add(1);
        if let Some(profile) = self.profiles.get_mut(&address) {
            profile.level = target;
            profile.recompile_attempts = profile.recompile_attempts.saturating_add(1);
            profile.last_attempt_epoch = self.run_epoch;
            profile.failures = 0;
            profile.last_failure = None;
        }
        Ok(RecompileOutcome {
            address,
            from,
            to: target,
            generated_bytes,
            guest_instructions: new_instructions,
        })
    }

    fn prepare(&mut self, memory: &dyn Memory, address: u64) -> Result<Prepared, JitError> {
        let mut translation_ns = 0_u64;
        let mut publish_ns = 0_u64;
        let publication_level = self.initial_publication_level();
        // Detect self-modifying source before using a cached plan or page. The fingerprint covers
        // the block plus one instruction of lookahead.
        if let Some(block) = self.blocks.get(&address) {
            let (current, current_len) =
                fingerprint_with_lookahead(memory, address, block.plan.source_len)?;
            if current != block.plan.fingerprint || current_len != block.plan.validation_len {
                self.blocks.remove(&address);
                self.profiles.remove(&address);
                if let Some(cache) = &self.cache {
                    if cache.remove(address) {
                        self.stats.cache_invalidations =
                            self.stats.cache_invalidations.saturating_add(1);
                    }
                }
            }
        }

        if !self.blocks.contains_key(&address) && self.blocks.len() >= self.config.max_cached_blocks
        {
            return Err(JitError::CacheFull {
                limit: self.config.max_cached_blocks,
            });
        }

        if !self.blocks.contains_key(&address) {
            if let Some(cache) = self.cache.clone() {
                let lookup_started = self.timing_enabled.then(Instant::now);
                if let Some(hit) = cache.lookup(address) {
                    if let Some(started) = lookup_started {
                        self.timings.cache_lookup_ns = self
                            .timings
                            .cache_lookup_ns
                            .saturating_add(elapsed_ns(started));
                    }
                    let load_started = self.timing_enabled.then(Instant::now);
                    let loaded = self.load_cached_block(memory, hit)?;
                    if let Some(started) = load_started {
                        self.timings.cache_load_ns = self
                            .timings
                            .cache_load_ns
                            .saturating_add(elapsed_ns(started));
                    }
                    match loaded {
                        Some(block) => {
                            self.blocks.insert(address, block);
                            self.stats.cache_hits = self.stats.cache_hits.saturating_add(1);
                        }
                        None => {
                            let _ = cache.remove(address);
                            self.stats.cache_invalidations =
                                self.stats.cache_invalidations.saturating_add(1);
                        }
                    }
                } else {
                    if let Some(started) = lookup_started {
                        self.timings.cache_lookup_ns = self
                            .timings
                            .cache_lookup_ns
                            .saturating_add(elapsed_ns(started));
                    }
                    self.stats.cache_misses = self.stats.cache_misses.saturating_add(1);
                }
            }
        }

        if !self.blocks.contains_key(&address) {
            if self.blocks.len() >= self.config.max_cached_blocks {
                return Err(JitError::CacheFull {
                    limit: self.config.max_cached_blocks,
                });
            }
            let plan_started = self.timing_enabled.then(Instant::now);
            let plan = self.plan_block(memory, address)?;
            if let Some(started) = plan_started {
                self.timings.decode_ns = self.timings.decode_ns.saturating_add(elapsed_ns(started));
            }
            self.profiles.remove(&address);
            self.blocks.insert(
                address,
                CachedBlock {
                    plan,
                    encounters: 0,
                    page: None,
                    fallback: None,
                    level: CompilationLevel::Interpreter,
                },
            );
        }

        let block = self
            .blocks
            .get_mut(&address)
            .expect("block was inserted or existed");
        if block.fallback.is_some() {
            return Ok(Prepared::Fallback {
                instruction_count: block.plan.instruction_count,
                end: block.plan.end,
            });
        }
        if let Some(page) = block.page.as_ref() {
            let prepared = Prepared::Hot {
                code: page.code_ptr(),
                instruction_count: block.plan.instruction_count,
            };
            if self.timing_enabled {
                self.timings.timed_blocks = self.timings.timed_blocks.saturating_add(1);
            }
            return Ok(prepared);
        }

        block.encounters = block.encounters.saturating_add(1);
        if block.encounters <= self.config.hot_threshold {
            let prepared = Prepared::Cold {
                instruction_count: block.plan.instruction_count,
                end: block.plan.end,
            };
            if self.timing_enabled {
                self.timings.timed_blocks = self.timings.timed_blocks.saturating_add(1);
            }
            return Ok(prepared);
        }

        if block.plan.translated.is_none() {
            let translation_started = self.timing_enabled.then(Instant::now);
            let translated = match translate_with_options(
                &block.plan.instructions,
                OptimizationOptions {
                    level: publication_level.optimization(),
                },
            ) {
                Ok(translated) => translated,
                Err(source)
                    if self.config.interpreter_fallback
                        && !matches!(
                            &source.kind,
                            TranslationErrorKind::MalformedInstruction { .. }
                        ) =>
                {
                    let reason = source.to_string();
                    block.fallback = Some(reason);
                    if let Some(started) = translation_started {
                        self.timings.translation_ns = self
                            .timings
                            .translation_ns
                            .saturating_add(elapsed_ns(started));
                    }
                    if self.timing_enabled {
                        self.timings.timed_blocks = self.timings.timed_blocks.saturating_add(1);
                    }
                    return Ok(Prepared::Fallback {
                        instruction_count: block.plan.instruction_count,
                        end: block.plan.end,
                    });
                }
                Err(source) => {
                    return Err(JitError::Translation {
                        address: source.address,
                        source,
                    })
                }
            };
            if translated.instruction_count != block.plan.instruction_count
                || translated.guest_bytes != block.plan.source_len
            {
                return Err(JitError::InvalidGeneratedCode {
                    address,
                    detail: "translated block length disagrees with decode",
                });
            }
            block.plan.translated = Some(translated);
            if let Some(started) = translation_started {
                translation_ns = elapsed_ns(started);
            }
            self.stats.translations = self.stats.translations.saturating_add(1);
        }

        let translated = block
            .plan
            .translated
            .take()
            .expect("translation was assigned");
        let publish_started = self.timing_enabled.then(Instant::now);
        let page = Arc::new(ExecutablePage::new(&translated.code, address)?);
        block.page = Some(Arc::clone(&page));
        block.level = publication_level;
        self.stats.compilations = self.stats.compilations.saturating_add(1);
        let instruction_count = block.plan.instruction_count;
        let source_len = block.plan.source_len;
        let validation_len = block.plan.validation_len;
        let end = block.plan.end;
        let boundaries = std::mem::take(&mut block.plan.boundaries);
        let source_hash = block.plan.source_sha256;
        // Only the persistent-cache path needs a byte copy. The RX page was written directly from
        // the translated words, and the decoded IR is released after publication.
        let code_bytes = if self.cache.is_some() {
            Some(translated.to_bytes())
        } else {
            None
        };
        block.plan.instructions = Vec::new();
        let cache = self.cache.clone();
        if let Some(cache) = cache {
            match (source_hash, code_bytes) {
                (Some(source_hash), Some(code_bytes)) => self.store_cache(
                    memory,
                    &cache,
                    address,
                    source_len,
                    validation_len,
                    instruction_count,
                    end,
                    &boundaries,
                    source_hash,
                    code_bytes,
                ),
                _ => {
                    self.stats.cache_store_errors = self.stats.cache_store_errors.saturating_add(1);
                }
            }
        }
        if let Some(started) = publish_started {
            publish_ns = elapsed_ns(started);
        }
        if self.timing_enabled {
            self.timings.translation_ns =
                self.timings.translation_ns.saturating_add(translation_ns);
            self.timings.publish_ns = self.timings.publish_ns.saturating_add(publish_ns);
            self.timings.timed_blocks = self.timings.timed_blocks.saturating_add(1);
        }
        Ok(Prepared::Hot {
            code: page.code_ptr(),
            instruction_count,
        })
    }

    fn load_cached_block(
        &self,
        memory: &dyn Memory,
        hit: CacheHit,
    ) -> Result<Option<CachedBlock>, JitError> {
        let entry = hit.entry;
        if entry.source_bytes as usize > self.config.max_block_bytes
            || entry.validation_bytes as usize > self.config.max_block_bytes + MAX_INSTRUCTION_LEN
            || entry.instruction_count as usize > self.config.max_block_instructions
        {
            return Ok(None);
        }
        let source = match read_source(memory, entry.source_start, entry.validation_bytes as usize)
        {
            Ok(source) => source,
            // A mapping change can remove the readable lookahead used to create the entry. Treat
            // that as a stale entry and let the normal planner produce the authoritative error or
            // a fresh block. A cache lookup must not fail a run by itself.
            Err(_) => return Ok(None),
        };
        if source_sha256(&source) != entry.source_sha256 {
            return Ok(None);
        }
        if source_sha256(&entry.code) != entry.code_sha256 {
            return Ok(None);
        }
        let fingerprint = fingerprint_bytes(&source);
        let page = match ExecutablePage::from_bytes(&entry.code, entry.source_start) {
            Ok(page) => Arc::new(page),
            Err(_) => return Ok(None),
        };
        Ok(Some(CachedBlock {
            plan: BlockPlan {
                address: entry.source_start,
                instructions: Vec::new(),
                instruction_count: entry.instruction_count as usize,
                // A published cache entry needs counts and the page, not the boundary and decoded
                // instruction payloads. Do not retain a second copy of cache metadata.
                boundaries: Vec::new(),
                end: entry.end,
                translated: None,
                source_len: entry.source_bytes as usize,
                validation_len: entry.validation_bytes as usize,
                fingerprint,
                source_sha256: Some(entry.source_sha256),
                from_cache: true,
            },
            encounters: 0,
            page: Some(page),
            fallback: None,
            level: self.initial_publication_level(),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn store_cache(
        &mut self,
        memory: &dyn Memory,
        cache: &TranslationCache,
        address: u64,
        source_len: usize,
        validation_len: usize,
        instruction_count: usize,
        end: BlockEnd,
        boundaries: &[InstructionBoundary],
        source_hash: [u8; 32],
        code: Vec<u8>,
    ) {
        let source = match read_source(memory, address, validation_len) {
            Ok(source) => source,
            Err(_) => {
                self.stats.cache_store_errors = self.stats.cache_store_errors.saturating_add(1);
                return;
            }
        };
        // The page was translated from the plan's source snapshot. Do not pair that code with a
        // source hash read after compilation: a guest write between planning and this read would
        // otherwise manufacture a later cache hit for stale code.
        if source_sha256(&source) != source_hash {
            self.stats.cache_store_errors = self.stats.cache_store_errors.saturating_add(1);
            return;
        }
        let now = now_ms();
        let entry = CacheEntry {
            source_start: address,
            source_bytes: source_len as u32,
            validation_bytes: validation_len as u32,
            guest_bytes: source_len as u32,
            instruction_count: instruction_count as u32,
            end,
            boundaries: boundaries.to_vec(),
            source_sha256: source_hash,
            code_sha256: source_sha256(&code),
            code,
            created_unix_ms: now,
            last_used_unix_ms: now,
            access_count: 0,
        };
        match cache.insert(entry) {
            Ok(()) => {
                self.stats.cache_stores = self.stats.cache_stores.saturating_add(1);
            }
            Err(_) => {
                self.stats.cache_store_errors = self.stats.cache_store_errors.saturating_add(1);
            }
        }
    }

    fn plan_block(&self, memory: &dyn Memory, address: u64) -> Result<BlockPlan, JitError> {
        self.plan_block_with_limits(
            memory,
            address,
            self.config.max_block_instructions,
            self.config.max_block_bytes,
        )
    }

    fn plan_block_with_limits(
        &self,
        memory: &dyn Memory,
        address: u64,
        max_instructions: usize,
        max_bytes: usize,
    ) -> Result<BlockPlan, JitError> {
        let capture_source = self.cache.is_some();
        let mut instructions: Vec<Instruction> = Vec::new();
        let mut source_len = 0_usize;
        let mut bytes = [0_u8; MAX_INSTRUCTION_LEN];
        let mut decoded_source = Vec::new();

        loop {
            if instructions.len() >= max_instructions {
                break;
            }
            let next = address
                .checked_add(source_len as u64)
                .ok_or(JitError::BlockTooLarge {
                    address,
                    instructions: instructions.len(),
                    bytes: source_len,
                })?;

            let instruction = match decode_at(memory, next) {
                Ok(instruction) => instruction,
                Err(error) => {
                    // A complete block can end at the end of a committed code page or image. Only
                    // accept that boundary if no byte at all exists at the next address; a partial
                    // instruction is a decode error, not a silent fallthrough.
                    if !instructions.is_empty() && !has_byte(memory, next) {
                        break;
                    }
                    return Err(JitError::Decode {
                        address: next,
                        source: error,
                    });
                }
            };

            let length = instruction.length as usize;
            if length == 0 || length > MAX_INSTRUCTION_LEN {
                return Err(JitError::InvalidGeneratedCode {
                    address,
                    detail: "decoder returned an invalid instruction length",
                });
            }
            if source_len.saturating_add(length) > max_bytes {
                return Err(JitError::BlockTooLarge {
                    address,
                    instructions: instructions.len(),
                    bytes: source_len,
                });
            }

            memory
                .fetch(next, &mut bytes[..length])
                .map_err(|error| JitError::source_read(next, length, &error))?;
            if capture_source {
                decoded_source.extend_from_slice(&bytes[..length]);
            }
            source_len += length;
            let ends = instruction.control.ends_block();
            instructions.push(instruction);
            if ends {
                break;
            }
            if source_len >= max_bytes {
                break;
            }
        }

        if instructions.is_empty() {
            return Err(JitError::EmptyBlock { address });
        }

        let end = plan_end(&instructions)?;
        let (fingerprint, validation_len, source_sha256) = if capture_source {
            let lookahead_address =
                address
                    .checked_add(source_len as u64)
                    .ok_or(JitError::SourceRead {
                        address,
                        length: source_len + MAX_INSTRUCTION_LEN,
                        detail: "source address overflow".to_string(),
                    })?;
            let lookahead = read_readable_bytes(memory, lookahead_address, MAX_INSTRUCTION_LEN)?;
            decoded_source.extend_from_slice(&lookahead);
            (
                fingerprint_bytes(&decoded_source),
                source_len + lookahead.len(),
                Some(source_sha256(&decoded_source)),
            )
        } else {
            let (fingerprint, validation_len) =
                fingerprint_with_lookahead(memory, address, source_len)?;
            (fingerprint, validation_len, None)
        };
        let instruction_count = instructions.len();
        let boundaries = instructions
            .iter()
            .map(|instruction| InstructionBoundary {
                offset: (instruction.address - address) as u32,
                length: instruction.length,
            })
            .collect();

        Ok(BlockPlan {
            address,
            instructions,
            instruction_count,
            boundaries,
            end,
            translated: None,
            source_len,
            validation_len,
            fingerprint,
            source_sha256,
            from_cache: false,
        })
    }

    fn execute_cold(
        &self,
        memory: &mut dyn Memory,
        state: &mut GuestState,
        address: u64,
        instruction_count: usize,
    ) -> Result<(), JitError> {
        let mut interpreter = Interpreter::new()
            .with_instruction_limit(instruction_count as u64)
            // execute_state installs its configured segment bases, so carry the caller's bases
            // through the cold path instead of resetting them to zero.
            .with_gs_base(state.gs_base)
            .with_fs_base(state.fs_base);
        match interpreter.execute_state(memory, state.clone()) {
            Ok(result) => {
                *state = result.state;
                // A planned block always ends at a dispatchable control instruction. An early
                // `Ok` here means the interpreter reached `hlt` inside the block boundary, which
                // Part 4 deliberately does not translate. Fail closed instead of dispatching on
                // a stale RIP.
                Err(JitError::ColdExecution {
                    address,
                    detail: "interpreter stopped before the block boundary".to_string(),
                })
            }
            Err(CpuError::InstructionLimit(_)) => {
                let next =
                    interpreter
                        .last_state()
                        .cloned()
                        .ok_or_else(|| JitError::ColdExecution {
                            address,
                            detail: "interpreter stopped without a last state".to_string(),
                        })?;
                *state = next;
                Ok(())
            }
            Err(error) => Err(JitError::ColdExecution {
                address,
                detail: error.to_string(),
            }),
        }
    }
}

impl Default for JitEngine {
    fn default() -> Self {
        Self::new(JitConfig::default())
    }
}

fn has_byte(memory: &dyn Memory, address: u64) -> bool {
    let mut byte = [0_u8; 1];
    memory.fetch(address, &mut byte).is_ok()
}

fn read_source(memory: &dyn Memory, address: u64, length: usize) -> Result<Vec<u8>, JitError> {
    let mut source = vec![0_u8; length];
    let mut offset = 0_usize;
    while offset < length {
        let take = (length - offset).min(64);
        let at = address
            .checked_add(offset as u64)
            .ok_or(JitError::SourceRead {
                address,
                length,
                detail: "source address overflow".to_string(),
            })?;
        if memory
            .fetch(at, &mut source[offset..offset + take])
            .is_err()
        {
            // Some Memory implementations reject a width that crosses a committed-page
            // boundary. The planner's lookahead hashes those bytes one at a time, so cache
            // fingerprints must do the same or a block at the boundary would never persist.
            for index in 0..take {
                let byte_at = at.checked_add(index as u64).ok_or(JitError::SourceRead {
                    address: at,
                    length: take,
                    detail: "source address overflow".to_string(),
                })?;
                memory
                    .fetch(byte_at, &mut source[offset + index..offset + index + 1])
                    .map_err(|error| JitError::source_read(byte_at, 1, &error))?;
            }
        }
        offset += take;
    }
    Ok(source)
}

fn fingerprint_bytes(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Read the readable prefix of a small source window. This mirrors the planner's per-byte
/// lookahead fallback at committed-page boundaries.
fn read_readable_bytes(
    memory: &dyn Memory,
    address: u64,
    limit: usize,
) -> Result<Vec<u8>, JitError> {
    let mut bytes = Vec::with_capacity(limit);
    for index in 0..limit {
        let at = address
            .checked_add(index as u64)
            .ok_or(JitError::SourceRead {
                address,
                length: limit,
                detail: "source address overflow".to_string(),
            })?;
        let mut byte = [0_u8; 1];
        if memory.fetch(at, &mut byte).is_err() {
            break;
        }
        bytes.push(byte[0]);
    }
    Ok(bytes)
}

fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

fn fingerprint(memory: &dyn Memory, address: u64, length: usize) -> Result<u64, JitError> {
    let mut hash = FNV_OFFSET;
    let mut offset = 0_usize;
    let mut buffer = [0_u8; 64];
    while offset < length {
        let remaining = length - offset;
        let take = remaining.min(buffer.len());
        let at = address
            .checked_add(offset as u64)
            .ok_or(JitError::SourceRead {
                address,
                length,
                detail: "source address overflow".to_string(),
            })?;
        memory
            .fetch(at, &mut buffer[..take])
            .map_err(|error| JitError::source_read(at, take, &error))?;
        for byte in &buffer[..take] {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        offset += take;
    }
    Ok(hash)
}

/// Hash the block and as much of one following instruction as is readable.
///
/// The lookahead catches a source change that moves a fallthrough boundary even when every byte
/// inside the old block is unchanged. Unreadable trailing bytes end the window. The caller also
/// compares the readable length, so a later mapping change that makes those bytes readable (or
/// removes them) invalidates the plan instead of silently keeping the old boundary.
fn fingerprint_with_lookahead(
    memory: &dyn Memory,
    address: u64,
    source_len: usize,
) -> Result<(u64, usize), JitError> {
    let mut hash = fingerprint(memory, address, source_len)?;
    let mut validation_len = source_len;
    let lookahead = address
        .checked_add(source_len as u64)
        .ok_or(JitError::SourceRead {
            address,
            length: source_len + MAX_INSTRUCTION_LEN,
            detail: "source address overflow".to_string(),
        })?;
    let mut extra = [0_u8; MAX_INSTRUCTION_LEN];
    if memory.fetch(lookahead, &mut extra).is_ok() {
        for byte in &extra {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        validation_len += MAX_INSTRUCTION_LEN;
    } else {
        // The lookahead can cross the end of a committed page. Hash only the bytes that are
        // actually readable so a block at the boundary still has a stable invalidation window.
        for offset in 0..MAX_INSTRUCTION_LEN {
            let at = lookahead
                .checked_add(offset as u64)
                .ok_or(JitError::SourceRead {
                    address: lookahead,
                    length: MAX_INSTRUCTION_LEN,
                    detail: "source address overflow".to_string(),
                })?;
            let mut byte = [0_u8; 1];
            if memory.fetch(at, &mut byte).is_err() {
                break;
            }
            hash ^= u64::from(byte[0]);
            hash = hash.wrapping_mul(FNV_PRIME);
            validation_len += 1;
        }
    }
    Ok((hash, validation_len))
}

fn context_from_state(state: &GuestState, memory_base: u64) -> GuestContext {
    GuestContext {
        registers: state.registers,
        flags: state.rflags,
        memory_base,
        exit_kind: BlockExitKind::Next as u64,
        exit_target: state.rip,
        xmm: state.xmm,
        ymm_high: state.ymm_high,
        mxcsr: state.mxcsr,
    }
}

fn context_to_state(state: &mut GuestState, context: &GuestContext) {
    state.registers = context.registers;
    state.rflags = context.flags;
    state.rip = context.exit_target;
    state.xmm = context.xmm;
    state.ymm_high = context.ymm_high;
    state.mxcsr = context.mxcsr;
    // Segment tracking and lock prefixes are per-instruction decoder details. They never survive
    // a completed block, and generated code does not model segment bases.
    state.active_segment = None;
    state.lock_prefix = false;
}

fn plan_end(instructions: &[Instruction]) -> Result<BlockEnd, JitError> {
    let last = instructions
        .last()
        .expect("callers check for an empty block");
    let address = last.address;
    match last.control {
        ControlFlow::Next => Ok(BlockEnd::Fallthrough {
            next: last.next_address(),
        }),
        ControlFlow::Jump { target, .. } => Ok(BlockEnd::Jump { target }),
        ControlFlow::ConditionalJump { target, .. } => Ok(BlockEnd::Conditional {
            target,
            next: last.next_address(),
        }),
        ControlFlow::Call { target, .. } => Ok(BlockEnd::Call {
            target,
            next: last.next_address(),
        }),
        ControlFlow::Return { .. } => Ok(BlockEnd::Return),
        ControlFlow::IndirectJump => Err(JitError::UnsupportedControl {
            address,
            detail: "indirect jump dispatch is not part of the Part 3 subset",
        }),
        ControlFlow::IndirectCall => Err(JitError::UnsupportedControl {
            address,
            detail: "indirect call dispatch is not part of the Part 3 subset",
        }),
        ControlFlow::Halt => Err(JitError::UnsupportedControl {
            address,
            detail: "hlt is not part of the Part 3 subset",
        }),
        ControlFlow::Trap(_) => Err(JitError::UnsupportedControl {
            address,
            detail: "trap is not dispatchable by the Part 3 subset",
        }),
    }
}

fn cold_exit(end: BlockEnd, rip: u64, address: u64) -> Result<BlockExitKind, JitError> {
    match end {
        BlockEnd::Fallthrough { next } if rip == next => Ok(BlockExitKind::Next),
        BlockEnd::Jump { target } if rip == target => Ok(BlockExitKind::Jump),
        BlockEnd::Conditional { target, next: _ } if rip == target => Ok(BlockExitKind::Jump),
        BlockEnd::Conditional { target: _, next } if rip == next => Ok(BlockExitKind::Next),
        BlockEnd::Call { target, .. } if rip == target => Ok(BlockExitKind::Call),
        BlockEnd::Return => Ok(BlockExitKind::Return),
        _ => Err(JitError::ColdExecution {
            address,
            detail: format!("cold interpreter exited to 0x{rip:x}, which does not match {end:?}"),
        }),
    }
}

/// Measure one translated block without retaining an engine.
///
/// This is used by the ignored benchmarks to report translation latency and generated size. It
/// performs the same planning and translation path as [`JitEngine`] but allocates no executable
/// page.
pub fn measure_translation(
    memory: &dyn Memory,
    address: u64,
    config: JitConfig,
) -> Result<(usize, usize, u64), JitError> {
    let engine = JitEngine::new(config);
    let plan = engine.plan_block(memory, address)?;
    let translated = translate_with_options(
        &plan.instructions,
        OptimizationOptions {
            level: engine.config.optimization,
        },
    )
    .map_err(|source| JitError::Translation {
        address: source.address,
        source,
    })?;
    Ok((
        translated.instruction_words(),
        translated.code_len_bytes(),
        translated.instruction_count as u64,
    ))
}

/// Time one translation without retaining an engine.
pub fn benchmark_translation(
    memory: &dyn Memory,
    address: u64,
    config: JitConfig,
) -> Result<(std::time::Duration, usize), JitError> {
    let started = Instant::now();
    let (words, bytes, _) = measure_translation(memory, address, config)?;
    let elapsed = started.elapsed();
    let _ = words;
    Ok((elapsed, bytes))
}
