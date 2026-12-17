//! Explicit JIT failures.
//!
//! A JIT failure must be distinguishable from a guest fault. Decode, translation, executable
//! memory, dispatch and cold-interpreter failures all keep their own context here.

use crate::arm64::TranslationError;
use crate::x86::DecodeError;
use std::fmt;

#[derive(Debug)]
pub enum JitError {
    /// The generated code needs a host pointer for guest address zero.
    MemoryBaseNull,
    /// A block plan produced no instruction.
    EmptyBlock { address: u64 },
    /// The block exceeded its configured source-byte bound.
    BlockTooLarge {
        address: u64,
        instructions: usize,
        bytes: usize,
    },
    /// The source bytes could not be read while planning a block.
    SourceRead {
        address: u64,
        length: usize,
        detail: String,
    },
    /// Part 2 rejected the bytes.
    Decode { address: u64, source: DecodeError },
    /// Part 3 rejected the decoded block.
    Translation {
        address: u64,
        source: TranslationError,
    },
    /// The block exit is outside the dispatchable Part 3 subset (for example an indirect jump).
    UnsupportedControl { address: u64, detail: &'static str },
    /// The executable page could not be created or changed to RX.
    ExecutableMemory { address: u64, detail: String },
    /// The generated words do not have the expected ARCANE block shape.
    InvalidGeneratedCode { address: u64, detail: &'static str },
    /// The generated code wrote an unknown block exit kind.
    InvalidExit { address: u64, kind: u64 },
    /// The cold interpreter failed before the block was hot.
    ColdExecution { address: u64, detail: String },
    /// The block cache reached its configured bound.
    CacheFull { limit: usize },
    /// Persistent cache setup, lookup or storage failed.
    Cache { detail: String },
    /// A configuration value is unusable.
    InvalidConfig { detail: &'static str },
    /// A translation worker could not start, stopped, panicked or timed out.
    Worker { detail: String },
    /// Guest source changed between planning and parallel publication.
    SourceChanged { address: u64 },
}

impl fmt::Display for JitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MemoryBaseNull => write!(f, "JIT guest memory base is null"),
            Self::EmptyBlock { address } => {
                write!(f, "JIT block at 0x{address:x} has no instruction")
            }
            Self::BlockTooLarge {
                address,
                instructions,
                bytes,
            } => write!(
                f,
                "JIT block at 0x{address:x} exceeded its bound after {instructions} instructions \
                 and {bytes} bytes"
            ),
            Self::SourceRead {
                address,
                length,
                detail,
            } => write!(
                f,
                "JIT cannot read {length} source bytes at 0x{address:x}: {detail}"
            ),
            Self::Decode { address, source } => {
                write!(f, "JIT decode failed at 0x{address:x}: {source}")
            }
            Self::Translation { address, source } => {
                write!(f, "JIT translation failed at 0x{address:x}: {source}")
            }
            Self::UnsupportedControl { address, detail } => {
                write!(
                    f,
                    "JIT block at 0x{address:x} has unsupported control: {detail}"
                )
            }
            Self::ExecutableMemory { address, detail } => {
                write!(f, "JIT executable page at 0x{address:x} failed: {detail}")
            }
            Self::InvalidGeneratedCode { address, detail } => {
                write!(
                    f,
                    "JIT generated code at 0x{address:x} is invalid: {detail}"
                )
            }
            Self::InvalidExit { address, kind } => {
                write!(f, "JIT block at 0x{address:x} wrote exit kind {kind}")
            }
            Self::ColdExecution { address, detail } => {
                write!(f, "JIT cold execution at 0x{address:x} failed: {detail}")
            }
            Self::CacheFull { limit } => {
                write!(f, "JIT block cache reached its limit of {limit}")
            }
            Self::Cache { detail } => write!(f, "JIT persistent cache error: {detail}"),
            Self::InvalidConfig { detail } => write!(f, "invalid JIT configuration: {detail}"),
            Self::Worker { detail } => write!(f, "JIT translation worker error: {detail}"),
            Self::SourceChanged { address } => {
                write!(f, "JIT source changed at 0x{address:x} during compilation")
            }
        }
    }
}

impl std::error::Error for JitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode { source, .. } => Some(source),
            Self::Translation { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl JitError {
    pub(crate) fn source_read(address: u64, length: usize, source: &dyn fmt::Display) -> Self {
        Self::SourceRead {
            address,
            length,
            detail: source.to_string(),
        }
    }

    pub(crate) fn executable_memory(address: u64, source: &dyn fmt::Display) -> Self {
        Self::ExecutableMemory {
            address,
            detail: source.to_string(),
        }
    }
}
