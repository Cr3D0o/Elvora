//! Architecture-independent x86-64 instruction representation.
//!
//! The decoder preserves the encoded operand sizes, register identities, memory addressing
//! structure and relative displacements. It does not resolve guest addresses or generate host
//! code; those are Part 3 concerns. All types are fixed-size and allocation-free.

/// The architectural maximum length of one x86 instruction, including every prefix.
pub const MAX_INSTRUCTION_LEN: usize = 15;

/// One of the sixteen 64-bit general-purpose registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Gpr {
    Rax,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
}

impl Gpr {
    pub const fn index(self) -> u8 {
        match self {
            Self::Rax => 0,
            Self::Rcx => 1,
            Self::Rdx => 2,
            Self::Rbx => 3,
            Self::Rsp => 4,
            Self::Rbp => 5,
            Self::Rsi => 6,
            Self::Rdi => 7,
            Self::R8 => 8,
            Self::R9 => 9,
            Self::R10 => 10,
            Self::R11 => 11,
            Self::R12 => 12,
            Self::R13 => 13,
            Self::R14 => 14,
            Self::R15 => 15,
        }
    }

    pub const fn from_index(index: u8) -> Option<Self> {
        Some(match index {
            0 => Self::Rax,
            1 => Self::Rcx,
            2 => Self::Rdx,
            3 => Self::Rbx,
            4 => Self::Rsp,
            5 => Self::Rbp,
            6 => Self::Rsi,
            7 => Self::Rdi,
            8 => Self::R8,
            9 => Self::R9,
            10 => Self::R10,
            11 => Self::R11,
            12 => Self::R12,
            13 => Self::R13,
            14 => Self::R14,
            15 => Self::R15,
            _ => return None,
        })
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Rax => "rax",
            Self::Rcx => "rcx",
            Self::Rdx => "rdx",
            Self::Rbx => "rbx",
            Self::Rsp => "rsp",
            Self::Rbp => "rbp",
            Self::Rsi => "rsi",
            Self::Rdi => "rdi",
            Self::R8 => "r8",
            Self::R9 => "r9",
            Self::R10 => "r10",
            Self::R11 => "r11",
            Self::R12 => "r12",
            Self::R13 => "r13",
            Self::R14 => "r14",
            Self::R15 => "r15",
        }
    }
}

/// The four legacy high-byte registers. They exist only without a REX prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HighByte {
    Ah,
    Ch,
    Dh,
    Bh,
}

impl HighByte {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ah => "ah",
            Self::Ch => "ch",
            Self::Dh => "dh",
            Self::Bh => "bh",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SegmentRegister {
    Es,
    Cs,
    Ss,
    Ds,
    Fs,
    Gs,
}

impl SegmentRegister {
    pub const fn from_prefix(byte: u8) -> Option<Self> {
        Some(match byte {
            0x26 => Self::Es,
            0x2e => Self::Cs,
            0x36 => Self::Ss,
            0x3e => Self::Ds,
            0x64 => Self::Fs,
            0x65 => Self::Gs,
            _ => return None,
        })
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Es => "es",
            Self::Cs => "cs",
            Self::Ss => "ss",
            Self::Ds => "ds",
            Self::Fs => "fs",
            Self::Gs => "gs",
        }
    }
}

/// A register named by the instruction. Vector registers keep their architectural number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Register {
    Gpr(Gpr),
    HighByte(HighByte),
    Xmm(u8),
    Ymm(u8),
    Segment(SegmentRegister),
}

/// The encoded width of an operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Width {
    Byte,
    Word,
    Dword,
    Qword,
    Xmmword,
    Ymmword,
}

impl Width {
    pub const fn bytes(self) -> u8 {
        match self {
            Self::Byte => 1,
            Self::Word => 2,
            Self::Dword => 4,
            Self::Qword => 8,
            Self::Xmmword => 16,
            Self::Ymmword => 32,
        }
    }

    pub const fn bits(self) -> u16 {
        match self {
            Self::Byte => 8,
            Self::Word => 16,
            Self::Dword => 32,
            Self::Qword => 64,
            Self::Xmmword => 128,
            Self::Ymmword => 256,
        }
    }

    pub const fn is_vector(self) -> bool {
        matches!(self, Self::Xmmword | Self::Ymmword)
    }
}

