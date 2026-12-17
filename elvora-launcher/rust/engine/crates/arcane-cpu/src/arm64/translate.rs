//! x86-64 IR to ARM64 block translation.
//!
//! The translator is intentionally a basic-block compiler, not a JIT: it returns an owned ARM64
//! word buffer and a static exit description. It never allocates executable memory and never runs
//! translated guest code. Part 4 can place the words on an executable page and dispatch them.
//!
//! ## Guest register map
//!
//! | x86-64 | ARM64 | Notes |
//! |--------|-------|-------|
//! | rax..r15 | x0..x15 | direct mapping; x16/x17 are reserved for block exit |
//! | rflags | x25 | packed x86 flags, not ARM64 NZCV |
//! | guest memory base | x26 | host pointer for guest address zero |
//! | context pointer | x27 | `GuestContext` |
//! | scratch | x16, x17, x19..x24, x28..x30 | x16/x17 carry the block exit; used callee-saved scratch and x30 are saved by the prologue |
//!
//! The packed flags model is deliberate. x86 subtraction borrow and ARM64 subtraction carry have
//! opposite meanings, and x86 exposes PF/AF, which ARM64 NZCV does not. Computing the x86 bits
//! explicitly is longer than reusing NZCV, but it preserves observable behavior.

use super::context::{
    BlockEnd, TranslatedBlock, CONTEXT_REGISTER, EXIT_KIND_REGISTER, EXIT_TARGET_REGISTER,
    FLAGS_REGISTER, MEMORY_BASE_REGISTER, XMM_OFFSET, YMM_HIGH_OFFSET,
};
use super::encode::{self, Shift, SP, XZR};
use super::error::{BlockTranslationError, TranslationError, TranslationErrorKind};
use super::optimize::{analyze_block, BlockFacts, OptimizationLevel, OptimizationOptions};
use super::vector_encode::{self as vector, FpSize, VecSize};
use crate::x86::{
    decode_one, Condition, ControlFlow, FlagSet, Gpr, Immediate, Instruction, MemoryOperand,
    Operand, Operation, Register, SimdOp, StackEffect, VexOp, Width,
};

const SAVE_BYTES: u16 = 224;
/// Guest XMM/YMM registers are mapped to q8..q23. Vector registers V0..V31 are a separate
/// register file from the guest GPRs X0..X15, so vector work never spills a guest GPR. AAPCS64
/// requires the low 64 bits of q8..q15 to survive a call; the prologue saves those eight full
/// registers once, and q16..q23 are caller-saved scratch.
const VECTOR_REGISTER_BASE: u8 = 8;
const VECTOR_SAVE_OFFSET: u16 = 96;
/// Scratch vector registers q24..q31 are caller-saved and need no spill.
const VECTOR_SCRATCH_BASE: u8 = 24;
const FLAGS_OFFSET: u16 = 128;
const MEMORY_BASE_OFFSET: u16 = 136;
const EXIT_KIND_OFFSET: u16 = 144;
const EXIT_TARGET_OFFSET: u16 = 152;
const CF_BIT: u8 = 0;
const PF_BIT: u8 = 2;
const AF_BIT: u8 = 4;
const ZF_BIT: u8 = 6;
const SF_BIT: u8 = 7;
const OF_BIT: u8 = 11;
const SCRATCH_REGISTERS: [u8; 11] = [16, 17, 19, 20, 21, 22, 23, 24, 28, 29, 30];

fn context_register_offset(gpr: Gpr) -> u16 {
    u16::from(gpr.index()) * 8
}

fn width_bits(width: Width) -> Result<u16, TranslationErrorKind> {
    match width {
        Width::Byte => Ok(8),
        Width::Word => Ok(16),
        Width::Dword => Ok(32),
        Width::Qword => Ok(64),
        Width::Xmmword | Width::Ymmword => Err(TranslationErrorKind::UnsupportedWidth(width)),
    }
}

fn is_64(width: Width) -> bool {
    width == Width::Qword
}

fn sign_bit(width: Width) -> Result<u8, TranslationErrorKind> {
    Ok((width_bits(width)? - 1) as u8)
}

fn sign_extend(value: u64, from: Width, to: Width) -> Result<u64, TranslationErrorKind> {
    let from_bits = width_bits(from)?;
    let to_bits = width_bits(to)?;
    if from_bits >= to_bits {
        return Ok(value);
    }
    let shift = 64 - from_bits;
    Ok((((value << shift) as i64) >> shift) as u64)
}

#[derive(Clone, Copy)]
struct Scratch {
    next: usize,
    used: u32,
}

impl Scratch {
    fn new() -> Self {
        Self { next: 0, used: 0 }
    }

    fn reset(&mut self) {
        self.next = 0;
    }

    fn alloc(&mut self) -> Result<u8, TranslationErrorKind> {
        let register = SCRATCH_REGISTERS
            .get(self.next)
            .copied()
            .ok_or(TranslationErrorKind::ScratchExhausted)?;
        self.next += 1;
        self.used |= 1 << register;
        Ok(register)
    }
}

#[derive(Clone, Copy)]
enum VectorBinary {
    AddInt(VecSize),
    SubInt(VecSize),
    EqInt(VecSize),
    GtInt(VecSize),
    And,
    Or,
    Xor,
    Andn,
    AddFp(FpSize),
    SubFp(FpSize),
    MulFp(FpSize),
    DivFp(FpSize),
}

#[derive(Clone, Copy)]
enum ScalarFloatOperation {
    Add,
    Sub,
    Mul,
    Div,
}

struct Emitter {
    code: Vec<u32>,
    scratch: Scratch,
    address: u64,
    opcode: u8,
    materialize_flags: bool,
    facts: BlockFacts,
    optimized: bool,
    loaded_vectors: u16,
    dirty_vectors: u16,
}

impl Emitter {
    fn new(address: u64, opcode: u8, facts: BlockFacts, optimized: bool) -> Self {
        Self {
            code: Vec::new(),
            scratch: Scratch::new(),
            address,
            opcode,
            materialize_flags: true,
            facts,
            optimized,
            loaded_vectors: 0,
            dirty_vectors: 0,
        }
    }

    fn guest_gpr(&self, register: Register, width: Width) -> Option<u8> {
        if !self.optimized || !matches!(width, Width::Dword | Width::Qword) {
            return None;
        }
        match register {
            Register::Gpr(gpr) => Some(gpr.index()),
            _ => None,
        }
    }

    fn direct_operand(&self, operand: &Operand, width: Width) -> Option<u8> {
        match operand {
            Operand::Register(register) if register.width == width => {
                self.guest_gpr(register.register, width)
            }
            _ => None,
        }
    }

    fn start_instruction(&mut self, instruction: &Instruction, materialize_flags: bool) {
        self.address = instruction.address;
        self.opcode = instruction.encoding.opcode;
        self.materialize_flags = materialize_flags;
        self.scratch.reset();
    }

    fn fail(&self, kind: TranslationErrorKind) -> TranslationError {
        TranslationError::new(self.address, self.opcode, kind)
    }

    fn emit(&mut self, word: u32) {
        self.code.push(word);
    }

    fn alloc(&mut self) -> Result<u8, TranslationError> {
        self.scratch.alloc().map_err(|kind| self.fail(kind))
    }

    fn emit_prologue(&mut self) {
        if !self.optimized {
            self.emit_legacy_prologue();
        }
        // The optimised prologue is built after the body so it can save only the callee-saved
        // registers the generated body actually used. The page envelope still requires the first
        // two words to be the frame subtraction and the x19 save.
    }

    fn saved_registers(&self) -> u32 {
        // x19 is always saved: the executable-page validator requires `str x19` as word two.
        let mut saved = (1_u32 << 19) | (1_u32 << CONTEXT_REGISTER);
        if !self.facts.flags_read.is_empty() || !self.facts.flags_written.is_empty() {
            saved |= 1_u32 << FLAGS_REGISTER;
        }
        if self.facts.uses_memory {
            saved |= 1_u32 << MEMORY_BASE_REGISTER;
        }
        for register in 19_u8..=30 {
            if self.scratch.used & (1_u32 << register) != 0 {
                saved |= 1_u32 << register;
            }
        }
        saved
    }

    fn build_optimized_prologue(&self) -> Vec<u32> {
        let saved = self.saved_registers();
        let mut code = Vec::new();
        code.push(encode::sub_imm(SP, SP, SAVE_BYTES, true));
        for register in 19_u8..=30 {
            if saved & (1_u32 << register) != 0 {
                code.push(encode::str_x(register, SP, u16::from(register - 19) * 8));
            }
        }
        if self.facts.uses_vectors {
            for guest in 0_u8..8 {
                code.push(vector::str_q(
                    Self::vector_host(guest),
                    SP,
                    VECTOR_SAVE_OFFSET + u16::from(guest) * 16,
                ));
            }
        }
        code.push(encode::mov_reg(CONTEXT_REGISTER, 0, true));
        let guest = self.facts.read_gprs | self.facts.written_gprs;
        for register in 0_u8..16 {
            if guest & (1 << register) == 0 {
                continue;
            }
            code.push(encode::ldr_x(
                register,
                CONTEXT_REGISTER,
                context_register_offset(Gpr::from_index(register).expect("0..16")),
            ));
        }
        // write_flags preserves TF/IF/DF and the reserved bit, so a writer also needs the old word.
        if !self.facts.flags_read.is_empty() || !self.facts.flags_written.is_empty() {
            code.push(encode::ldr_x(
                FLAGS_REGISTER,
                CONTEXT_REGISTER,
                FLAGS_OFFSET,
            ));
        }
        if self.facts.uses_memory {
            code.push(encode::ldr_x(
                MEMORY_BASE_REGISTER,
                CONTEXT_REGISTER,
                MEMORY_BASE_OFFSET,
            ));
        }
        code
    }

    fn emit_legacy_prologue(&mut self) {
        self.emit(encode::sub_imm(SP, SP, SAVE_BYTES, true));
        for (slot, register) in (19_u8..=30).enumerate() {
            self.emit(encode::str_x(register, SP, (slot as u16) * 8));
        }
        self.save_vector_registers();
        self.emit(encode::mov_reg(CONTEXT_REGISTER, 0, true));
        for register in 0_u8..16 {
            self.emit(encode::ldr_x(
                register,
                CONTEXT_REGISTER,
                context_register_offset(Gpr::from_index(register).expect("0..16")),
            ));
        }
        self.emit(encode::ldr_x(
            FLAGS_REGISTER,
            CONTEXT_REGISTER,
            FLAGS_OFFSET,
        ));
        self.emit(encode::ldr_x(
            MEMORY_BASE_REGISTER,
            CONTEXT_REGISTER,
            MEMORY_BASE_OFFSET,
        ));
    }

    fn emit_epilogue(&mut self) {
        if !self.optimized {
            self.emit_legacy_epilogue();
            return;
        }
        self.emit(encode::str_x(
            EXIT_KIND_REGISTER,
            CONTEXT_REGISTER,
            EXIT_KIND_OFFSET,
        ));
        self.emit(encode::str_x(
            EXIT_TARGET_REGISTER,
            CONTEXT_REGISTER,
            EXIT_TARGET_OFFSET,
        ));
        for register in 0_u8..16 {
            if self.facts.written_gprs & (1 << register) == 0 {
                continue;
            }
            self.emit(encode::str_x(
                register,
                CONTEXT_REGISTER,
                context_register_offset(Gpr::from_index(register).expect("0..16")),
            ));
        }
        if !self.facts.flags_written.is_empty() {
            self.emit(encode::str_x(
                FLAGS_REGISTER,
                CONTEXT_REGISTER,
                FLAGS_OFFSET,
            ));
        }
        self.flush_vector_registers();
        self.restore_vector_registers();
        let saved = self.saved_registers();
        for register in 19_u8..=30 {
            if saved & (1_u32 << register) != 0 {
                self.emit(encode::ldr_x(register, SP, u16::from(register - 19) * 8));
            }
        }
        self.emit(encode::add_imm(SP, SP, SAVE_BYTES, true));
        self.emit(encode::ret());
    }

    fn emit_legacy_epilogue(&mut self) {
        self.emit(encode::str_x(
            EXIT_KIND_REGISTER,
            CONTEXT_REGISTER,
            EXIT_KIND_OFFSET,
        ));
        self.emit(encode::str_x(
            EXIT_TARGET_REGISTER,
            CONTEXT_REGISTER,
            EXIT_TARGET_OFFSET,
        ));
        for register in 0_u8..16 {
            self.emit(encode::str_x(
                register,
                CONTEXT_REGISTER,
                context_register_offset(Gpr::from_index(register).expect("0..16")),
            ));
        }
        self.emit(encode::str_x(
            FLAGS_REGISTER,
            CONTEXT_REGISTER,
            FLAGS_OFFSET,
        ));
        self.flush_vector_registers();
        self.restore_vector_registers();
        for (slot, register) in (19_u8..=30).enumerate() {
            self.emit(encode::ldr_x(register, SP, (slot as u16) * 8));
        }
        self.emit(encode::add_imm(SP, SP, SAVE_BYTES, true));
        self.emit(encode::ret());
    }

    fn emit_branch_placeholder(&mut self) -> usize {
        let index = self.code.len();
        self.emit(encode::b(0));
        index
    }

    fn patch_branch(&mut self, branch: usize, target: usize) -> Result<(), TranslationError> {
        let offset = target as i64 - branch as i64;
        if !(-0x0200_0000..=0x01ff_ffff).contains(&offset) {
            return Err(self.fail(TranslationErrorKind::BranchTargetOutOfRange {
                target: target as u64,
            }));
        }
        self.code[branch] = encode::b(offset as i32);
        Ok(())
    }

