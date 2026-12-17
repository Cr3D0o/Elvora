//! Generated-code ABI for translated blocks.
//!
//! A translated block is a normal AAPCS64 function with signature
//! `extern "C" fn(*mut GuestContext)`. It follows the platform calling convention, so the host
//! saves and restores every callee-saved register it uses. The context is a fixed, `repr(C)`
//! structure: the first sixteen fields are the guest GPRs, followed by the packed x86 flags, the
//! guest memory base, the runtime exit kind, the runtime exit target, and the vector state used by
//! Part 8. The vector fields are appended so every existing scalar offset stays unchanged.
//!
//! This ABI is intentionally small and explicit. Part 4 can call a block, inspect [`BlockEnd`],
//! apply the guest instruction pointer, and dispatch the next block without knowing which ARM64
//! registers the translator used.

use crate::x86::Gpr;

/// Host register that holds the x86 flags word.
pub const FLAGS_REGISTER: u8 = 25;
/// Host register that holds the guest memory base (a host pointer for guest address zero).
pub const MEMORY_BASE_REGISTER: u8 = 26;
/// Host register that holds the context pointer.
pub const CONTEXT_REGISTER: u8 = 27;
/// Host registers reserved for the generated block epilogue.
pub const EXIT_KIND_REGISTER: u8 = 16;
pub const EXIT_TARGET_REGISTER: u8 = 17;

/// Offset of the first low XMM half in [`GuestContext`]. Each entry is 16 bytes.
pub const XMM_OFFSET: u16 = 160;
/// Offset of the first upper YMM half in [`GuestContext`]. Each entry is 16 bytes.
pub const YMM_HIGH_OFFSET: u16 = 416;
/// Offset of the saved MXCSR word in [`GuestContext`].
pub const MXCSR_OFFSET: u16 = 672;
/// Default MXCSR: all exceptions masked, round-to-nearest-even, FTZ/DAZ clear.
pub const DEFAULT_MXCSR: u32 = 0x1f80;

/// The runtime value written to [`GuestContext::exit_kind`].
#[repr(u64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockExitKind {
    Next = 0,
    Jump = 1,
    Call = 2,
    Return = 3,
}

impl BlockExitKind {
    pub const fn from_u64(value: u64) -> Option<Self> {
        Some(match value {
            0 => Self::Next,
            1 => Self::Jump,
            2 => Self::Call,
            3 => Self::Return,
            _ => return None,
        })
    }
}

/// Guest register file and block-dispatch state shared with generated ARM64 code.
///
/// The field order is part of the generated-code ABI. Do not reorder or add fields without
/// changing the prologue offsets in the translator.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestContext {
    pub registers: [u64; 16],
    pub flags: u64,
    pub memory_base: u64,
    pub exit_kind: u64,
    pub exit_target: u64,
    /// Low 128 bits of each XMM/YMM register.
    pub xmm: [u128; 16],
    /// Upper 128 bits of each YMM register. Legacy SSE writes preserve these halves; VEX.128
    /// writes clear the written register's half.
    pub ymm_high: [u128; 16],
    pub mxcsr: u32,
}

impl GuestContext {
    pub const fn new() -> Self {
        Self {
            registers: [0; 16],
            flags: 1 << 1,
            memory_base: 0,
            exit_kind: 0,
            exit_target: 0,
            xmm: [0; 16],
            ymm_high: [0; 16],
            mxcsr: DEFAULT_MXCSR,
        }
    }

    pub fn register(&self, gpr: Gpr) -> u64 {
        self.registers[gpr.index() as usize]
    }

    pub fn register_mut(&mut self, gpr: Gpr) -> &mut u64 {
        &mut self.registers[gpr.index() as usize]
    }

    pub fn exit(&self) -> Option<BlockExitKind> {
        BlockExitKind::from_u64(self.exit_kind)
    }
}

impl Default for GuestContext {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn vector_state_layout_and_defaults_are_stable() {
        assert_eq!(offset_of!(GuestContext, registers), 0);
        assert_eq!(offset_of!(GuestContext, flags), 128);
        assert_eq!(offset_of!(GuestContext, memory_base), 136);
        assert_eq!(offset_of!(GuestContext, exit_kind), 144);
        assert_eq!(offset_of!(GuestContext, exit_target), 152);
        assert_eq!(offset_of!(GuestContext, xmm), usize::from(XMM_OFFSET));
        assert_eq!(
            offset_of!(GuestContext, ymm_high),
            usize::from(YMM_HIGH_OFFSET)
        );
        assert_eq!(offset_of!(GuestContext, mxcsr), usize::from(MXCSR_OFFSET));
        assert_eq!(size_of::<GuestContext>(), 688);
        assert_eq!(GuestContext::new().mxcsr, DEFAULT_MXCSR);
        assert_eq!(GuestContext::new().xmm, [0; 16]);
        assert_eq!(GuestContext::new().ymm_high, [0; 16]);
    }
}

/// The static shape of a translated block's exit.
///
/// `Conditional` is the only end that can produce either [`BlockExitKind::Jump`] or
/// [`BlockExitKind::Next`] at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockEnd {
    Fallthrough { next: u64 },
    Jump { target: u64 },
    Conditional { target: u64, next: u64 },
    Call { target: u64, next: u64 },
    Return,
}

/// A translated guest basic block and its generated ARM64 words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslatedBlock {
    /// Little-endian ARM64 instruction words, including the function prologue and epilogue.
    pub code: Vec<u32>,
    /// Number of guest instructions consumed.
    pub instruction_count: usize,
    /// Number of guest bytes consumed.
    pub guest_bytes: usize,
    /// Static exit shape, used by Part 4 for dispatch and diagnostics.
    pub end: BlockEnd,
}

impl TranslatedBlock {
    /// The generated code as little-endian bytes, ready for an executable page.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.code.len() * 4);
        for word in &self.code {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    /// Number of generated ARM64 instructions.
    pub fn instruction_words(&self) -> usize {
        self.code.len()
    }

    pub fn code_len_bytes(&self) -> usize {
        self.code.len() * 4
    }
}
