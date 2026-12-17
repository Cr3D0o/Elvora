//! Precise decoder diagnostics. The error path is allocation-free.

use super::ir::{OpcodeMap, MAX_INSTRUCTION_LEN};
use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidEncoding {
    BadPrefix,
    BadModRm,
    BadSib,
    RexBeforeVex,
    BadVex,
    LockOnRegister,
    LockOnNonLockable,
    InvalidOpcode,
    AddressOverflow,
    UnexpectedOperand,
}

impl fmt::Display for InvalidEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::BadPrefix => "invalid prefix combination",
            Self::BadModRm => "bad ModR/M encoding",
            Self::BadSib => "bad SIB encoding",
            Self::RexBeforeVex => "REX prefix before VEX",
            Self::BadVex => "invalid VEX encoding",
            Self::LockOnRegister => "LOCK with a register destination",
            Self::LockOnNonLockable => "LOCK on a non-lockable instruction",
            Self::InvalidOpcode => "invalid opcode",
            Self::AddressOverflow => "address computation overflow",
            Self::UnexpectedOperand => "operand form not valid for this opcode",
        };
        f.write_str(text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsupportedInstruction {
    pub opcode_map: OpcodeMap,
    pub opcode: u8,
    pub family: &'static str,
    pub reason: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivilegedInstruction {
    pub opcode: u8,
    pub name: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeErrorKind {
    Truncated { needed: u8, available: u8 },
    TooLong,
    Invalid(InvalidEncoding),
    Unsupported(UnsupportedInstruction),
    Privileged(PrivilegedInstruction),
    Memory { requested: usize },
}

impl DecodeErrorKind {
    pub const fn is_truncated(self) -> bool {
        matches!(self, Self::Truncated { .. })
    }

    pub const fn is_unsupported(self) -> bool {
        matches!(self, Self::Unsupported(_))
    }
}

/// A decoding failure with the bytes that were available and the exact failure point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError {
    pub address: u64,
    pub bytes: [u8; MAX_INSTRUCTION_LEN],
    /// Bytes available from `address`, capped at the architectural instruction limit.
    pub available: u8,
    /// Bytes consumed before the failure.
    pub consumed: u8,
    pub kind: DecodeErrorKind,
}

impl DecodeError {
    pub(crate) const fn new(
        address: u64,
        bytes: [u8; MAX_INSTRUCTION_LEN],
        available: u8,
        consumed: u8,
        kind: DecodeErrorKind,
    ) -> Self {
        Self {
            address,
            bytes,
            available,
            consumed,
            kind,
        }
    }

    pub(crate) const fn memory(address: u64, requested: usize) -> Self {
        Self {
            address,
            bytes: [0; MAX_INSTRUCTION_LEN],
            available: 0,
            consumed: 0,
            kind: DecodeErrorKind::Memory { requested },
        }
    }

    pub const fn is_truncated(&self) -> bool {
        self.kind.is_truncated()
    }

    pub const fn is_unsupported(&self) -> bool {
        self.kind.is_unsupported()
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "x86 decode error at 0x{:x} after {} byte(s): ",
            self.address, self.consumed
        )?;
        match self.kind {
            DecodeErrorKind::Truncated { needed, available } => {
                write!(f, "truncated (need {needed} bytes, have {available})")
            }
            DecodeErrorKind::TooLong => f.write_str("instruction exceeds 15 bytes"),
            DecodeErrorKind::Invalid(reason) => write!(f, "invalid encoding: {reason}"),
            DecodeErrorKind::Unsupported(unsupported) => write!(
                f,
                "unsupported {} instruction 0x{:02x} in {:?}: {}",
                unsupported.family, unsupported.opcode, unsupported.opcode_map, unsupported.reason
            ),
            DecodeErrorKind::Privileged(privileged) => write!(
                f,
                "privileged instruction {} (opcode 0x{:02x})",
                privileged.name, privileged.opcode
            ),
            DecodeErrorKind::Memory { requested } => {
                write!(f, "guest memory cannot supply {requested} bytes")
            }
        }?;
        if self.available > 0 {
            f.write_str(" [bytes:")?;
            for byte in self.bytes.iter().take(self.available as usize) {
                write!(f, " {byte:02x}")?;
            }
            f.write_str(" ]")?;
        }
        Ok(())
    }
}

impl std::error::Error for DecodeError {}