    fn emit_fallthrough(&mut self, next: u64) {
        encode::move_u64(&mut self.code, EXIT_TARGET_REGISTER, next);
        self.emit(encode::movz(EXIT_KIND_REGISTER, 0, 0, false));
    }

    fn register_raw(&mut self, register: Register, width: Width) -> Result<u8, TranslationError> {
        width_bits(width).map_err(|kind| self.fail(kind))?;
        let scratch = self.alloc()?;
        match register {
            Register::Gpr(gpr) => {
                let guest = gpr.index();
                match width {
                    Width::Byte => self.emit(encode::ubfx(scratch, guest, 0, 8, false)),
                    Width::Word => self.emit(encode::ubfx(scratch, guest, 0, 16, false)),
                    Width::Dword => self.emit(encode::mov_reg(scratch, guest, false)),
                    Width::Qword => self.emit(encode::mov_reg(scratch, guest, true)),
                    _ => unreachable!("width checked"),
                }
            }
            Register::HighByte(high) => {
                if width != Width::Byte {
                    return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                        operation: Operation::Mov,
                        detail: "high-byte register with a non-byte width",
                    }));
                }
                let parent = match high {
                    crate::x86::HighByte::Ah => Gpr::Rax,
                    crate::x86::HighByte::Ch => Gpr::Rcx,
                    crate::x86::HighByte::Dh => Gpr::Rdx,
                    crate::x86::HighByte::Bh => Gpr::Rbx,
                };
                self.emit(encode::ubfx(scratch, parent.index(), 8, 8, false));
            }
            Register::Xmm(_) | Register::Ymm(_) => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Mov,
                    detail: "vector register operand",
                }));
            }
            Register::Segment(_) => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Mov,
                    detail: "segment register operand",
                }));
            }
        }
        Ok(scratch)
    }

    fn store_register(
        &mut self,
        register: Register,
        width: Width,
        source: u8,
    ) -> Result<(), TranslationError> {
        width_bits(width).map_err(|kind| self.fail(kind))?;
        let guest = match register {
            Register::Gpr(gpr) => gpr.index(),
            Register::HighByte(high) => {
                if width != Width::Byte {
                    return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                        operation: Operation::Mov,
                        detail: "high-byte register with a non-byte width",
                    }));
                }
                let parent = match high {
                    crate::x86::HighByte::Ah => Gpr::Rax,
                    crate::x86::HighByte::Ch => Gpr::Rcx,
                    crate::x86::HighByte::Dh => Gpr::Rdx,
                    crate::x86::HighByte::Bh => Gpr::Rbx,
                };
                self.emit(encode::bfi(parent.index(), source, 8, 8, true));
                return Ok(());
            }
            Register::Xmm(_) | Register::Ymm(_) => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Mov,
                    detail: "vector register operand",
                }));
            }
            Register::Segment(_) => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Mov,
                    detail: "segment register operand",
                }));
            }
        };
        match width {
            Width::Byte => self.emit(encode::bfi(guest, source, 0, 8, true)),
            Width::Word => self.emit(encode::bfi(guest, source, 0, 16, true)),
            Width::Dword => self.emit(encode::mov_reg(guest, source, false)),
            Width::Qword => self.emit(encode::mov_reg(guest, source, true)),
            _ => unreachable!("width checked"),
        }
        Ok(())
    }

    fn sign_extend_register(&mut self, register: u8, from: Width) -> Result<(), TranslationError> {
        match from {
            Width::Byte => self.emit(encode::sbfx(register, register, 0, 8, true)),
            Width::Word => self.emit(encode::sbfx(register, register, 0, 16, true)),
            Width::Dword => self.emit(encode::sbfx(register, register, 0, 32, true)),
            Width::Qword => {}
            _ => {
                return Err(self.fail(TranslationErrorKind::UnsupportedWidth(from)));
            }
        }
        Ok(())
    }

    fn load_immediate(
        &mut self,
        immediate: Immediate,
        target_width: Width,
        respect_signed: bool,
    ) -> Result<u8, TranslationError> {
        width_bits(target_width).map_err(|kind| self.fail(kind))?;
        let value = if respect_signed && immediate.signed {
            sign_extend(immediate.value, immediate.width, target_width)
                .map_err(|kind| self.fail(kind))?
        } else {
            immediate.value
        };
        let scratch = self.alloc()?;
        encode::move_u64(&mut self.code, scratch, value);
        Ok(scratch)
    }

    fn load_operand_raw(
        &mut self,
        operand: &Operand,
        expected_width: Width,
        instruction: &Instruction,
    ) -> Result<u8, TranslationError> {
        match operand {
            Operand::Register(register) => {
                if register.width != expected_width {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "register width differs from operation width",
                    }));
                }
                self.register_raw(register.register, expected_width)
            }
            Operand::Immediate(immediate) => self.load_immediate(*immediate, expected_width, true),
            Operand::Memory(memory) => {
                if memory.width != expected_width {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "memory width differs from operation width",
                    }));
                }
                self.load_memory(memory, instruction.next_address(), false)
            }
        }
    }

    fn load_operand_signed(
        &mut self,
        operand: &Operand,
        source_width: Width,
        instruction: &Instruction,
    ) -> Result<u8, TranslationError> {
        width_bits(source_width).map_err(|kind| self.fail(kind))?;
        match operand {
            Operand::Register(register) => {
                if register.width != source_width {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "signed source register width differs from decoded width",
                    }));
                }
                let scratch = self.register_raw(register.register, source_width)?;
                self.sign_extend_register(scratch, source_width)?;
                Ok(scratch)
            }
            Operand::Immediate(immediate) => {
                let value = if immediate.signed {
                    immediate.as_i64() as u64
                } else {
                    sign_extend(immediate.value, immediate.width, source_width)
                        .map_err(|kind| self.fail(kind))?
                };
                let scratch = self.alloc()?;
                encode::move_u64(&mut self.code, scratch, value);
                Ok(scratch)
            }
            Operand::Memory(memory) => {
                if memory.width != source_width {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "signed memory width differs from decoded width",
                    }));
                }
                self.load_memory(memory, instruction.next_address(), true)
            }
        }
    }

    fn guest_address(
        &mut self,
        memory: &MemoryOperand,
        next_address: u64,
    ) -> Result<u8, TranslationError> {
        let address = self.alloc()?;
        self.guest_address_into(address, memory, next_address)?;
        Ok(address)
    }

    fn guest_address_into(
        &mut self,
        address: u8,
        memory: &MemoryOperand,
        next_address: u64,
    ) -> Result<(), TranslationError> {
        if memory.segment.is_some() {
            return Err(self.fail(TranslationErrorKind::UnsupportedAddressing {
                detail: "segment-based memory operands need guest segment bases",
            }));
        }
        if memory.address_width != crate::x86::AddressWidth::Bits64 {
            return Err(self.fail(TranslationErrorKind::UnsupportedAddressing {
                detail: "32-bit address-size override is not translated",
            }));
        }
        if memory.rip_relative {
            // The IR stores the sign-extended displacement as i64; wrapping-add it to the next RIP.
            let value = next_address.wrapping_add(memory.displacement as u64);
            encode::move_u64(&mut self.code, address, value);
            return Ok(());
        }

        let base = match memory.base {
            Some(gpr) => Some(self.register_raw(Register::Gpr(gpr), Width::Qword)?),
            None => None,
        };
        let index = match memory.index {
            Some(gpr) => {
                if !matches!(memory.scale, 1 | 2 | 4 | 8) {
                    return Err(self.fail(TranslationErrorKind::UnsupportedAddressing {
                        detail: "memory index scale is not 1, 2, 4 or 8",
                    }));
                }
                Some(self.register_raw(Register::Gpr(gpr), Width::Qword)?)
            }
            None => None,
        };

        match (base, index) {
            (Some(base), Some(index)) => {
                let shift = memory.scale.trailing_zeros() as u8;
                self.emit(encode::add_reg_shift(
                    address,
                    base,
                    index,
                    Shift::Lsl,
                    shift,
                    true,
                ));
            }
            (Some(base), None) => self.emit(encode::mov_reg(address, base, true)),
            (None, Some(index)) => {
                if memory.scale == 1 {
                    self.emit(encode::mov_reg(address, index, true));
                } else {
                    self.emit(encode::add_reg_shift(
                        address,
                        XZR,
                        index,
                        Shift::Lsl,
                        memory.scale.trailing_zeros() as u8,
                        true,
                    ));
                }
            }
            (None, None) => self.emit(encode::movz(address, 0, 0, true)),
        }

        if memory.displacement != 0 {
            if (0..=0x0fff).contains(&memory.displacement) {
                self.emit(encode::add_imm(
                    address,
                    address,
                    memory.displacement as u16,
                    true,
                ));
            } else if (-0x0fff..0).contains(&memory.displacement) {
                self.emit(encode::sub_imm(
                    address,
                    address,
                    (-memory.displacement) as u16,
                    true,
                ));
            } else {
                let displacement = self.alloc()?;
                // The IR stores the sign-extended displacement; add it as a two's-complement u64.
                encode::move_u64(&mut self.code, displacement, memory.displacement as u64);
                self.emit(encode::add_reg(address, address, displacement, true));
            }
        }
        Ok(())
    }

    fn host_address(
        &mut self,
        memory: &MemoryOperand,
        next_address: u64,
    ) -> Result<u8, TranslationError> {
        let address = self.guest_address(memory, next_address)?;
        self.emit(encode::add_reg(
            address,
            MEMORY_BASE_REGISTER,
            address,
            true,
        ));
        Ok(address)
    }

    fn load_memory_at(
        &mut self,
        address: u8,
        width: Width,
        signed: bool,
    ) -> Result<u8, TranslationError> {
        let value = self.alloc()?;
        if signed {
            match width {
                Width::Byte => self.emit(encode::ldrsb_x(value, address)),
                Width::Word => self.emit(encode::ldrsh_x(value, address)),
                Width::Dword => self.emit(encode::ldrsw_x(value, address)),
                Width::Qword => self.emit(encode::ldr_x_reg(value, address)),
                _ => return Err(self.fail(TranslationErrorKind::UnsupportedWidth(width))),
            }
        } else {
            match width {
                Width::Byte => self.emit(encode::ldrb(value, address)),
                Width::Word => self.emit(encode::ldrh(value, address)),
                Width::Dword => self.emit(encode::ldr_w_reg(value, address)),
                Width::Qword => self.emit(encode::ldr_x_reg(value, address)),
                _ => return Err(self.fail(TranslationErrorKind::UnsupportedWidth(width))),
            }
        }
        Ok(value)
    }

    fn load_memory(
        &mut self,
        memory: &MemoryOperand,
        next_address: u64,
        signed: bool,
    ) -> Result<u8, TranslationError> {
        let address = self.host_address(memory, next_address)?;
        self.load_memory_at(address, memory.width, signed)
    }

    fn store_memory_at(
        &mut self,
        address: u8,
        width: Width,
        value: u8,
    ) -> Result<(), TranslationError> {
        match width {
            Width::Byte => self.emit(encode::strb(value, address)),
            Width::Word => self.emit(encode::strh(value, address)),
            Width::Dword => self.emit(encode::str_w_reg(value, address)),
            Width::Qword => self.emit(encode::str_x_reg(value, address)),
            _ => return Err(self.fail(TranslationErrorKind::UnsupportedWidth(width))),
        }
        Ok(())
    }

    fn store_memory(
        &mut self,
        memory: &MemoryOperand,
        next_address: u64,
        value: u8,
    ) -> Result<(), TranslationError> {
        let address = self.host_address(memory, next_address)?;
        self.store_memory_at(address, memory.width, value)
    }

    fn store_operand(
        &mut self,
        operand: &Operand,
        width: Width,
        value: u8,
        instruction: &Instruction,
    ) -> Result<(), TranslationError> {
        match operand {
            Operand::Register(register) => {
                if register.width != width {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "destination register width differs from operation width",
                    }));
                }
                self.store_register(register.register, width, value)
            }
            Operand::Memory(memory) => {
                if memory.width != width {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "destination memory width differs from operation width",
                    }));
                }
                self.store_memory(memory, instruction.next_address(), value)
            }
            Operand::Immediate(_) => Err(self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "immediate destination",
            })),
        }
    }

    fn store_result(
        &mut self,
        destination: &Operand,
        width: Width,
        value: u8,
        instruction: &Instruction,
        address: Option<u8>,
    ) -> Result<(), TranslationError> {
        match address {
            Some(address) => self.store_memory_at(address, width, value),
            None => self.store_operand(destination, width, value, instruction),
        }
    }

    fn destination_width(&self, instruction: &Instruction) -> Result<Width, TranslationError> {
        match instruction.operands.get(0) {
            Some(Operand::Register(register)) => Ok(register.width),
            Some(Operand::Memory(memory)) => Ok(memory.width),
            _ => Err(self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing destination operand",
            })),
        }
    }

    fn source_width(&self, instruction: &Instruction) -> Result<Width, TranslationError> {
        match instruction.operands.get(1) {
            Some(Operand::Register(register)) => Ok(register.width),
            Some(Operand::Immediate(immediate)) => Ok(immediate.width),
            Some(Operand::Memory(memory)) => Ok(memory.width),
            None => Err(self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing source operand",
            })),
        }
    }

    fn load_flags(&mut self) -> Result<u8, TranslationError> {
        let scratch = self.alloc()?;
        self.emit(encode::mov_reg(scratch, FLAGS_REGISTER, false));
        Ok(scratch)
    }

    fn bool_flag(&mut self, flags: u8, bit: u8) -> Result<u8, TranslationError> {
        let value = self.alloc()?;
        self.emit(encode::ubfx(value, flags, bit, 1, false));
        Ok(value)
    }

    fn invert_bool(&mut self, value: u8) -> Result<(), TranslationError> {
        let one = self.alloc()?;
        self.emit(encode::movz(one, 1, 0, false));
        self.emit(encode::eor_reg(value, value, one, false));
        Ok(())
    }

    fn condition_boolean(&mut self, condition: Condition) -> Result<u8, TranslationError> {
        let flags = if self.optimized {
            FLAGS_REGISTER
        } else {
            self.load_flags()?
        };
        match condition {
            Condition::Overflow => self.bool_flag(flags, OF_BIT),
            Condition::NotOverflow => {
                let value = self.bool_flag(flags, OF_BIT)?;
                self.invert_bool(value)?;
                Ok(value)
            }
            Condition::Below => self.bool_flag(flags, CF_BIT),
            Condition::AboveOrEqual => {
                let value = self.bool_flag(flags, CF_BIT)?;
                self.invert_bool(value)?;
                Ok(value)
            }
            Condition::Equal => self.bool_flag(flags, ZF_BIT),
            Condition::NotEqual => {
                let value = self.bool_flag(flags, ZF_BIT)?;
                self.invert_bool(value)?;
                Ok(value)
            }
            Condition::BelowOrEqual => {
                let cf = self.bool_flag(flags, CF_BIT)?;
                let zf = self.bool_flag(flags, ZF_BIT)?;
                self.emit(encode::orr_reg(cf, cf, zf, false));
                Ok(cf)
            }
            Condition::Above => {
                let cf = self.bool_flag(flags, CF_BIT)?;
                let zf = self.bool_flag(flags, ZF_BIT)?;
                self.emit(encode::orr_reg(cf, cf, zf, false));
                self.invert_bool(cf)?;
                Ok(cf)
            }
            Condition::Sign => self.bool_flag(flags, SF_BIT),
            Condition::NotSign => {
                let value = self.bool_flag(flags, SF_BIT)?;
                self.invert_bool(value)?;
                Ok(value)
            }
            Condition::Parity => self.bool_flag(flags, PF_BIT),
            Condition::NotParity => {
                let value = self.bool_flag(flags, PF_BIT)?;
                self.invert_bool(value)?;
                Ok(value)
            }
            Condition::Less => {
                let sf = self.bool_flag(flags, SF_BIT)?;
                let of = self.bool_flag(flags, OF_BIT)?;
                self.emit(encode::eor_reg(sf, sf, of, false));
                Ok(sf)
            }
            Condition::GreaterOrEqual => {
                let sf = self.bool_flag(flags, SF_BIT)?;
                let of = self.bool_flag(flags, OF_BIT)?;
                self.emit(encode::eor_reg(sf, sf, of, false));
                self.invert_bool(sf)?;
                Ok(sf)
            }
            Condition::LessOrEqual => {
                let sf = self.bool_flag(flags, SF_BIT)?;
                let of = self.bool_flag(flags, OF_BIT)?;
                let zf = self.bool_flag(flags, ZF_BIT)?;
                self.emit(encode::eor_reg(sf, sf, of, false));
                self.emit(encode::orr_reg(sf, sf, zf, false));
                Ok(sf)
            }
            Condition::Greater => {
                let sf = self.bool_flag(flags, SF_BIT)?;
                let of = self.bool_flag(flags, OF_BIT)?;
                let zf = self.bool_flag(flags, ZF_BIT)?;
                self.emit(encode::eor_reg(sf, sf, of, false));
                self.emit(encode::orr_reg(sf, sf, zf, false));
                self.invert_bool(sf)?;
                Ok(sf)
            }
        }
    }

    fn set_flag(&mut self, flags: u8, value: u8, bit: u8) {
        self.emit(encode::bfi(flags, value, bit, 1, false));
    }

    fn set_szp_flags(
        &mut self,
        flags: u8,
        result: u8,
        width: Width,
    ) -> Result<(), TranslationError> {
        let temp = self.alloc()?;
        self.emit(encode::ubfx(
            temp,
            result,
            sign_bit(width).map_err(|kind| self.fail(kind))?,
            1,
            is_64(width),
        ));
        self.set_flag(flags, temp, SF_BIT);
        self.emit(encode::cmp_imm(result, 0, is_64(width)));
        self.emit(encode::cset(temp, 0, false));
        self.set_flag(flags, temp, ZF_BIT);
        // Parity only depends on the low byte. Folding it into bit zero keeps the sequence
        // shorter than a table lookup and avoids another scratch register.
        self.emit(encode::eor_reg_shift(
            temp,
            result,
            result,
            Shift::Lsr,
            4,
            false,
        ));
        self.emit(encode::eor_reg_shift(
            temp,
            temp,
            temp,
            Shift::Lsr,
            2,
            false,
        ));
        self.emit(encode::eor_reg_shift(
            temp,
            temp,
            temp,
            Shift::Lsr,
            1,
            false,
        ));
        self.emit(encode::eor_one(temp, temp));
        self.set_flag(flags, temp, PF_BIT);
        Ok(())
    }

    fn new_flags_word(&mut self) -> Result<u8, TranslationError> {
        let flags = self.alloc()?;
        // Bit 1 is the architectural reserved flag and must stay set.
        self.emit(encode::movz(flags, 2, 0, false));
        Ok(flags)
    }

    fn write_flags(&mut self, flags: u8, preserve_carry: bool) -> Result<(), TranslationError> {
        // Update only the flags x86 arithmetic defines. CF/PF/AF/ZF/SF live in the low byte;
        // writing that byte keeps the reserved bit 1 and leaves TF/IF/DF alone. OF is separate.
        let old_carry = if preserve_carry {
            let old_carry = self.alloc()?;
            self.emit(encode::ubfx(old_carry, FLAGS_REGISTER, 0, 1, false));
            Some(old_carry)
        } else {
            None
        };
        self.emit(encode::bfi(FLAGS_REGISTER, flags, 0, 8, true));
        self.emit(encode::ubfx(flags, flags, 11, 1, false));
        self.emit(encode::bfi(FLAGS_REGISTER, flags, 11, 1, true));
        if let Some(old_carry) = old_carry {
            self.emit(encode::bfi(FLAGS_REGISTER, old_carry, 0, 1, true));
        }
        Ok(())
    }

    fn emit_add_flags(
        &mut self,
        width: Width,
        a: u8,
        b: u8,
        result: u8,
        preserve_carry: bool,
    ) -> Result<(), TranslationError> {
        if !self.materialize_flags {
            return Ok(());
        }
        let flags = self.new_flags_word()?;
        let cf = self.alloc()?;
        // CF for add is carry-out; compare the truncated result with the first operand.
        self.emit(encode::cmp_reg(result, a, is_64(width)));
        self.emit(encode::cset(cf, 3, is_64(width))); // LO
        self.set_flag(flags, cf, CF_BIT);
        self.set_szp_flags(flags, result, width)?;
        self.emit(encode::eor_reg(cf, a, result, is_64(width)));
        let other = self.alloc()?;
        self.emit(encode::eor_reg(other, b, result, is_64(width)));
        self.emit(encode::and_reg(cf, cf, other, is_64(width)));
        self.emit(encode::ubfx(
            cf,
            cf,
            sign_bit(width).map_err(|kind| self.fail(kind))?,
            1,
            is_64(width),
        ));
        self.set_flag(flags, cf, OF_BIT);
        if width != Width::Byte {
            self.emit(encode::eor_reg(cf, a, b, false));
            self.emit(encode::eor_reg(cf, cf, result, false));
            self.emit(encode::ubfx(cf, cf, 4, 1, false));
            self.set_flag(flags, cf, AF_BIT);
        }
        self.write_flags(flags, preserve_carry)?;
        Ok(())
    }

    fn emit_sub_flags(
        &mut self,
        width: Width,
        a: u8,
        b: u8,
        result: u8,
        preserve_carry: bool,
    ) -> Result<(), TranslationError> {
        if !self.materialize_flags {
            return Ok(());
        }
        let flags = self.new_flags_word()?;
        self.emit(encode::cmp_reg(a, b, is_64(width)));
        let cf = self.alloc()?;
        self.emit(encode::cset(cf, 3, is_64(width))); // LO: a < b, the x86 borrow
        self.set_flag(flags, cf, CF_BIT);
        self.set_szp_flags(flags, result, width)?;
        let right = self.alloc()?;
        self.emit(encode::eor_reg(cf, a, b, is_64(width)));
        self.emit(encode::eor_reg(right, a, result, is_64(width)));
        self.emit(encode::and_reg(cf, cf, right, is_64(width)));
        self.emit(encode::ubfx(
            cf,
            cf,
            sign_bit(width).map_err(|kind| self.fail(kind))?,
            1,
            is_64(width),
        ));
        self.set_flag(flags, cf, OF_BIT);
        if width != Width::Byte {
            self.emit(encode::eor_reg(cf, a, b, false));
            self.emit(encode::eor_reg(cf, cf, result, false));
            self.emit(encode::ubfx(cf, cf, 4, 1, false));
            self.set_flag(flags, cf, AF_BIT);
        }
        self.write_flags(flags, preserve_carry)?;
        Ok(())
    }

    fn emit_logical_flags(&mut self, width: Width, result: u8) -> Result<(), TranslationError> {
        if !self.materialize_flags {
            return Ok(());
        }
        let flags = self.new_flags_word()?;
        self.set_szp_flags(flags, result, width)?;
        self.write_flags(flags, false)?;
        Ok(())
    }

    fn emit_neg_flags(&mut self, width: Width, a: u8, result: u8) -> Result<(), TranslationError> {
        if !self.materialize_flags {
            return Ok(());
        }
        let flags = self.new_flags_word()?;
        let cf = self.alloc()?;
        self.emit(encode::cmp_imm(a, 0, is_64(width)));
        self.emit(encode::cset(cf, 1, is_64(width))); // NE
        self.set_flag(flags, cf, CF_BIT);
        self.set_szp_flags(flags, result, width)?;
        let min = self.alloc()?;
        let shift = sign_bit(width).map_err(|kind| self.fail(kind))?;
        encode::move_u64(&mut self.code, min, 1_u64 << shift);
        self.emit(encode::cmp_reg(a, min, is_64(width)));
        let of = self.alloc()?;
        self.emit(encode::cset(of, 0, is_64(width)));
        self.set_flag(flags, of, OF_BIT);
        if width != Width::Byte {
            self.emit(encode::eor_reg(cf, a, result, false));
            self.emit(encode::ubfx(cf, cf, 4, 1, false));
            self.set_flag(flags, cf, AF_BIT);
        }
        self.write_flags(flags, false)?;
        Ok(())
    }

    fn mask_result(&mut self, result: u8, width: Width) {
        match width {
            Width::Byte => self.emit(encode::ubfx(result, result, 0, 8, false)),
            Width::Word => self.emit(encode::ubfx(result, result, 0, 16, false)),
            Width::Dword | Width::Qword => {}
            _ => {}
        }
    }

    fn emit_alu(
        &mut self,
        instruction: &Instruction,
        operation: Operation,
    ) -> Result<(), TranslationError> {
        let width = self.destination_width(instruction)?;
        width_bits(width).map_err(|kind| self.fail(kind))?;
        let destination = instruction.operands.get(0).expect("destination");
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "ALU instruction without a source",
            })
        })?;
        let direct_a = match destination {
            Operand::Register(register) if register.width == width => {
                self.guest_gpr(register.register, width)
            }
            _ => None,
        };
        let direct_b = self.direct_operand(source, width);
        let (a, store_address) = match destination {
            Operand::Memory(memory) => {
                let address = self.host_address(memory, instruction.next_address())?;
                let value = self.load_memory_at(address, width, false)?;
                (value, Some(address))
            }
            _ => (
                match direct_a {
                    Some(a) => a,
                    None => self.load_operand_raw(destination, width, instruction)?,
                },
                None,
            ),
        };
        let is64 = is_64(width);
        let immediate_form = if self.optimized
            && !self.materialize_flags
            && direct_a.is_some()
            && !matches!(operation, Operation::Cmp | Operation::Test)
        {
            match source {
                Operand::Immediate(immediate)
                    if matches!(operation, Operation::Add | Operation::Sub) =>
                {
                    let value = if immediate.signed {
                        sign_extend(immediate.value, immediate.width, width)
                            .map_err(|kind| self.fail(kind))?
                    } else {
                        immediate.value
                    };
                    if width == Width::Dword {
                        (value & 0xffff_ffff <= 0x0fff).then_some((value & 0xffff_ffff) as u16)
                    } else {
                        (value <= 0x0fff).then_some(value as u16)
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        let direct_result = direct_a.filter(|_| !self.materialize_flags);
        let b = match (immediate_form, direct_b) {
            (Some(_), _) => XZR,
            (None, Some(b)) => b,
            (None, None) => self.load_operand_raw(source, width, instruction)?,
        };
        let result = match direct_result {
            Some(result) if !matches!(operation, Operation::Cmp | Operation::Test) => result,
            _ => self.alloc()?,
        };
        if let Some(immediate) = immediate_form {
            match operation {
                Operation::Add => self.emit(encode::add_imm(result, a, immediate, is64)),
                Operation::Sub => self.emit(encode::sub_imm(result, a, immediate, is64)),
                _ => unreachable!(),
            }
        } else {
            match operation {
                Operation::Add => self.emit(encode::add_reg(result, a, b, is64)),
                Operation::Sub | Operation::Cmp => self.emit(encode::sub_reg(result, a, b, is64)),
                Operation::And | Operation::Test => self.emit(encode::and_reg(result, a, b, is64)),
                Operation::Or => self.emit(encode::orr_reg(result, a, b, is64)),
                Operation::Xor => self.emit(encode::eor_reg(result, a, b, is64)),
                _ => {
                    return Err(self.fail(TranslationErrorKind::UnsupportedOperation(operation)));
                }
            }
        }
        self.mask_result(result, width);
        match operation {
            Operation::Add => {
                self.emit_add_flags(width, a, b, result, false)?;
                if direct_result.is_none() {
                    self.store_result(destination, width, result, instruction, store_address)?;
                }
            }
            Operation::Sub => {
                self.emit_sub_flags(width, a, b, result, false)?;
                if direct_result.is_none() {
                    self.store_result(destination, width, result, instruction, store_address)?;
                }
            }
            Operation::Cmp => self.emit_sub_flags(width, a, b, result, false)?,
            Operation::And | Operation::Or | Operation::Xor => {
                self.emit_logical_flags(width, result)?;
                if direct_result.is_none() {
                    self.store_result(destination, width, result, instruction, store_address)?;
                }
            }
            Operation::Test => self.emit_logical_flags(width, result)?,
            _ => unreachable!(),
        }
        Ok(())
    }

    fn emit_inc_dec(
        &mut self,
        instruction: &Instruction,
        increment: bool,
    ) -> Result<(), TranslationError> {
        let width = self.destination_width(instruction)?;
        width_bits(width).map_err(|kind| self.fail(kind))?;
        let destination = instruction.operands.get(0).expect("destination");
        let direct_a = match destination {
            Operand::Register(register) if register.width == width => {
                self.guest_gpr(register.register, width)
            }
            _ => None,
        };
        let (a, store_address) = match destination {
            Operand::Memory(memory) => {
                let address = self.host_address(memory, instruction.next_address())?;
                let value = self.load_memory_at(address, width, false)?;
                (value, Some(address))
            }
            _ => (
                match direct_a {
                    Some(a) => a,
                    None => self.load_operand_raw(destination, width, instruction)?,
                },
                None,
            ),
        };
        if let Some(a) = direct_a.filter(|_| !self.materialize_flags) {
            if increment {
                self.emit(encode::add_imm(a, a, 1, is_64(width)));
            } else {
                self.emit(encode::sub_imm(a, a, 1, is_64(width)));
            }
            return Ok(());
        }
        let one = self.alloc()?;
        self.emit(encode::movz(one, 1, 0, false));
        let result = self.alloc()?;
        if increment {
            self.emit(encode::add_reg(result, a, one, is_64(width)));
        } else {
            self.emit(encode::sub_reg(result, a, one, is_64(width)));
        }
        self.mask_result(result, width);
        if increment {
            self.emit_add_flags(width, a, one, result, true)?;
        } else {
            self.emit_sub_flags(width, a, one, result, true)?;
        }
        self.store_result(destination, width, result, instruction, store_address)?;
        Ok(())
    }

    fn emit_neg(&mut self, instruction: &Instruction) -> Result<(), TranslationError> {
        let width = self.destination_width(instruction)?;
        width_bits(width).map_err(|kind| self.fail(kind))?;
        let destination = instruction.operands.get(0).expect("destination");
        let direct_a = match destination {
            Operand::Register(register) if register.width == width => {
                self.guest_gpr(register.register, width)
            }
            _ => None,
        };
        let a = match direct_a {
            Some(a) => a,
            None => self.load_operand_raw(destination, width, instruction)?,
        };
        let result = match direct_a.filter(|_| !self.materialize_flags) {
            Some(result) => result,
            None => self.alloc()?,
        };
        self.emit(encode::sub_reg(result, XZR, a, is_64(width)));
        self.mask_result(result, width);
        self.emit_neg_flags(width, a, result)?;
        if !(direct_a.is_some() && !self.materialize_flags) {
            self.store_operand(destination, width, result, instruction)?;
        }
        Ok(())
    }

    fn emit_not(&mut self, instruction: &Instruction) -> Result<(), TranslationError> {
        let width = self.destination_width(instruction)?;
        width_bits(width).map_err(|kind| self.fail(kind))?;
        let destination = instruction.operands.get(0).expect("destination");
        let direct_a = match destination {
            Operand::Register(register) if register.width == width => {
                self.guest_gpr(register.register, width)
            }
            _ => None,
        };
        let a = match direct_a {
            Some(a) => a,
            None => self.load_operand_raw(destination, width, instruction)?,
        };
        let result = match direct_a {
            Some(result) => result,
            None => self.alloc()?,
        };
        self.emit(encode::mvn_reg(result, a, is_64(width)));
        self.mask_result(result, width);
        if direct_a.is_none() {
            self.store_operand(destination, width, result, instruction)?;
        }
        Ok(())
    }

    fn emit_bswap(&mut self, instruction: &Instruction) -> Result<(), TranslationError> {
        let width = self.destination_width(instruction)?;
        if !matches!(width, Width::Dword | Width::Qword) {
            return Err(self.fail(TranslationErrorKind::UnsupportedWidth(width)));
        }
        let destination = instruction.operands.get(0).expect("destination");
        let source = self.load_operand_raw(destination, width, instruction)?;
        let result = self.alloc()?;
        self.emit(encode::rev(result, source, width == Width::Qword));
        self.store_operand(destination, width, result, instruction)?;
        Ok(())
    }

    fn emit_mov(&mut self, instruction: &Instruction) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "MOV without a destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "MOV without a source",
            })
        })?;
        let width = self.destination_width(instruction)?;
        width_bits(width).map_err(|kind| self.fail(kind))?;
        if let Operand::Register(register) = source {
            if register.width != width {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "MOV register widths differ",
                }));
            }
        }
        if let Operand::Immediate(immediate) = source {
            if immediate.width.bytes() > width.bytes() && !immediate.signed {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "MOV immediate is wider than its destination",
                }));
            }
        }
        if self.optimized {
            if let Operand::Register(destination_register) = destination {
                if let Some(destination_gpr) = self.guest_gpr(destination_register.register, width)
                {
                    match source {
                        Operand::Register(source_register) if source_register.width == width => {
                            if let Some(source_gpr) =
                                self.guest_gpr(source_register.register, width)
                            {
                                if source_gpr == destination_gpr && width == Width::Qword {
                                    return Ok(());
                                }
                                self.emit(encode::mov_reg(
                                    destination_gpr,
                                    source_gpr,
                                    is_64(width),
                                ));
                                return Ok(());
                            }
                        }
                        Operand::Immediate(immediate) => {
                            let value = if immediate.signed {
                                sign_extend(immediate.value, immediate.width, width)
                                    .map_err(|kind| self.fail(kind))?
                            } else {
                                immediate.value
                            };
                            let value = if width == Width::Dword {
                                value & 0xffff_ffff
                            } else {
                                value
                            };
                            encode::move_u64(&mut self.code, destination_gpr, value);
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
        }
        let value = self.load_operand_raw(source, width, instruction)?;
        self.store_operand(destination, width, value, instruction)?;
        Ok(())
    }

    fn emit_movx(
        &mut self,
        instruction: &Instruction,
        signed: bool,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "MOVX without a destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "MOVX without a source",
            })
        })?;
        let destination_width = match destination {
            Operand::Register(register) => register.width,
            _ => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: instruction.operation,
                    detail: "MOVX destination must be a register",
                }));
            }
        };
        let source_width = self.source_width(instruction)?;
        width_bits(destination_width).map_err(|kind| self.fail(kind))?;
        width_bits(source_width).map_err(|kind| self.fail(kind))?;
        if destination_width.bytes() < source_width.bytes() {
            return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "MOVX destination is narrower than its source",
            }));
        }
        if self.optimized {
            if let (Operand::Register(destination_register), Operand::Register(source_register)) =
                (destination, source)
            {
                if let Some(destination_gpr) =
                    self.guest_gpr(destination_register.register, destination_width)
                {
                    let source_bits = width_bits(source_width).map_err(|kind| self.fail(kind))?;
                    match source_register.register {
                        Register::Gpr(source_gpr) if source_register.width == source_width => {
                            if signed {
                                self.emit(encode::sbfx(
                                    destination_gpr,
                                    source_gpr.index(),
                                    0,
                                    source_bits as u8,
                                    is_64(destination_width),
                                ));
                            } else {
                                self.emit(encode::ubfx(
                                    destination_gpr,
                                    source_gpr.index(),
                                    0,
                                    source_bits as u8,
                                    is_64(destination_width),
                                ));
                            }
                            return Ok(());
                        }
                        Register::HighByte(high) if source_width == Width::Byte => {
                            let parent = match high {
                                crate::x86::HighByte::Ah => Gpr::Rax,
                                crate::x86::HighByte::Ch => Gpr::Rcx,
                                crate::x86::HighByte::Dh => Gpr::Rdx,
                                crate::x86::HighByte::Bh => Gpr::Rbx,
                            };
                            if signed {
                                self.emit(encode::sbfx(
                                    destination_gpr,
                                    parent.index(),
                                    8,
                                    8,
                                    is_64(destination_width),
                                ));
                            } else {
                                self.emit(encode::ubfx(
                                    destination_gpr,
                                    parent.index(),
                                    8,
                                    8,
                                    is_64(destination_width),
                                ));
                            }
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
        }
        let value = if signed {
            self.load_operand_signed(source, source_width, instruction)?
        } else {
            self.load_operand_raw(source, source_width, instruction)?
        };
        self.store_operand(destination, destination_width, value, instruction)?;
        Ok(())
    }

    fn emit_lea(&mut self, instruction: &Instruction) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "LEA without a destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "LEA without an address",
            })
        })?;
        let width = match destination {
            Operand::Register(register) => register.width,
            _ => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Lea,
                    detail: "LEA destination must be a register",
                }));
            }
        };
        width_bits(width).map_err(|kind| self.fail(kind))?;
        if let (Some(destination_gpr), Operand::Memory(memory)) = (
            self.guest_gpr(
                match destination {
                    Operand::Register(register) => register.register,
                    _ => unreachable!(),
                },
                width,
            ),
            source,
        ) {
            self.guest_address_into(destination_gpr, memory, instruction.next_address())?;
            // The address calculation is 64-bit. An x86-64 dword LEA writes only EAX and clears
            // the upper 32 bits, so do that explicitly after computing into the X register.
            if width == Width::Dword {
                self.emit(encode::mov_reg(destination_gpr, destination_gpr, false));
            }
            return Ok(());
        }
        let address = match source {
            Operand::Memory(memory) => self.guest_address(memory, instruction.next_address())?,
            _ => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Lea,
                    detail: "LEA source must be memory",
                }));
            }
        };
        self.store_operand(destination, width, address, instruction)?;
        Ok(())
    }

    fn emit_cmov(
        &mut self,
        instruction: &Instruction,
        condition: Condition,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "CMOV without a destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "CMOV without a source",
            })
        })?;
        let width = match destination {
            Operand::Register(register) => register.width,
            _ => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: instruction.operation,
                    detail: "CMOV destination must be a register",
                }));
            }
        };
        width_bits(width).map_err(|kind| self.fail(kind))?;
        let direct_destination = match destination {
            Operand::Register(register) => self.guest_gpr(register.register, width),
            _ => None,
        };
        let old = match direct_destination {
            Some(register) => register,
            None => self.load_operand_raw(destination, width, instruction)?,
        };
        let new = match self.direct_operand(source, width) {
            Some(register) => register,
            None => self.load_operand_raw(source, width, instruction)?,
        };
        let condition_value = self.condition_boolean(condition)?;
        self.emit(encode::cmp_imm(condition_value, 0, false));
        let result = match direct_destination {
            Some(register) => register,
            None => self.alloc()?,
        };
        self.emit(encode::csel(result, new, old, 1, is_64(width)));
        if direct_destination.is_none() {
            self.store_operand(destination, width, result, instruction)?;
        }
        Ok(())
    }

    fn emit_setcc(
        &mut self,
        instruction: &Instruction,
        condition: Condition,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "SETcc without a destination",
            })
        })?;
        let width = match destination {
            Operand::Register(register) => register.width,
            Operand::Memory(memory) => memory.width,
            Operand::Immediate(_) => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "SETcc immediate destination",
                }));
            }
        };
        if width != Width::Byte {
            return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "SETcc destination is not a byte",
            }));
        }
        let condition_value = self.condition_boolean(condition)?;
        self.emit(encode::cmp_imm(condition_value, 0, false));
        let result = self.alloc()?;
        self.emit(encode::cset(result, 1, false));
        self.store_operand(destination, width, result, instruction)?;
        Ok(())
    }

    fn stack_bytes(
        &self,
        instruction: &Instruction,
        effect: StackEffect,
    ) -> Result<u8, TranslationError> {
        let bytes = match effect {
            StackEffect::Push { bytes }
            | StackEffect::Pop { bytes }
            | StackEffect::Call { bytes }
            | StackEffect::Return { bytes, .. } => bytes,
            _ => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "missing stack effect",
                }));
            }
        };
        if !matches!(bytes, 2 | 8) {
            return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: instruction.operation,
                detail: "only 16-bit and 64-bit stack operations are translated",
            }));
        }
        Ok(bytes)
    }

    fn emit_push(&mut self, instruction: &Instruction) -> Result<(), TranslationError> {
        let bytes = self.stack_bytes(instruction, instruction.stack)?;
        let operand = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "PUSH without a value",
            })
        })?;
        let width = match operand {
            Operand::Register(register) => register.width,
            Operand::Memory(memory) => memory.width,
            Operand::Immediate(immediate) => immediate.width,
        };
        let value = match operand {
            Operand::Immediate(immediate) => {
                let value = if bytes == 8 {
                    sign_extend(immediate.value, immediate.width, Width::Qword)
                        .map_err(|kind| self.fail(kind))?
                } else {
                    immediate.value as u16 as u64
                };
                let scratch = self.alloc()?;
                encode::move_u64(&mut self.code, scratch, value);
                scratch
            }
            Operand::Register(_) => {
                if width.bytes() != bytes {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "PUSH register width does not match stack width",
                    }));
                }
                self.load_operand_raw(operand, width, instruction)?
            }
            Operand::Memory(memory) => {
                if memory.width.bytes() != bytes {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "PUSH memory width does not match stack width",
                    }));
                }
                self.load_memory(memory, instruction.next_address(), false)?
            }
        };
        self.emit(encode::sub_imm(4, 4, u16::from(bytes), true));
        let address = self.alloc()?;
        self.emit(encode::add_reg(address, MEMORY_BASE_REGISTER, 4, true));
        match bytes {
            8 => self.emit(encode::str_x(value, address, 0)),
            2 => self.emit(encode::strh(value, address)),
            _ => unreachable!(),
        }
        Ok(())
    }

    fn emit_pop(&mut self, instruction: &Instruction) -> Result<(), TranslationError> {
        let bytes = self.stack_bytes(instruction, instruction.stack)?;
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "POP without a destination",
            })
        })?;
        let width = match destination {
            Operand::Register(register) => register.width,
            Operand::Memory(memory) => memory.width,
            Operand::Immediate(_) => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "POP immediate destination",
                }));
            }
        };
        if width.bytes() != bytes {
            return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "POP destination width does not match stack width",
            }));
        }
        let address = self.alloc()?;
        self.emit(encode::add_reg(address, MEMORY_BASE_REGISTER, 4, true));
        let value = self.alloc()?;
        match bytes {
            8 => self.emit(encode::ldr_x(value, address, 0)),
            2 => self.emit(encode::ldrh(value, address)),
            _ => unreachable!(),
        }
        self.emit(encode::add_imm(4, 4, u16::from(bytes), true));
        self.store_operand(destination, width, value, instruction)?;
        Ok(())
    }

    fn emit_direct_control(
        &mut self,
        instruction: &Instruction,
        target: u64,
    ) -> Result<BlockEnd, TranslationError> {
        match instruction.operation {
            Operation::Jmp => {
                encode::move_u64(&mut self.code, EXIT_TARGET_REGISTER, target);
                self.emit(encode::movz(EXIT_KIND_REGISTER, 1, 0, false));
                Ok(BlockEnd::Jump { target })
            }
            Operation::Call => {
                let bytes = self.stack_bytes(instruction, instruction.stack)?;
                if bytes != 8 {
                    return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                        operation: Operation::Call,
                        detail: "only 64-bit near calls are translated",
                    }));
                }
                let next = instruction.next_address();
                let return_value = self.alloc()?;
                encode::move_u64(&mut self.code, return_value, next);
                self.emit(encode::sub_imm(4, 4, 8, true));
                let address = self.alloc()?;
                self.emit(encode::add_reg(address, MEMORY_BASE_REGISTER, 4, true));
                self.emit(encode::str_x(return_value, address, 0));
                encode::move_u64(&mut self.code, EXIT_TARGET_REGISTER, target);
                self.emit(encode::movz(EXIT_KIND_REGISTER, 2, 0, false));
                Ok(BlockEnd::Call { target, next })
            }
            _ => Err(self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "direct control instruction is not a jump or call",
            })),
        }
    }

    fn emit_ret(&mut self, instruction: &Instruction) -> Result<BlockEnd, TranslationError> {
        let (bytes, adjust) = match instruction.stack {
            StackEffect::Return { bytes, adjust } => (bytes, adjust),
            _ => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "RET without a return stack effect",
                }));
            }
        };
        if !matches!(bytes, 2 | 8) {
            return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: Operation::Ret,
                detail: "only 16-bit and 64-bit returns are translated",
            }));
        }
        let address = self.alloc()?;
        self.emit(encode::add_reg(address, MEMORY_BASE_REGISTER, 4, true));
        match bytes {
            8 => self.emit(encode::ldr_x(EXIT_TARGET_REGISTER, address, 0)),
            2 => self.emit(encode::ldrh(EXIT_TARGET_REGISTER, address)),
            _ => unreachable!(),
        }
        self.emit(encode::add_imm(4, 4, u16::from(bytes), true));
        if adjust != 0 {
            self.emit(encode::add_imm(4, 4, adjust.min(0x0fff), true));
            if adjust > 0x0fff {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Ret,
                    detail: "return stack adjustment exceeds 4095 bytes",
                }));
            }
        }
        self.emit(encode::movz(EXIT_KIND_REGISTER, 3, 0, false));
        Ok(BlockEnd::Return)
    }

    fn emit_jcc(
        &mut self,
        instruction: &Instruction,
        condition: Condition,
        target: u64,
    ) -> Result<BlockEnd, TranslationError> {
        let condition_value = self.condition_boolean(condition)?;
        let target_register = self.alloc()?;
        encode::move_u64(&mut self.code, target_register, target);
        let next = instruction.next_address();
        let next_register = self.alloc()?;
        encode::move_u64(&mut self.code, next_register, next);
        self.emit(encode::cmp_imm(condition_value, 0, false));
        // csel comes before cset so the exit registers can also have held the constants.
        self.emit(encode::csel(
            EXIT_TARGET_REGISTER,
            target_register,
            next_register,
            1,
            true,
        ));
        self.emit(encode::cset(EXIT_KIND_REGISTER, 1, false));
        Ok(BlockEnd::Conditional { target, next })
    }

    fn vector_index(&self, operand: &Operand, width: Width) -> Result<u8, TranslationError> {
        let Operand::Register(register) = operand else {
            return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: Operation::Simd(SimdOp::Movups),
                detail: "vector destination must be a register",
            }));
        };
        if register.width != width {
            return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "vector register width differs from the operation",
            }));
        }
        match register.register {
            Register::Xmm(index) | Register::Ymm(index) => Ok(index),
            _ => Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: Operation::Simd(SimdOp::Movups),
                detail: "expected an XMM or YMM register",
            })),
        }
    }

    fn vector_host(index: u8) -> u8 {
        if index < 16 {
            VECTOR_REGISTER_BASE + index
        } else {
            index
        }
    }

    fn vector_scratch(used: &[u8]) -> u8 {
        (VECTOR_SCRATCH_BASE..VECTOR_SCRATCH_BASE + 8)
            .find(|candidate| !used.contains(candidate))
            .expect("at most three vector registers are used by one operation")
    }

    fn save_vector_registers(&mut self) {
        if !self.facts.uses_vectors {
            return;
        }
        for guest in 0_u8..8 {
            self.emit(vector::str_q(
                Self::vector_host(guest),
                SP,
                VECTOR_SAVE_OFFSET + u16::from(guest) * 16,
            ));
        }
    }

    fn restore_vector_registers(&mut self) {
        if !self.facts.uses_vectors {
            return;
        }
        for guest in 0_u8..8 {
            self.emit(vector::ldr_q(
                Self::vector_host(guest),
                SP,
                VECTOR_SAVE_OFFSET + u16::from(guest) * 16,
            ));
        }
    }

    fn load_vector_register(&mut self, index: u8, target: u8) {
        let host = Self::vector_host(index);
        let target = Self::vector_host(target);
        if self.loaded_vectors & (1 << index) == 0 {
            self.emit(vector::ldr_q(
                host,
                CONTEXT_REGISTER,
                XMM_OFFSET + u16::from(index) * 16,
            ));
            self.loaded_vectors |= 1 << index;
        }
        if target != host {
            self.emit(vector::mov_vec(target, host));
        }
    }

    fn store_vector_register(&mut self, index: u8, source_guest: u8) {
        self.store_vector_register_from_host(index, Self::vector_host(source_guest));
    }

    fn store_vector_register_from_host(&mut self, index: u8, source: u8) {
        let host = Self::vector_host(index);
        if source != host {
            self.emit(vector::mov_vec(host, source));
        }
        self.loaded_vectors |= 1 << index;
        self.dirty_vectors |= 1 << index;
    }

    fn flush_vector_registers(&mut self) {
        for index in 0_u8..16 {
            if self.dirty_vectors & (1 << index) == 0 {
                continue;
            }
            self.emit(vector::str_q(
                Self::vector_host(index),
                CONTEXT_REGISTER,
                XMM_OFFSET + u16::from(index) * 16,
            ));
        }
        self.dirty_vectors = 0;
    }

    fn clear_vector_high(&mut self, index: u8) {
        // STP's signed 7-bit scaled offset only reaches 504 bytes. YMM_HIGH_OFFSET is 416, so
        // q6..q15 would overflow that immediate. Use a zero vector and an unscaled-range STR.
        self.emit(vector::movi_zero_16b(VECTOR_SCRATCH_BASE + 7));
        self.emit(vector::str_q(
            VECTOR_SCRATCH_BASE + 7,
            CONTEXT_REGISTER,
            YMM_HIGH_OFFSET + u16::from(index) * 16,
        ));
    }

    fn load_vector_high(&mut self, index: u8, target: u8) {
        self.emit(vector::ldr_q(
            Self::vector_host(target),
            CONTEXT_REGISTER,
            YMM_HIGH_OFFSET + u16::from(index) * 16,
        ));
    }

    fn store_vector_high(&mut self, index: u8, source: u8) {
        self.emit(vector::str_q(
            Self::vector_host(source),
            CONTEXT_REGISTER,
            YMM_HIGH_OFFSET + u16::from(index) * 16,
        ));
    }

    fn vector_address(
        &mut self,
        operand: &Operand,
        width: Width,
        next_address: u64,
    ) -> Result<Option<u8>, TranslationError> {
        match operand {
            Operand::Memory(memory) => {
                if memory.width != width {
                    return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                        detail: "vector memory width differs from the operation",
                    }));
                }
                Ok(Some(self.host_address(memory, next_address)?))
            }
            _ => Ok(None),
        }
    }

    fn emit_vector_move_legacy(
        &mut self,
        instruction: &Instruction,
        aligned: bool,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector source",
            })
        })?;
        if aligned
            && (matches!(destination, Operand::Memory(_)) || matches!(source, Operand::Memory(_)))
        {
            return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: Operation::Simd(SimdOp::Movaps),
                detail: "aligned vector memory access has no fault contract",
            }));
        }
        let destination_address =
            self.vector_address(destination, Width::Xmmword, instruction.next_address())?;
        let source_address =
            self.vector_address(source, Width::Xmmword, instruction.next_address())?;
        let scratch = Self::vector_scratch(&[]);
        let source_register = match source_address {
            Some(address) => {
                self.emit(vector::ldr_q(scratch, address, 0));
                scratch
            }
            None => {
                let index = self.vector_index(source, Width::Xmmword)?;
                self.load_vector_register(index, index);
                Self::vector_host(index)
            }
        };
        if let Some(address) = destination_address {
            self.emit(vector::str_q(source_register, address, 0));
        } else {
            let destination_index = self.vector_index(destination, Width::Xmmword)?;
            self.store_vector_register_from_host(destination_index, source_register);
        }
        Ok(())
    }

    fn emit_vector_binary_word(
        &mut self,
        destination: u8,
        source1: u8,
        source2: u8,
        operation: VectorBinary,
    ) {
        let destination = Self::vector_host(destination);
        let source1 = Self::vector_host(source1);
        let source2 = Self::vector_host(source2);
        let word = match operation {
            VectorBinary::AddInt(size) => vector::add_vec(destination, source1, source2, size),
            VectorBinary::SubInt(size) => vector::sub_vec(destination, source1, source2, size),
            VectorBinary::EqInt(size) => vector::cmeq_vec(destination, source1, source2, size),
            VectorBinary::GtInt(size) => {
                vector::cmgt_signed_vec(destination, source1, source2, size)
            }
            VectorBinary::And => vector::and_vec(destination, source1, source2),
            VectorBinary::Or => vector::orr_vec(destination, source1, source2),
            VectorBinary::Xor => vector::eor_vec(destination, source1, source2),
            VectorBinary::Andn => vector::bic_vec(destination, source2, source1),
            VectorBinary::AddFp(size) => vector::fadd_vec(destination, source1, source2, size),
            VectorBinary::SubFp(size) => vector::fsub_vec(destination, source1, source2, size),
            VectorBinary::MulFp(size) => vector::fmul_vec(destination, source1, source2, size),
            VectorBinary::DivFp(size) => vector::fdiv_vec(destination, source1, source2, size),
        };
        self.emit(word);
    }

    fn emit_legacy_binary(
        &mut self,
        instruction: &Instruction,
        operation: VectorBinary,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector source",
            })
        })?;
        let destination_index = self.vector_index(destination, Width::Xmmword)?;
        let source_address =
            self.vector_address(source, Width::Xmmword, instruction.next_address())?;
        let scratch = Self::vector_scratch(&[destination_index]);
        let source_index = match source_address {
            Some(address) => {
                self.emit(vector::ldr_q(scratch, address, 0));
                scratch
            }
            None => {
                let index = self.vector_index(source, Width::Xmmword)?;
                self.load_vector_register(index, index);
                index
            }
        };
        self.load_vector_register(destination_index, destination_index);
        self.emit_vector_binary_word(
            destination_index,
            destination_index,
            source_index,
            operation,
        );
        self.store_vector_register(destination_index, destination_index);
        Ok(())
    }

    fn emit_legacy_fp_scalar(
        &mut self,
        instruction: &Instruction,
        operation: ScalarFloatOperation,
        double: bool,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector source",
            })
        })?;
        if matches!(source, Operand::Memory(_)) {
            return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: Operation::Simd(SimdOp::Addss),
                detail: "scalar floating-point memory operands need a precise lane load",
            }));
        }
        let destination_index = self.vector_index(destination, Width::Xmmword)?;
        let source_index = self.vector_index(source, Width::Xmmword)?;
        self.load_vector_register(destination_index, destination_index);
        self.load_vector_register(source_index, source_index);
        let destination_host = Self::vector_host(destination_index);
        let source_host = Self::vector_host(source_index);
        let word = match operation {
            ScalarFloatOperation::Add => {
                vector::fadd_scalar(destination_host, destination_host, source_host, double)
            }
            ScalarFloatOperation::Sub => {
                vector::fsub_scalar(destination_host, destination_host, source_host, double)
            }
            ScalarFloatOperation::Mul => {
                vector::fmul_scalar(destination_host, destination_host, source_host, double)
            }
            ScalarFloatOperation::Div => {
                vector::fdiv_scalar(destination_host, destination_host, source_host, double)
            }
        };
        self.emit(word);
        self.store_vector_register(destination_index, destination_index);
        Ok(())
    }

    fn emit_legacy_sqrt(
        &mut self,
        instruction: &Instruction,
        double: bool,
        packed: bool,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector source",
            })
        })?;
        if !packed && matches!(source, Operand::Memory(_)) {
            return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: Operation::Simd(SimdOp::Sqrtss),
                detail: "scalar square-root memory operands need a precise lane load",
            }));
        }
        let destination_index = self.vector_index(destination, Width::Xmmword)?;
        let source_address =
            self.vector_address(source, Width::Xmmword, instruction.next_address())?;
        let source_register = match source {
            Operand::Register(_) => Some(self.vector_index(source, Width::Xmmword)?),
            Operand::Memory(_) => None,
            Operand::Immediate(_) => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "vector operation has an immediate source",
                }));
            }
        };
        let scratch = Self::vector_scratch(&[destination_index]);
        let source_index = match source_address {
            Some(address) => {
                self.emit(vector::ldr_q(scratch, address, 0));
                scratch
            }
            None => {
                let index = source_register.expect("register source");
                self.load_vector_register(index, index);
                index
            }
        };
        if packed {
            self.load_vector_register(destination_index, destination_index);
            self.emit(vector::fsqrt_vec(
                Self::vector_host(destination_index),
                Self::vector_host(source_index),
                if double { FpSize::D2 } else { FpSize::S4 },
            ));
            self.store_vector_register(destination_index, destination_index);
        } else {
            self.load_vector_register(destination_index, destination_index);
            self.emit(vector::fsqrt_scalar(
                Self::vector_host(destination_index),
                Self::vector_host(source_index),
                double,
            ));
            self.store_vector_register(destination_index, destination_index);
        }
        Ok(())
    }

    fn emit_legacy_pshufb(&mut self, instruction: &Instruction) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector source",
            })
        })?;
        let destination_index = self.vector_index(destination, Width::Xmmword)?;
        let source_address =
            self.vector_address(source, Width::Xmmword, instruction.next_address())?;
        let source_register = match source {
            Operand::Register(_) => Some(self.vector_index(source, Width::Xmmword)?),
            Operand::Memory(_) => None,
            Operand::Immediate(_) => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "vector operation has an immediate source",
                }));
            }
        };
        let source_scratch = Self::vector_scratch(&[destination_index]);
        let source_index = match source_address {
            Some(address) => {
                self.emit(vector::ldr_q(source_scratch, address, 0));
                source_scratch
            }
            None => {
                let index = source_register.expect("register source");
                self.load_vector_register(index, index);
                index
            }
        };
        let mask = Self::vector_scratch(&[destination_index, source_index]);
        self.load_vector_register(destination_index, destination_index);
        self.emit(vector::tbl1_16b(
            Self::vector_host(destination_index),
            Self::vector_host(destination_index),
            Self::vector_host(source_index),
        ));
        self.emit(vector::cmlt_zero_vec(
            Self::vector_host(mask),
            Self::vector_host(source_index),
            VecSize::B16,
        ));
        self.emit(vector::bic_vec(
            Self::vector_host(destination_index),
            Self::vector_host(destination_index),
            Self::vector_host(mask),
        ));
        self.store_vector_register(destination_index, destination_index);
        Ok(())
    }

    fn emit_pmovmskb(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing mask destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing mask source",
            })
        })?;
        let destination_index = match destination {
            Operand::Register(register) => match register.register {
                Register::Gpr(gpr) => gpr.index(),
                _ => {
                    return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                        operation: Operation::Simd(SimdOp::Pmovmskb),
                        detail: "mask destination must be a GPR",
                    }));
                }
            },
            _ => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Simd(SimdOp::Pmovmskb),
                    detail: "mask destination must be a GPR",
                }));
            }
        };
        if width != Width::Xmmword {
            return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: Operation::Simd(SimdOp::Pmovmskb),
                detail: "legacy PMOVMSKB needs a 128-bit source",
            }));
        }
        let source_index = self.vector_index(source, width)?;
        self.load_vector_register(source_index, VECTOR_SCRATCH_BASE);
        self.emit(vector::cmlt_zero_vec(
            VECTOR_SCRATCH_BASE,
            VECTOR_SCRATCH_BASE,
            VecSize::B16,
        ));
        // PMOVMSKB uses x20 as the accumulator. Mark it as host scratch so the optimised
        // prologue saves the caller's value even when no allocator request claimed it.
        self.scratch.used |= 1 << 20;
        self.emit(encode::movz(20, 0, 0, false));
        for lane in 0_u8..16 {
            self.emit(vector::umov_b(19, VECTOR_SCRATCH_BASE, lane));
            self.emit(encode::ubfx(19, 19, 0, 1, false));
            if lane != 0 {
                self.emit(encode::add_reg_shift(19, XZR, 19, Shift::Lsl, lane, false));
            }
            self.emit(encode::orr_reg(20, 20, 19, false));
        }
        self.emit(encode::mov_reg(destination_index, 20, false));
        Ok(())
    }

    fn emit_zeroupper(&mut self) {
        self.emit(vector::movi_zero_16b(VECTOR_SCRATCH_BASE + 7));
        for index in 0_u8..16 {
            self.emit(vector::str_q(
                VECTOR_SCRATCH_BASE + 7,
                CONTEXT_REGISTER,
                YMM_HIGH_OFFSET + u16::from(index) * 16,
            ));
        }
    }

    fn emit_simd(&mut self, instruction: &Instruction, op: SimdOp) -> Result<(), TranslationError> {
        match op {
            SimdOp::Movups
            | SimdOp::Movupd
            | SimdOp::Movdqu
            | SimdOp::Movaps
            | SimdOp::Movapd
            | SimdOp::Movdqa => {
                let aligned = matches!(op, SimdOp::Movaps | SimdOp::Movapd | SimdOp::Movdqa);
                self.emit_vector_move_legacy(instruction, aligned)
            }
            SimdOp::Addps => self.emit_legacy_binary(instruction, VectorBinary::AddFp(FpSize::S4)),
            SimdOp::Addpd => self.emit_legacy_binary(instruction, VectorBinary::AddFp(FpSize::D2)),
            SimdOp::Subps => self.emit_legacy_binary(instruction, VectorBinary::SubFp(FpSize::S4)),
            SimdOp::Subpd => self.emit_legacy_binary(instruction, VectorBinary::SubFp(FpSize::D2)),
            SimdOp::Mulps => self.emit_legacy_binary(instruction, VectorBinary::MulFp(FpSize::S4)),
            SimdOp::Mulpd => self.emit_legacy_binary(instruction, VectorBinary::MulFp(FpSize::D2)),
            SimdOp::Divps => self.emit_legacy_binary(instruction, VectorBinary::DivFp(FpSize::S4)),
            SimdOp::Divpd => self.emit_legacy_binary(instruction, VectorBinary::DivFp(FpSize::D2)),
            SimdOp::Addss => {
                self.emit_legacy_fp_scalar(instruction, ScalarFloatOperation::Add, false)
            }
            SimdOp::Addsd => {
                self.emit_legacy_fp_scalar(instruction, ScalarFloatOperation::Add, true)
            }
            SimdOp::Subss => {
                self.emit_legacy_fp_scalar(instruction, ScalarFloatOperation::Sub, false)
            }
            SimdOp::Subsd => {
                self.emit_legacy_fp_scalar(instruction, ScalarFloatOperation::Sub, true)
            }
            SimdOp::Mulss => {
                self.emit_legacy_fp_scalar(instruction, ScalarFloatOperation::Mul, false)
            }
            SimdOp::Mulsd => {
                self.emit_legacy_fp_scalar(instruction, ScalarFloatOperation::Mul, true)
            }
            SimdOp::Divss => {
                self.emit_legacy_fp_scalar(instruction, ScalarFloatOperation::Div, false)
            }
            SimdOp::Divsd => {
                self.emit_legacy_fp_scalar(instruction, ScalarFloatOperation::Div, true)
            }
            SimdOp::Sqrtps => self.emit_legacy_sqrt(instruction, false, true),
            SimdOp::Sqrtpd => self.emit_legacy_sqrt(instruction, true, true),
            SimdOp::Sqrtss => self.emit_legacy_sqrt(instruction, false, false),
            SimdOp::Sqrtsd => self.emit_legacy_sqrt(instruction, true, false),
            SimdOp::Xorps | SimdOp::Xorpd | SimdOp::Pxor => {
                self.emit_legacy_binary(instruction, VectorBinary::Xor)
            }
            SimdOp::Andps | SimdOp::Andpd | SimdOp::Pand => {
                self.emit_legacy_binary(instruction, VectorBinary::And)
            }
            SimdOp::Andnps | SimdOp::Andnpd | SimdOp::Pandn => {
                self.emit_legacy_binary(instruction, VectorBinary::Andn)
            }
            SimdOp::Orps | SimdOp::Orpd | SimdOp::Por => {
                self.emit_legacy_binary(instruction, VectorBinary::Or)
            }
            SimdOp::Paddb => {
                self.emit_legacy_binary(instruction, VectorBinary::AddInt(VecSize::B16))
            }
            SimdOp::Paddw => {
                self.emit_legacy_binary(instruction, VectorBinary::AddInt(VecSize::H8))
            }
            SimdOp::Paddd => {
                self.emit_legacy_binary(instruction, VectorBinary::AddInt(VecSize::S4))
            }
            SimdOp::Paddq => {
                self.emit_legacy_binary(instruction, VectorBinary::AddInt(VecSize::D2))
            }
            SimdOp::Psubb => {
                self.emit_legacy_binary(instruction, VectorBinary::SubInt(VecSize::B16))
            }
            SimdOp::Psubw => {
                self.emit_legacy_binary(instruction, VectorBinary::SubInt(VecSize::H8))
            }
            SimdOp::Psubd => {
                self.emit_legacy_binary(instruction, VectorBinary::SubInt(VecSize::S4))
            }
            SimdOp::Psubq => {
                self.emit_legacy_binary(instruction, VectorBinary::SubInt(VecSize::D2))
            }
            SimdOp::Pcmpeqb => {
                self.emit_legacy_binary(instruction, VectorBinary::EqInt(VecSize::B16))
            }
            SimdOp::Pcmpeqw => {
                self.emit_legacy_binary(instruction, VectorBinary::EqInt(VecSize::H8))
            }
            SimdOp::Pcmpeqd => {
                self.emit_legacy_binary(instruction, VectorBinary::EqInt(VecSize::S4))
            }
            SimdOp::Pcmpgtb => {
                self.emit_legacy_binary(instruction, VectorBinary::GtInt(VecSize::B16))
            }
            SimdOp::Pcmpgtw => {
                self.emit_legacy_binary(instruction, VectorBinary::GtInt(VecSize::H8))
            }
            SimdOp::Pcmpgtd => {
                self.emit_legacy_binary(instruction, VectorBinary::GtInt(VecSize::S4))
            }
            SimdOp::Pshufb => self.emit_legacy_pshufb(instruction),
            SimdOp::Pmovmskb => self.emit_pmovmskb(instruction, Width::Xmmword),
            SimdOp::Movss
            | SimdOp::Movsd
            | SimdOp::Movd
            | SimdOp::Movq
            | SimdOp::Pshufd
            | SimdOp::Ucomiss
            | SimdOp::Ucomisd
            | SimdOp::Comiss
            | SimdOp::Comisd => Err(self.fail(TranslationErrorKind::UnsupportedOperation(
                Operation::Simd(op),
            ))),
        }
    }

    fn emit_vex_move(
        &mut self,
        instruction: &Instruction,
        aligned: bool,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector source",
            })
        })?;
        let width = self.vex_width(instruction)?;
        if aligned
            && (matches!(destination, Operand::Memory(_)) || matches!(source, Operand::Memory(_)))
        {
            return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                operation: Operation::Vex(VexOp::Vmovaps),
                detail: "aligned vector memory access has no fault contract",
            }));
        }
        let destination_address =
            self.vector_address(destination, width, instruction.next_address())?;
        let source_address = self.vector_address(source, width, instruction.next_address())?;
        let source_register = match source {
            Operand::Register(_) => Some(self.vector_index(source, width)?),
            Operand::Memory(_) => None,
            Operand::Immediate(_) => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "vector move has an immediate source",
                }));
            }
        };
        let scratch = Self::vector_scratch(&[]);
        let low_source = match source_address {
            Some(address) => {
                self.emit(vector::ldr_q(scratch, address, 0));
                scratch
            }
            None => {
                let index = source_register.expect("register source");
                self.load_vector_register(index, index);
                Self::vector_host(index)
            }
        };
        if let Some(address) = destination_address {
            self.emit(vector::str_q(low_source, address, 0));
            if width == Width::Ymmword {
                let target = Self::vector_scratch(&[low_source]);
                if let Some(source_index) = source_register {
                    self.load_vector_high(source_index, target);
                } else if let Some(source_address) = source_address {
                    self.emit(vector::ldr_q(target, source_address, 16));
                }
                self.emit(vector::str_q(target, address, 16));
            }
        } else {
            let destination_index = self.vector_index(destination, width)?;
            self.store_vector_register_from_host(destination_index, low_source);
            if width == Width::Ymmword {
                let target = Self::vector_scratch(&[destination_index, low_source]);
                if let Some(source_index) = source_register {
                    self.load_vector_high(source_index, target);
                } else if let Some(source_address) = source_address {
                    self.emit(vector::ldr_q(target, source_address, 16));
                }
                self.store_vector_high(destination_index, target);
            } else {
                self.clear_vector_high(destination_index);
            }
        }
        Ok(())
    }

    fn emit_vex_binary(
        &mut self,
        instruction: &Instruction,
        width: Width,
        operation: VectorBinary,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source1 = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing first vector source",
            })
        })?;
        let source2 = instruction.operands.get(2).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing second vector source",
            })
        })?;
        let destination_index = self.vector_index(destination, width)?;
        let source1_index = self.vector_index(source1, width)?;
        let source2_address = self.vector_address(source2, width, instruction.next_address())?;
        let source2_register = match source2 {
            Operand::Register(_) => Some(self.vector_index(source2, width)?),
            Operand::Memory(_) => None,
            Operand::Immediate(_) => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "vector operation has an immediate source",
                }));
            }
        };
        let source2_scratch = Self::vector_scratch(&[destination_index, source1_index]);
        let source2_index = match source2_address {
            Some(address) => {
                self.emit(vector::ldr_q(source2_scratch, address, 0));
                source2_scratch
            }
            None => {
                let index = source2_register.expect("register source");
                self.load_vector_register(index, index);
                index
            }
        };
        self.load_vector_register(source1_index, source1_index);
        self.emit_vector_binary_word(destination_index, source1_index, source2_index, operation);
        self.store_vector_register(destination_index, destination_index);
        if width == Width::Ymmword {
            self.load_vector_high(source1_index, VECTOR_SCRATCH_BASE);
            if let Some(address) = source2_address {
                self.emit(vector::ldr_q(VECTOR_SCRATCH_BASE + 1, address, 16));
            } else {
                self.load_vector_high(
                    source2_register.expect("register source"),
                    VECTOR_SCRATCH_BASE + 1,
                );
            }
            self.emit_vector_binary_word(
                VECTOR_SCRATCH_BASE + 2,
                VECTOR_SCRATCH_BASE,
                VECTOR_SCRATCH_BASE + 1,
                operation,
            );
            self.store_vector_high(destination_index, VECTOR_SCRATCH_BASE + 2);
        } else {
            self.clear_vector_high(destination_index);
        }
        Ok(())
    }

    fn emit_vex_sqrt(
        &mut self,
        instruction: &Instruction,
        width: Width,
        double: bool,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector source",
            })
        })?;
        let destination_index = self.vector_index(destination, width)?;
        let source_address = self.vector_address(source, width, instruction.next_address())?;
        let source_register = match source {
            Operand::Register(_) => Some(self.vector_index(source, width)?),
            Operand::Memory(_) => None,
            Operand::Immediate(_) => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "vector operation has an immediate source",
                }));
            }
        };
        let source_scratch = Self::vector_scratch(&[destination_index]);
        let source_index = match source_address {
            Some(address) => {
                self.emit(vector::ldr_q(source_scratch, address, 0));
                source_scratch
            }
            None => {
                let index = source_register.expect("register source");
                self.load_vector_register(index, index);
                index
            }
        };
        self.emit(vector::fsqrt_vec(
            Self::vector_host(destination_index),
            Self::vector_host(source_index),
            if double { FpSize::D2 } else { FpSize::S4 },
        ));
        self.store_vector_register(destination_index, destination_index);
        if width == Width::Ymmword {
            if let Some(address) = source_address {
                self.emit(vector::ldr_q(VECTOR_SCRATCH_BASE, address, 16));
            } else {
                self.load_vector_high(
                    source_register.expect("register source"),
                    VECTOR_SCRATCH_BASE,
                );
            }
            self.emit(vector::fsqrt_vec(
                VECTOR_SCRATCH_BASE + 1,
                VECTOR_SCRATCH_BASE,
                if double { FpSize::D2 } else { FpSize::S4 },
            ));
            self.store_vector_high(destination_index, VECTOR_SCRATCH_BASE + 1);
        } else {
            self.clear_vector_high(destination_index);
        }
        Ok(())
    }

    fn emit_vex_pshufb(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector destination",
            })
        })?;
        let source1 = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector table",
            })
        })?;
        let source2 = instruction.operands.get(2).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing vector indices",
            })
        })?;
        let destination_index = self.vector_index(destination, width)?;
        let source1_index = self.vector_index(source1, width)?;
        let source2_address = self.vector_address(source2, width, instruction.next_address())?;
        let source2_register = match source2 {
            Operand::Register(_) => Some(self.vector_index(source2, width)?),
            Operand::Memory(_) => None,
            Operand::Immediate(_) => {
                return Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "vector operation has an immediate source",
                }));
            }
        };
        let source2_scratch = Self::vector_scratch(&[destination_index, source1_index]);
        let source2_index = match source2_address {
            Some(address) => {
                self.emit(vector::ldr_q(source2_scratch, address, 0));
                source2_scratch
            }
            None => {
                let index = source2_register.expect("register source");
                self.load_vector_register(index, index);
                index
            }
        };
        let mask = Self::vector_scratch(&[destination_index, source1_index, source2_index]);
        self.load_vector_register(source1_index, source1_index);
        self.emit(vector::tbl1_16b(
            Self::vector_host(destination_index),
            Self::vector_host(source1_index),
            Self::vector_host(source2_index),
        ));
        self.emit(vector::cmlt_zero_vec(
            Self::vector_host(mask),
            Self::vector_host(source2_index),
            VecSize::B16,
        ));
        self.emit(vector::bic_vec(
            Self::vector_host(destination_index),
            Self::vector_host(destination_index),
            Self::vector_host(mask),
        ));
        self.store_vector_register(destination_index, destination_index);
        if width == Width::Ymmword {
            self.load_vector_high(source1_index, VECTOR_SCRATCH_BASE);
            if let Some(address) = source2_address {
                self.emit(vector::ldr_q(VECTOR_SCRATCH_BASE + 1, address, 16));
            } else {
                self.load_vector_high(
                    source2_register.expect("register source"),
                    VECTOR_SCRATCH_BASE + 1,
                );
            }
            self.emit(vector::tbl1_16b(
                VECTOR_SCRATCH_BASE + 2,
                VECTOR_SCRATCH_BASE,
                VECTOR_SCRATCH_BASE + 1,
            ));
            self.emit(vector::cmlt_zero_vec(
                VECTOR_SCRATCH_BASE + 3,
                VECTOR_SCRATCH_BASE + 1,
                VecSize::B16,
            ));
            self.emit(vector::bic_vec(
                VECTOR_SCRATCH_BASE + 2,
                VECTOR_SCRATCH_BASE + 2,
                VECTOR_SCRATCH_BASE + 3,
            ));
            self.store_vector_high(destination_index, VECTOR_SCRATCH_BASE + 2);
        } else {
            self.clear_vector_high(destination_index);
        }
        Ok(())
    }

    fn emit_vex_pmovmskb(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), TranslationError> {
        let destination = instruction.operands.get(0).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing mask destination",
            })
        })?;
        let source = instruction.operands.get(1).ok_or_else(|| {
            self.fail(TranslationErrorKind::MalformedInstruction {
                detail: "missing mask source",
            })
        })?;
        let destination_index = match destination {
            Operand::Register(register) => match register.register {
                Register::Gpr(gpr) => gpr.index(),
                _ => {
                    return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                        operation: Operation::Vex(VexOp::Vpmovmskb),
                        detail: "mask destination must be a GPR",
                    }));
                }
            },
            _ => {
                return Err(self.fail(TranslationErrorKind::UnsupportedOperand {
                    operation: Operation::Vex(VexOp::Vpmovmskb),
                    detail: "mask destination must be a GPR",
                }));
            }
        };
        let source_index = self.vector_index(source, width)?;
        self.load_vector_register(source_index, VECTOR_SCRATCH_BASE);
        self.emit(vector::cmlt_zero_vec(
            VECTOR_SCRATCH_BASE,
            VECTOR_SCRATCH_BASE,
            VecSize::B16,
        ));
        if width == Width::Ymmword {
            self.load_vector_high(source_index, VECTOR_SCRATCH_BASE + 1);
            self.emit(vector::cmlt_zero_vec(
                VECTOR_SCRATCH_BASE + 1,
                VECTOR_SCRATCH_BASE + 1,
                VecSize::B16,
            ));
        }
        // PMOVMSKB uses x20 as the accumulator. Mark it as host scratch so the optimised
        // prologue saves the caller's value even when no allocator request claimed it.
        self.scratch.used |= 1 << 20;
        self.emit(encode::movz(20, 0, 0, false));
        for lane in 0_u8..16 {
            self.emit(vector::umov_b(19, VECTOR_SCRATCH_BASE, lane));
            self.emit(encode::ubfx(19, 19, 0, 1, false));
            if lane != 0 {
                self.emit(encode::add_reg_shift(19, XZR, 19, Shift::Lsl, lane, false));
            }
            self.emit(encode::orr_reg(20, 20, 19, false));
        }
        if width == Width::Ymmword {
            for lane in 0_u8..16 {
                self.emit(vector::umov_b(19, VECTOR_SCRATCH_BASE + 1, lane));
                self.emit(encode::ubfx(19, 19, 0, 1, false));
                self.emit(encode::add_reg_shift(
                    19,
                    XZR,
                    19,
                    Shift::Lsl,
                    lane + 16,
                    false,
                ));
                self.emit(encode::orr_reg(20, 20, 19, false));
            }
        }
        self.emit(encode::mov_reg(destination_index, 20, false));
        Ok(())
    }

    fn vex_width(&self, instruction: &Instruction) -> Result<Width, TranslationError> {
        for index in 0..instruction.operands.len() {
            match instruction.operands.get(index) {
                Some(Operand::Register(register))
                    if matches!(register.width, Width::Xmmword | Width::Ymmword) =>
                {
                    return Ok(register.width);
                }
                Some(Operand::Memory(memory))
                    if matches!(memory.width, Width::Xmmword | Width::Ymmword) =>
                {
                    return Ok(memory.width);
                }
                _ => {}
            }
        }
        Err(self.fail(TranslationErrorKind::MalformedInstruction {
            detail: "VEX instruction has no vector-width operand",
        }))
    }

    fn emit_vex(&mut self, instruction: &Instruction, op: VexOp) -> Result<(), TranslationError> {
        let width = if op == VexOp::Vzeroupper {
            Width::Xmmword
        } else {
            self.vex_width(instruction)?
        };
        match op {
            VexOp::Vmovups
            | VexOp::Vmovupd
            | VexOp::Vmovdqu
            | VexOp::Vmovaps
            | VexOp::Vmovapd
            | VexOp::Vmovdqa => {
                let aligned = matches!(op, VexOp::Vmovaps | VexOp::Vmovapd | VexOp::Vmovdqa);
                self.emit_vex_move(instruction, aligned)
            }
            VexOp::Vaddps => {
                self.emit_vex_binary(instruction, width, VectorBinary::AddFp(FpSize::S4))
            }
            VexOp::Vaddpd => {
                self.emit_vex_binary(instruction, width, VectorBinary::AddFp(FpSize::D2))
            }
            VexOp::Vsubps => {
                self.emit_vex_binary(instruction, width, VectorBinary::SubFp(FpSize::S4))
            }
            VexOp::Vsubpd => {
                self.emit_vex_binary(instruction, width, VectorBinary::SubFp(FpSize::D2))
            }
            VexOp::Vmulps => {
                self.emit_vex_binary(instruction, width, VectorBinary::MulFp(FpSize::S4))
            }
            VexOp::Vmulpd => {
                self.emit_vex_binary(instruction, width, VectorBinary::MulFp(FpSize::D2))
            }
            VexOp::Vdivps => {
                self.emit_vex_binary(instruction, width, VectorBinary::DivFp(FpSize::S4))
            }
            VexOp::Vdivpd => {
                self.emit_vex_binary(instruction, width, VectorBinary::DivFp(FpSize::D2))
            }
            VexOp::Vxorps | VexOp::Vxorpd | VexOp::Vpxor => {
                self.emit_vex_binary(instruction, width, VectorBinary::Xor)
            }
            VexOp::Vandps | VexOp::Vandpd | VexOp::Vpand => {
                self.emit_vex_binary(instruction, width, VectorBinary::And)
            }
            VexOp::Vandnps | VexOp::Vandnpd | VexOp::Vpandn => {
                self.emit_vex_binary(instruction, width, VectorBinary::Andn)
            }
            VexOp::Vorps | VexOp::Vorpd | VexOp::Vpor => {
                self.emit_vex_binary(instruction, width, VectorBinary::Or)
            }
            VexOp::Vpaddb => {
                self.emit_vex_binary(instruction, width, VectorBinary::AddInt(VecSize::B16))
            }
            VexOp::Vpaddw => {
                self.emit_vex_binary(instruction, width, VectorBinary::AddInt(VecSize::H8))
            }
            VexOp::Vpaddd => {
                self.emit_vex_binary(instruction, width, VectorBinary::AddInt(VecSize::S4))
            }
            VexOp::Vpaddq => {
                self.emit_vex_binary(instruction, width, VectorBinary::AddInt(VecSize::D2))
            }
            VexOp::Vpsubb => {
                self.emit_vex_binary(instruction, width, VectorBinary::SubInt(VecSize::B16))
            }
            VexOp::Vpsubw => {
                self.emit_vex_binary(instruction, width, VectorBinary::SubInt(VecSize::H8))
            }
            VexOp::Vpsubd => {
                self.emit_vex_binary(instruction, width, VectorBinary::SubInt(VecSize::S4))
            }
            VexOp::Vpsubq => {
                self.emit_vex_binary(instruction, width, VectorBinary::SubInt(VecSize::D2))
            }
            VexOp::Vpcmpeqb => {
                self.emit_vex_binary(instruction, width, VectorBinary::EqInt(VecSize::B16))
            }
            VexOp::Vpcmpeqw => {
                self.emit_vex_binary(instruction, width, VectorBinary::EqInt(VecSize::H8))
            }
            VexOp::Vpcmpeqd => {
                self.emit_vex_binary(instruction, width, VectorBinary::EqInt(VecSize::S4))
            }
            VexOp::Vpcmpgtb => {
                self.emit_vex_binary(instruction, width, VectorBinary::GtInt(VecSize::B16))
            }
            VexOp::Vpcmpgtw => {
                self.emit_vex_binary(instruction, width, VectorBinary::GtInt(VecSize::H8))
            }
            VexOp::Vpcmpgtd => {
                self.emit_vex_binary(instruction, width, VectorBinary::GtInt(VecSize::S4))
            }
            VexOp::Vsqrtps => self.emit_vex_sqrt(instruction, width, false),
            VexOp::Vsqrtpd => self.emit_vex_sqrt(instruction, width, true),
            VexOp::Vpshufb => self.emit_vex_pshufb(instruction, width),
            VexOp::Vpmovmskb => self.emit_vex_pmovmskb(instruction, width),
            VexOp::Vzeroupper => {
                self.emit_zeroupper();
                Ok(())
            }
            VexOp::Vmovss
            | VexOp::Vmovsd
            | VexOp::Vaddss
            | VexOp::Vaddsd
            | VexOp::Vsubss
            | VexOp::Vsubsd
            | VexOp::Vmulss
            | VexOp::Vmulsd
            | VexOp::Vdivss
            | VexOp::Vdivsd
            | VexOp::Vsqrtss
            | VexOp::Vsqrtsd
            | VexOp::Vpshufd => Err(self.fail(TranslationErrorKind::UnsupportedOperation(
                Operation::Vex(op),
            ))),
        }
    }

    fn emit_instruction(
        &mut self,
        instruction: &Instruction,
        materialize_flags: bool,
    ) -> Result<Option<BlockEnd>, TranslationError> {
        self.start_instruction(instruction, materialize_flags);
        if instruction.encoding.lock {
            return Err(self.fail(TranslationErrorKind::LockedMemory));
        }
        if instruction.encoding.segment.is_some() {
            return Err(self.fail(TranslationErrorKind::UnsupportedAddressing {
                detail: "segment override",
            }));
        }
        match instruction.operation {
            Operation::Nop => Ok(None),
            Operation::Pause => {
                self.emit(encode::nop());
                Ok(None)
            }
            Operation::Mov => {
                self.emit_mov(instruction)?;
                Ok(None)
            }
            Operation::Movzx => {
                self.emit_movx(instruction, false)?;
                Ok(None)
            }
            Operation::Movsx => {
                self.emit_movx(instruction, true)?;
                Ok(None)
            }
            Operation::Lea => {
                self.emit_lea(instruction)?;
                Ok(None)
            }
            Operation::Add
            | Operation::Sub
            | Operation::And
            | Operation::Or
            | Operation::Xor
            | Operation::Cmp
            | Operation::Test => {
                self.emit_alu(instruction, instruction.operation)?;
                Ok(None)
            }
            Operation::Inc => {
                self.emit_inc_dec(instruction, true)?;
                Ok(None)
            }
            Operation::Dec => {
                self.emit_inc_dec(instruction, false)?;
                Ok(None)
            }
            Operation::Neg => {
                self.emit_neg(instruction)?;
                Ok(None)
            }
            Operation::Bswap => {
                self.emit_bswap(instruction)?;
                Ok(None)
            }
            Operation::Not => {
                self.emit_not(instruction)?;
                Ok(None)
            }
            Operation::Push => {
                self.emit_push(instruction)?;
                Ok(None)
            }
            Operation::Pop => {
                self.emit_pop(instruction)?;
                Ok(None)
            }
            Operation::Jmp => match instruction.control {
                ControlFlow::Jump { target, .. } => {
                    Ok(Some(self.emit_direct_control(instruction, target)?))
                }
                ControlFlow::IndirectJump => {
                    Err(self.fail(TranslationErrorKind::UnsupportedOperation(Operation::Jmp)))
                }
                _ => Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "JMP has no direct target",
                })),
            },
            Operation::Jcc(condition) => match instruction.control {
                ControlFlow::ConditionalJump { target, .. } => {
                    Ok(Some(self.emit_jcc(instruction, condition, target)?))
                }
                _ => Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "Jcc has no conditional target",
                })),
            },
            Operation::Call => match instruction.control {
                ControlFlow::Call { target, .. } => {
                    Ok(Some(self.emit_direct_control(instruction, target)?))
                }
                ControlFlow::IndirectCall => {
                    Err(self.fail(TranslationErrorKind::UnsupportedOperation(Operation::Call)))
                }
                _ => Err(self.fail(TranslationErrorKind::MalformedInstruction {
                    detail: "CALL has no direct target",
                })),
            },
            Operation::Ret => Ok(Some(self.emit_ret(instruction)?)),
            Operation::Cmov(condition) => {
                self.emit_cmov(instruction, condition)?;
                Ok(None)
            }
            Operation::Setcc(condition) => {
                self.emit_setcc(instruction, condition)?;
                Ok(None)
            }
            Operation::Simd(op) => {
                self.emit_simd(instruction, op)?;
                Ok(None)
            }
            Operation::Vex(op) => {
                self.emit_vex(instruction, op)?;
                Ok(None)
            }
            other => Err(self.fail(TranslationErrorKind::UnsupportedOperation(other))),
        }
    }
}

