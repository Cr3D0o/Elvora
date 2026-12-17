//! Explicit translation failures.
//!
//! The backend never guesses at an instruction it cannot translate exactly. Every failure names
//! the guest address and, where available, the decoded operation.

use crate::x86::{DecodeError, Operation, Width};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranslationErrorKind {
    /// The operation is outside the integer/control subset.
    UnsupportedOperation(Operation),
    /// A supported operation has an operand form the backend deliberately does not implement.
    UnsupportedOperand {
        operation: Operation,
        detail: &'static str,
    },
    /// A scalar width outside 8/16/32/64 bits reached the backend.
    UnsupportedWidth(Width),
    /// A decoded instruction has inconsistent fields (a decoder bug or a manual IR fixture).
    MalformedInstruction { detail: &'static str },
    /// A memory operand uses a segment base or 32-bit address size that needs guest state the
    /// block ABI does not expose.
    UnsupportedAddressing { detail: &'static str },
    /// A lock prefix requires atomic semantics; the scalar backend is not an atomic implementation.
    LockedMemory,
    /// The encoder ran out of reserved scratch registers for one instruction.
    ScratchExhausted,
    /// A direct branch target cannot be encoded in the generated block exit.
    BranchTargetOutOfRange { target: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslationError {
    pub address: u64,
    /// The x86 opcode byte when the decoded IR came from Part 2; zero for a manual fixture.
    pub opcode: u8,
    pub kind: TranslationErrorKind,
}

impl TranslationError {
    pub(crate) fn new(address: u64, opcode: u8, kind: TranslationErrorKind) -> Self {
        Self {
            address,
            opcode,
            kind,
        }
    }
}

impl fmt::Display for TranslationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot translate x86 instruction at 0x{:x} (opcode 0x{:02x}): ",
            self.address, self.opcode
        )?;
        match &self.kind {
            TranslationErrorKind::UnsupportedOperation(operation) => {
                write!(
                    f,
                    "operation {operation:?} is outside the translated subset"
                )
            }
            TranslationErrorKind::UnsupportedOperand { operation, detail } => {
                write!(f, "{operation:?} operand form is unsupported: {detail}")
            }
            TranslationErrorKind::UnsupportedWidth(width) => {
                write!(f, "unsupported scalar width {width:?}")
            }
            TranslationErrorKind::MalformedInstruction { detail } => {
                write!(f, "malformed IR: {detail}")
            }
            TranslationErrorKind::UnsupportedAddressing { detail } => {
                write!(f, "unsupported addressing: {detail}")
            }
            TranslationErrorKind::LockedMemory => {
                write!(f, "locked memory operations require atomic semantics")
            }
            TranslationErrorKind::ScratchExhausted => write!(f, "scratch register exhaustion"),
            TranslationErrorKind::BranchTargetOutOfRange { target } => {
                write!(f, "branch target 0x{target:x} is out of range")
            }
        }
    }
}

impl std::error::Error for TranslationError {}

/// A failure while decoding or translating a byte window.
#[derive(Debug)]
pub enum BlockTranslationError {
    Decode(DecodeError),
    Translation(TranslationError),
}

impl fmt::Display for BlockTranslationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => write!(f, "{error}"),
            Self::Translation(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for BlockTranslationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode(error) => Some(error),
            Self::Translation(error) => Some(error),
        }
    }
}

impl From<TranslationError> for BlockTranslationError {
    fn from(error: TranslationError) -> Self {
        Self::Translation(error)
    }
}

impl From<DecodeError> for BlockTranslationError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}
