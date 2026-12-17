//! Part 4: a small dynamic JIT for the integer/control x86-64 subset.
//!
//! The pipeline is:
//!
//! ```text
//! guest bytes -> Part 2 decode_at -> Vec<Instruction> -> Part 3 translate
//!             -> one validated RX page per hot block -> AAPCS64 call -> dispatcher
//! ```
//!
//! The module is opt-in. It does not replace `Engine::run`, `Interpreter` or the HLE attachment
//! path. Callers choose the guest mapping and the host pointer for guest address zero, then use
//! [`JitEngine::run`]. Cold blocks remain in the interpreter until the configured hotness
//! threshold. Generated pages are RX, never RWX, and are released when invalidated or dropped.
//! The optional [`cache`] layer stores verified translations across launches; it never supplies
//! executable memory directly. A persistent hit is still checked and published by the RX path.
//!
//! See `engine/docs/jit.md` and `engine/docs/jit-cache.md` for the execution ABI, safety boundaries
//! and benchmark procedure.

pub mod adaptive;
pub mod cache;
mod engine;
mod error;
mod memory;
mod scheduler;

#[cfg(test)]
mod tests;

pub use adaptive::{
    AdaptiveConfig, AdaptiveStats, BlockProfile, CompilationLevel, MaintenanceBudget,
    MaintenanceReport, RecompileOutcome,
};
pub use cache::{
    CacheEntry, CacheError, CacheHit, CacheIdentity, CacheLimits, CacheStats, InstructionBoundary,
    TranslationCache, CACHE_FORMAT_VERSION, JIT_ABI_VERSION, JIT_TRANSLATION_VERSION,
};
pub use engine::{
    benchmark_translation, cache_identity, measure_translation, JitBlockInfo, JitConfig, JitEngine,
    JitRun, JitStats, JitStop, JitTimings,
};
pub use error::JitError;
pub use memory::JitPageLease;
pub use scheduler::{TranslationPool, TranslationPoolConfig, TranslationPoolStats};