/// True when this instruction's arithmetic flags can be read before a later instruction
/// overwrites every arithmetic flag. A block exit is always an observer, so the final flag writer
/// is always materialized. Partial writers such as INC/DEC are treated conservatively.
fn flags_are_live(instructions: &[Instruction], index: usize) -> bool {
    if instructions[index].flags.written.is_empty() {
        return false;
    }
    for next in &instructions[index + 1..] {
        if !next.flags.read.is_empty() {
            return true;
        }
        if next.flags.written.contains(FlagSet::ARITHMETIC) {
            return false;
        }
    }
    true
}

fn check_contiguous(instructions: &[Instruction]) -> Result<(), TranslationError> {
    if instructions.is_empty() {
        return Err(TranslationError::new(
            0,
            0,
            TranslationErrorKind::MalformedInstruction {
                detail: "empty instruction block",
            },
        ));
    }
    for pair in instructions.windows(2) {
        if pair[1].address != pair[0].next_address() {
            return Err(TranslationError::new(
                pair[1].address,
                pair[1].encoding.opcode,
                TranslationErrorKind::MalformedInstruction {
                    detail: "instruction block is not contiguous",
                },
            ));
        }
    }
    Ok(())
}

/// Translate one contiguous decoded basic block with the original Part 3 code shape.
///
/// Translation stops at the first instruction whose control flow ends a block. A trailing
/// sequential instruction produces a `Next` exit; a conditional branch produces a `Jump` or
/// `Next` exit selected at runtime. This entry point keeps the pre-Part 6 fixed prologue and
/// epilogue; use [`translate_with_options`] for the optimised shape.
pub fn translate(instructions: &[Instruction]) -> Result<TranslatedBlock, TranslationError> {
    translate_with_options(
        instructions,
        OptimizationOptions {
            level: OptimizationLevel::None,
        },
    )
}

