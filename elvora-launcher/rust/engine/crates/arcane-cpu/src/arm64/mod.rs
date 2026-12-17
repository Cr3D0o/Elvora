//! ARM64 backend for Elvora's x86-64 translator.
//!
//! The backend consumes the Part 2 [`crate::x86::Instruction`] IR and emits executable AAPCS64
//! code for the integer and control subset. It is a basic-block translator, not a JIT: code pages,
//! dispatch, caching and linking belong to Part 4.

pub mod context;
pub mod encode;
pub mod error;
pub mod optimize;
pub mod translate;
pub mod vector_encode;

#[cfg(test)]
mod tests;

pub use context::{
    BlockEnd, BlockExitKind, GuestContext, TranslatedBlock, CONTEXT_REGISTER, EXIT_KIND_REGISTER,
    EXIT_TARGET_REGISTER, FLAGS_REGISTER, MEMORY_BASE_REGISTER,
};
pub use error::{BlockTranslationError, TranslationError, TranslationErrorKind};
pub use optimize::{analyze_block, BlockFacts, OptimizationLevel, OptimizationOptions};
pub use translate::{
    translate, translate_block, translate_block_with_options, translate_with_options,
};