/// An immediate. `value` is the raw encoded bit pattern, zero-extended into `u64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Immediate {
    pub value: u64,
    pub width: Width,
    /// True when the instruction form sign-extends the immediate to the operand width.
    pub signed: bool,
}

impl Immediate {
    pub const fn unsigned(value: u64, width: Width) -> Self {
        Self {
            value,
            width,
            signed: false,
        }
    }

    pub const fn signed(value: i64, width: Width) -> Self {
        Self {
            value: value as u64,
            width,
            signed: true,
        }
    }

    /// The immediate as a signed value, using the encoded width to sign-extend it.
    pub const fn as_i64(self) -> i64 {
        match self.width {
            Width::Byte => self.value as u8 as i8 as i64,
            Width::Word => self.value as u16 as i16 as i64,
            Width::Dword => self.value as u32 as i32 as i64,
            Width::Qword | Width::Xmmword => self.value as i64,
            Width::Ymmword => self.value as i64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddressWidth {
    Bits32,
    Bits64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryAccess {
    /// The effective address is formed but no memory is read or written (for example LEA/NOP).
    None,
    Read,
    Write,
    ReadWrite,
}

/// A memory operand before address resolution. The decoder never adds a segment base or a
/// register value; Part 3 supplies those.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryOperand {
    pub base: Option<Gpr>,
    pub index: Option<Gpr>,
    /// 1, 2, 4 or 8. A value of 1 still means "no scale" when `index` is None.
    pub scale: u8,
    pub displacement: i64,
    pub segment: Option<SegmentRegister>,
    pub address_width: AddressWidth,
    pub width: Width,
    /// True when the displacement is relative to the address after the complete instruction.
    pub rip_relative: bool,
    pub access: MemoryAccess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisterOperand {
    pub register: Register,
    pub width: Width,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    Register(RegisterOperand),
    Immediate(Immediate),
    Memory(MemoryOperand),
}

impl Operand {
    pub const fn register(register: Register, width: Width) -> Self {
        Self::Register(RegisterOperand { register, width })
    }

    pub const fn register_value(self) -> Option<Register> {
        match self {
            Self::Register(operand) => Some(operand.register),
            _ => None,
        }
    }
}

/// A fixed-capacity operand list. Four slots cover every supported encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operands {
    items: [Operand; 4],
    len: u8,
}

impl Default for Operands {
    fn default() -> Self {
        Self::empty()
    }
}

impl Operands {
    pub const fn empty() -> Self {
        Self {
            items: [Operand::Immediate(Immediate {
                value: 0,
                width: Width::Byte,
                signed: false,
            }); 4],
            len: 0,
        }
    }

    pub fn push(&mut self, operand: Operand) {
        debug_assert!((self.len as usize) < self.items.len());
        if (self.len as usize) < self.items.len() {
            self.items[self.len as usize] = operand;
            self.len += 1;
        }
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_slice(&self) -> &[Operand] {
        &self.items[..self.len as usize]
    }

    pub fn get(&self, index: usize) -> Option<&Operand> {
        self.as_slice().get(index)
    }
}

/// The arithmetic flags a condition reads. This is a small set, not a `bitflags` dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FlagSet(u16);

impl FlagSet {
    pub const EMPTY: Self = Self(0);
    pub const CF: Self = Self(1 << 0);
    pub const IF: Self = Self(1 << 9);
    pub const DF: Self = Self(1 << 10);
    pub const PF: Self = Self(1 << 2);
    pub const AF: Self = Self(1 << 4);
    pub const ZF: Self = Self(1 << 6);
    pub const SF: Self = Self(1 << 7);
    pub const OF: Self = Self(1 << 11);
    /// CF, PF, AF, ZF, SF and OF.
    pub const ARITHMETIC: Self = Self(0x08d5);

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn bits(self) -> u16 {
        self.0
    }
}

impl core::ops::BitOr for FlagSet {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

/// Flags read, written or left undefined by an instruction. A flag in neither `read` nor
/// `written` is preserved. The decoder does not compute flag values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FlagEffects {
    pub read: FlagSet,
    pub written: FlagSet,
    pub undefined: FlagSet,
}

impl FlagEffects {
    pub const fn none() -> Self {
        Self {
            read: FlagSet::EMPTY,
            written: FlagSet::EMPTY,
            undefined: FlagSet::EMPTY,
        }
    }

    pub const fn read(flags: FlagSet) -> Self {
        Self {
            read: flags,
            written: FlagSet::EMPTY,
            undefined: FlagSet::EMPTY,
        }
    }

    pub const fn written(flags: FlagSet) -> Self {
        Self {
            read: FlagSet::EMPTY,
            written: flags,
            undefined: FlagSet::EMPTY,
        }
    }
}

/// The sixteen x86 condition encodings, in their architectural low-nibble order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Condition {
    Overflow,
    NotOverflow,
    Below,
    AboveOrEqual,
    Equal,
    NotEqual,
    BelowOrEqual,
    Above,
    Sign,
    NotSign,
    Parity,
    NotParity,
    Less,
    GreaterOrEqual,
    LessOrEqual,
    Greater,
}

impl Condition {
    pub const fn from_low_nibble(nibble: u8) -> Self {
        match nibble & 0x0f {
            0 => Self::Overflow,
            1 => Self::NotOverflow,
            2 => Self::Below,
            3 => Self::AboveOrEqual,
            4 => Self::Equal,
            5 => Self::NotEqual,
            6 => Self::BelowOrEqual,
            7 => Self::Above,
            8 => Self::Sign,
            9 => Self::NotSign,
            10 => Self::Parity,
            11 => Self::NotParity,
            12 => Self::Less,
            13 => Self::GreaterOrEqual,
            14 => Self::LessOrEqual,
            _ => Self::Greater,
        }
    }

    pub const fn flags(self) -> FlagSet {
        match self {
            Self::Overflow => FlagSet::OF,
            Self::NotOverflow => FlagSet::OF,
            Self::Below => FlagSet::CF,
            Self::AboveOrEqual => FlagSet::CF,
            Self::Equal => FlagSet::ZF,
            Self::NotEqual => FlagSet::ZF,
            Self::BelowOrEqual => FlagSet::CF.union(FlagSet::ZF),
            Self::Above => FlagSet::CF.union(FlagSet::ZF),
            Self::Sign => FlagSet::SF,
            Self::NotSign => FlagSet::SF,
            Self::Parity => FlagSet::PF,
            Self::NotParity => FlagSet::PF,
            Self::Less => FlagSet::SF.union(FlagSet::OF),
            Self::GreaterOrEqual => FlagSet::SF.union(FlagSet::OF),
            Self::LessOrEqual => FlagSet::SF.union(FlagSet::OF).union(FlagSet::ZF),
            Self::Greater => FlagSet::ZF.union(FlagSet::SF.union(FlagSet::OF)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrapKind {
    Breakpoint,
    InvalidOpcode,
    Privileged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlFlow {
    Next,
    Jump {
        target: u64,
        displacement: i64,
    },
    ConditionalJump {
        condition: Condition,
        target: u64,
        displacement: i64,
    },
    Call {
        target: u64,
        displacement: i64,
    },
    IndirectJump,
    IndirectCall,
    Return {
        adjust: u16,
    },
    Halt,
    Trap(TrapKind),
}

impl ControlFlow {
    /// True when the next guest instruction is not necessarily `address + length`.
    pub const fn ends_block(self) -> bool {
        !matches!(self, Self::Next)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackEffect {
    None,
    Push { bytes: u8 },
    Pop { bytes: u8 },
    Call { bytes: u8 },
    Return { bytes: u8, adjust: u16 },
    Leave,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FenceKind {
    Load,
    Full,
    Store,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvertOp {
    Cwde,
    Cdqe,
    Cdq,
    Cqo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimdOp {
    Movups,
    Movupd,
    Movss,
    Movsd,
    Movaps,
    Movapd,
    Movdqa,
    Movdqu,
    Movd,
    Movq,
    Addps,
    Addpd,
    Addss,
    Addsd,
    Subps,
    Subpd,
    Subss,
    Subsd,
    Mulps,
    Mulpd,
    Mulss,
    Mulsd,
    Divps,
    Divpd,
    Divss,
    Divsd,
    Sqrtps,
    Sqrtpd,
    Sqrtss,
    Sqrtsd,
    Xorps,
    Xorpd,
    Andps,
    Andpd,
    Andnps,
    Andnpd,
    Orps,
    Orpd,
    Ucomiss,
    Ucomisd,
    Comiss,
    Comisd,
    Pand,
    Pandn,
    Por,
    Pxor,
    Paddb,
    Paddw,
    Paddd,
    Paddq,
    Psubb,
    Psubw,
    Psubd,
    Psubq,
    Pcmpeqb,
    Pcmpeqw,
    Pcmpeqd,
    Pcmpgtb,
    Pcmpgtw,
    Pcmpgtd,
    Pshufd,
    Pshufb,
    Pmovmskb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VexOp {
    Vmovups,
    Vmovupd,
    Vmovss,
    Vmovsd,
    Vmovaps,
    Vmovapd,
    Vmovdqa,
    Vmovdqu,
    Vaddps,
    Vaddpd,
    Vaddss,
    Vaddsd,
    Vsubps,
    Vsubpd,
    Vsubss,
    Vsubsd,
    Vmulps,
    Vmulpd,
    Vmulss,
    Vmulsd,
    Vdivps,
    Vdivpd,
    Vdivss,
    Vdivsd,
    Vsqrtps,
    Vsqrtpd,
    Vsqrtss,
    Vsqrtsd,
    Vxorps,
    Vxorpd,
    Vandps,
    Vandpd,
    Vandnps,
    Vandnpd,
    Vorps,
    Vorpd,
    Vpand,
    Vpandn,
    Vpor,
    Vpxor,
    Vpaddb,
    Vpaddw,
    Vpaddd,
    Vpaddq,
    Vpsubb,
    Vpsubw,
    Vpsubd,
    Vpsubq,
    Vpcmpeqb,
    Vpcmpeqw,
    Vpcmpeqd,
    Vpcmpgtb,
    Vpcmpgtw,
    Vpcmpgtd,
    Vpshufd,
    Vpshufb,
    Vpmovmskb,
    Vzeroupper,
}

/// A semantic operation. The decoder uses this instead of mnemonic strings so Part 3 can
/// dispatch on a stable value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Nop,
    Pause,
    Hlt,
    Int3,
    Cpuid,
    Rdtsc,
    Leave,
    Pushfq,
    Popfq,
    Push,
    Pop,
    Mov,
    Movzx,
    Movsx,
    Lea,
    Xchg,
    Movbe,
    Add,
    Or,
    Adc,
    Sbb,
    And,
    Sub,
    Xor,
    Cmp,
    Test,
    Inc,
    Dec,
    Neg,
    Not,
    Mul,
    Imul,
    Div,
    Idiv,
    Bsf,
    Bsr,
    Popcnt,
    Lzcnt,
    Tzcnt,
    Shl,
    Shr,
    Sar,
    Rol,
    Ror,
    Cmpxchg,
    Xadd,
    Bswap,
    Convert(ConvertOp),
    Jmp,
    Jcc(Condition),
    Call,
    Ret,
    Cmov(Condition),
    Setcc(Condition),
    Fence(FenceKind),
    Simd(SimdOp),
    Vex(VexOp),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RepeatPrefix {
    None,
    Rep,
    Repne,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpcodeMap {
    OneByte,
    TwoByte,
    ThreeByte38,
    ThreeByte3A,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VexInfo {
    pub map: OpcodeMap,
    /// The decoded (not inverted) vvvv field, 0..=15.
    pub vvvv: u8,
    pub l: bool,
    pub w: bool,
    /// The decoded pp field, 0..=3.
    pub pp: u8,
    pub r: bool,
    pub x: bool,
    pub b: bool,
}

/// Encoding provenance. Part 3 should consume the semantic fields, not re-decode these bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoding {
    pub lock: bool,
    pub repeat: RepeatPrefix,
    pub segment: Option<SegmentRegister>,
    pub operand_size_override: bool,
    pub address_size_override: bool,
    pub rex: Option<u8>,
    pub vex: Option<VexInfo>,
    pub opcode_map: OpcodeMap,
    pub opcode: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub address: u64,
    pub length: u8,
    pub operation: Operation,
    pub operands: Operands,
    pub flags: FlagEffects,
    pub control: ControlFlow,
    pub stack: StackEffect,
    pub encoding: Encoding,
}

impl Instruction {
    /// The address of the next sequential instruction. Direct branch targets are already absolute.
    pub const fn next_address(&self) -> u64 {
        self.address.wrapping_add(self.length as u64)
    }
}