/// Translate one contiguous decoded basic block with explicit optimisation options.
///
/// The original decoded instruction positions and block byte count are preserved. Optimisation
/// may skip an instruction or replace it with an equivalent folded instruction, but it never
/// changes `instruction_count` or `guest_bytes`.
pub fn translate_with_options(
    instructions: &[Instruction],
    options: OptimizationOptions,
) -> Result<TranslatedBlock, TranslationError> {
    check_contiguous(instructions)?;
    let first = instructions[0];
    let facts = analyze_block(instructions, options.level);
    let optimized = options.level != OptimizationLevel::None;
    let mut emitter = Emitter::new(
        first.address,
        first.encoding.opcode,
        facts.clone(),
        optimized,
    );
    emitter.emit_prologue();

    let mut count = 0_usize;
    let mut end = None;
    for (index, instruction) in instructions.iter().enumerate() {
        if facts.skip[index] {
            count += 1;
            continue;
        }
        let effective = facts.replacements[index].as_ref().unwrap_or(instruction);
        let materialize_flags = if optimized {
            facts.materialize_flags[index]
        } else {
            flags_are_live(instructions, index)
        };
        let instruction_end = emitter.emit_instruction(effective, materialize_flags)?;
        count += 1;
        if let Some(instruction_end) = instruction_end {
            end = Some(instruction_end);
            break;
        }
    }
    let next = instructions
        .get(count - 1)
        .map(Instruction::next_address)
        .unwrap_or(first.address);
    if end.is_none() {
        emitter.emit_fallthrough(next);
    }
    if optimized {
        // The epilogue follows the last exit setup directly. A branch over zero body words is
        // pure overhead, so the optimised path removes the always-taken placeholder jump.
        emitter.emit_epilogue();
        let mut code = emitter.build_optimized_prologue();
        code.append(&mut emitter.code);
        emitter.code = code;
    } else {
        let branch = emitter.emit_branch_placeholder();
        let epilogue = emitter.code.len();
        emitter.emit_epilogue();
        emitter.patch_branch(branch, epilogue)?;
    }

    let end = end.unwrap_or(BlockEnd::Fallthrough { next });
    Ok(TranslatedBlock {
        code: emitter.code,
        instruction_count: count,
        guest_bytes: next.wrapping_sub(first.address) as usize,
        end,
    })
}

/// Decode a byte window and translate its first basic block with the original code shape.
pub fn translate_block(
    bytes: &[u8],
    address: u64,
) -> Result<TranslatedBlock, BlockTranslationError> {
    translate_block_with_options(
        bytes,
        address,
        OptimizationOptions {
            level: OptimizationLevel::None,
        },
    )
}

/// Decode a byte window and translate its first basic block with explicit options.
///
/// The window may contain more than one block; the extra bytes are ignored after the first block
/// ends. Decode failures are returned as [`BlockTranslationError::Decode`] so callers can tell a
/// bad guest instruction from an unsupported translation.
pub fn translate_block_with_options(
    bytes: &[u8],
    address: u64,
    options: OptimizationOptions,
) -> Result<TranslatedBlock, BlockTranslationError> {
    let mut instructions = Vec::new();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let instruction = decode_one(&bytes[offset..], address.wrapping_add(offset as u64))?;
        offset += usize::from(instruction.length);
        let ends = instruction.control.ends_block();
        instructions.push(instruction);
        if ends {
            break;
        }
    }
    Ok(translate_with_options(&instructions, options)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_facts() -> BlockFacts {
        BlockFacts {
            read_gprs: 0,
            written_gprs: 0,
            flags_read: FlagSet::EMPTY,
            flags_written: FlagSet::EMPTY,
            uses_memory: false,
            uses_vectors: false,
            skip: Vec::new(),
            replacements: Vec::new(),
            materialize_flags: Vec::new(),
        }
    }

    #[test]
    fn allocated_x30_is_saved_and_restored() {
        let mut emitter = Emitter::new(0x1000, 0x90, empty_facts(), true);
        for _ in 0..SCRATCH_REGISTERS.len() {
            emitter.alloc().expect("scratch allocation");
        }
        assert!(emitter.alloc().is_err(), "scratch set is exhausted");
        assert_ne!(emitter.saved_registers() & (1 << 30), 0);

        let prologue = emitter.build_optimized_prologue();
        assert!(prologue.contains(&encode::str_x(30, SP, 88)));

        emitter.emit_epilogue();
        assert!(emitter.code.contains(&encode::ldr_x(30, SP, 88)));
    }
}
