//! Conservative block analysis and peepholes for the x86-64 to ARM64 backend.
//!
//! This module does not emit ARM64 code. It gives the emitter a bounded description of each
//! decoded block: which guest registers and flags are read or written, whether the block touches
//! guest memory, and which instructions can be skipped or rewritten without changing x86-64
//! architectural state. The emitter keeps the original block length and byte count; a skipped
//! instruction is still present in the decoded plan.
//!
//! The rules here are deliberately local. Memory operations are never removed, partial-width
//! writes are never treated as full writes, and an unknown operation makes the analysis
//! conservative instead of guessing.

use crate::x86::{
    FlagEffects, FlagSet, Gpr, HighByte, Immediate, Instruction, MemoryOperand, Operand, Operation,
    Register, SimdOp, Width,
};

/// Selects the emitter's transformation level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OptimizationLevel {
    /// Preserve the original Part 3 block shape exactly.
    None,
    /// Enable safe local peepholes and liveness metadata.
    #[default]
    Basic,
}

/// Options for one translation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OptimizationOptions {
    pub level: OptimizationLevel,
}

/// Facts consumed by the ARM64 emitter and by optimization tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockFacts {
    /// Guest GPRs read by the block, including implicit RSP reads.
    pub read_gprs: u16,
    /// Guest GPRs written by the block, including implicit RSP writes.
    pub written_gprs: u16,
    /// Flags read by any instruction, including conditions.
    pub flags_read: FlagSet,
    /// Flags written or made undefined by any instruction.
    pub flags_written: FlagSet,
    /// True when any instruction reads or writes guest memory, including the guest stack.
    pub uses_memory: bool,
    /// True when the block touches XMM/YMM/MXCSR state. The emitter then saves the low vector
    /// registers in the generated prologue and writes them back in the epilogue.
    pub uses_vectors: bool,
    /// True when the original instruction can be omitted by the optimized emitter.
    pub skip: Vec<bool>,
    /// Replacement instruction for an instruction whose computation was folded.
    pub replacements: Vec<Option<Instruction>>,
    /// Whether the emitter must materialize flags for this instruction.
    pub materialize_flags: Vec<bool>,
}

fn gpr_bit(gpr: Gpr) -> u16 {
    1u16 << gpr.index()
}

fn high_byte_parent(high: HighByte) -> Gpr {
    match high {
        HighByte::Ah => Gpr::Rax,
        HighByte::Ch => Gpr::Rcx,
        HighByte::Dh => Gpr::Rdx,
        HighByte::Bh => Gpr::Rbx,
    }
}

fn all_gprs() -> u16 {
    u16::MAX
}

fn all_flags() -> FlagSet {
    FlagSet::CF
        .union(FlagSet::PF)
        .union(FlagSet::AF)
        .union(FlagSet::ZF)
        .union(FlagSet::SF)
        .union(FlagSet::OF)
        .union(FlagSet::IF)
        .union(FlagSet::DF)
}

#[derive(Clone, Copy)]
struct FactBuilder {
    read_gprs: u16,
    written_gprs: u16,
    flags_read: FlagSet,
    flags_written: FlagSet,
    uses_memory: bool,
    uses_vectors: bool,
}

impl FactBuilder {
    fn new() -> Self {
        Self {
            read_gprs: 0,
            written_gprs: 0,
            flags_read: FlagSet::EMPTY,
            flags_written: FlagSet::EMPTY,
            uses_memory: false,
            uses_vectors: false,
        }
    }

    fn read_gpr(&mut self, gpr: Gpr) {
        self.read_gprs |= gpr_bit(gpr);
    }

    fn write_gpr(&mut self, gpr: Gpr) {
        self.written_gprs |= gpr_bit(gpr);
    }

    fn read_register(&mut self, register: Register) {
        match register {
            Register::Gpr(gpr) => self.read_gpr(gpr),
            Register::HighByte(high) => self.read_gpr(high_byte_parent(high)),
            Register::Xmm(_) | Register::Ymm(_) => {
                self.uses_vectors = true;
            }
            Register::Segment(_) => {
                self.conservative();
            }
        }
    }

    fn write_register(&mut self, register: Register) {
        match register {
            Register::Gpr(gpr) => self.write_gpr(gpr),
            Register::HighByte(high) => self.write_gpr(high_byte_parent(high)),
            Register::Xmm(_) | Register::Ymm(_) => {
                self.uses_vectors = true;
            }
            Register::Segment(_) => {
                self.conservative();
            }
        }
    }

    fn read_address(&mut self, memory: &MemoryOperand) {
        if let Some(base) = memory.base {
            self.read_gpr(base);
        }
        if let Some(index) = memory.index {
            self.read_gpr(index);
        }
    }

    fn read_operand(&mut self, operand: Operand) {
        match operand {
            Operand::Register(register) => self.read_register(register.register),
            Operand::Immediate(_) => {}
            Operand::Memory(memory) => {
                self.read_address(&memory);
                self.uses_memory = true;
            }
        }
    }

    fn write_operand(&mut self, operand: Operand) {
        match operand {
            Operand::Register(register) => {
                self.write_register(register.register);
                // The emitter preserves the untouched upper bits of byte and word destinations
                // with BFI, so those writes need the old guest value. High-byte writes always
                // read their parent register. Dword and qword writes replace the full value.
                if matches!(register.width, Width::Byte | Width::Word)
                    || matches!(register.register, Register::HighByte(_))
                {
                    self.read_register(register.register);
                }
            }
            Operand::Immediate(_) => {}
            Operand::Memory(memory) => {
                self.read_address(&memory);
                self.uses_memory = true;
            }
        }
    }

    /// LEA forms an address from a memory operand but does not read or write guest memory.
    fn read_lea_address(&mut self, operand: Operand) {
        match operand {
            Operand::Memory(memory) => self.read_address(&memory),
            Operand::Register(register) => self.read_register(register.register),
            Operand::Immediate(_) => {}
        }
    }

    fn read_flags(&mut self) {
        self.flags_read = all_flags();
    }

    fn write_flags(&mut self) {
        self.flags_written = all_flags();
    }

    fn conservative(&mut self) {
        self.read_gprs = all_gprs();
        self.written_gprs = all_gprs();
        self.read_flags();
        self.write_flags();
        self.uses_memory = true;
        self.uses_vectors = true;
    }

    fn finish(self) -> (u16, u16, FlagSet, FlagSet, bool, bool) {
        (
            self.read_gprs,
            self.written_gprs,
            self.flags_read,
            self.flags_written,
            self.uses_memory,
            self.uses_vectors,
        )
    }
}

/// True when a MOV writes the same architectural register with the same width and has no effect.
///
/// A dword self-move is not redundant: x86-64 zero-extends the upper 32 bits. A byte or word
/// self-move leaves the upper bits unchanged and is redundant.
/// True when a legacy 128-bit vector move copies a register to itself. Legacy moves leave the
/// upper YMM state unchanged, so the whole instruction is a no-op. VEX.128 moves are excluded
/// because they clear the upper YMM state, which is architecturally visible.
pub fn is_redundant_vector_move(instruction: &Instruction) -> bool {
    if instruction.encoding.lock || instruction.encoding.segment.is_some() {
        return false;
    }
    let Operation::Simd(op) = instruction.operation else {
        return false;
    };
    if !matches!(
        op,
        SimdOp::Movups
            | SimdOp::Movupd
            | SimdOp::Movdqu
            | SimdOp::Movaps
            | SimdOp::Movapd
            | SimdOp::Movdqa
    ) {
        return false;
    }
    let (Some(Operand::Register(destination)), Some(Operand::Register(source))) =
        (instruction.operands.get(0), instruction.operands.get(1))
    else {
        return false;
    };
    destination.width == Width::Xmmword
        && source.width == Width::Xmmword
        && destination.register == source.register
}

pub fn is_redundant_move(instruction: &Instruction) -> bool {
    if instruction.operation != Operation::Mov
        || instruction.encoding.lock
        || instruction.encoding.segment.is_some()
    {
        return false;
    }
    let Some(Operand::Register(destination)) = instruction.operands.get(0) else {
        return false;
    };
    let Some(Operand::Register(source)) = instruction.operands.get(1) else {
        return false;
    };
    if destination.register != source.register || destination.width != source.width {
        return false;
    }
    match destination.register {
        Register::Gpr(_) => matches!(destination.width, Width::Byte | Width::Word | Width::Qword),
        Register::HighByte(_) => destination.width == Width::Byte,
        Register::Xmm(_) | Register::Ymm(_) | Register::Segment(_) => false,
    }
}

/// Existing Part 3 flag-liveness rule, kept here so the optimiser and emitter agree.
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

fn is_full_gpr(operand: Operand) -> Option<Gpr> {
    match operand {
        Operand::Register(register) if register.width == Width::Qword => match register.register {
            Register::Gpr(gpr) => Some(gpr),
            _ => None,
        },
        _ => None,
    }
}

fn sign_extend(value: u64, from: Width, to: Width) -> u64 {
    let from_bits = from.bits();
    let to_bits = to.bits();
    if from_bits >= to_bits {
        return value;
    }
    let shift = 64 - from_bits;
    (((value << shift) as i64) >> shift) as u64
}

fn immediate_value(immediate: Immediate, target: Width) -> u64 {
    if immediate.signed {
        sign_extend(immediate.value, immediate.width, target)
    } else {
        immediate.value
    }
}

fn folded_immediate(instruction: &Instruction, left: u64) -> Option<u64> {
    let _destination = is_full_gpr(*instruction.operands.get(0)?)?;
    let right = match instruction.operands.get(1)? {
        Operand::Immediate(immediate) => immediate_value(*immediate, Width::Qword),
        _ => return None,
    };
    Some(match instruction.operation {
        Operation::Add => left.wrapping_add(right),
        Operation::Sub => left.wrapping_sub(right),
        Operation::And => left & right,
        Operation::Or => left | right,
        Operation::Xor => left ^ right,
        _ => return None,
    })
}

fn replacement_mov(instruction: &Instruction, value: u64) -> Option<Instruction> {
    let destination = instruction.operands.get(0)?;
    let mut operands = crate::x86::Operands::empty();
    operands.push(*destination);
    operands.push(Operand::Immediate(Immediate::unsigned(value, Width::Qword)));
    let mut replacement = *instruction;
    replacement.operation = Operation::Mov;
    replacement.operands = operands;
    replacement.flags = FlagEffects::none();
    replacement.control = crate::x86::ControlFlow::Next;
    replacement.stack = crate::x86::StackEffect::None;
    Some(replacement)
}

fn has_memory_access(instruction: &Instruction) -> bool {
    (0..instruction.operands.len())
        .filter_map(|index| instruction.operands.get(index))
        .any(|operand| matches!(operand, Operand::Memory(_)))
}

/// True for a repeated adjacent computation whose second result is already present.
///
/// Only idempotent operations are eligible. XOR, ADD and SUB change their result when repeated,
/// and memory accesses are excluded except for LEA because LEA does not read or write memory.
fn is_idempotent_duplicate(first: &Instruction, second: &Instruction) -> bool {
    if first.operation != second.operation
        || first.operands != second.operands
        || first.encoding.lock
        || first.encoding.segment.is_some()
        || second.encoding.lock
        || second.encoding.segment.is_some()
    {
        return false;
    }
    if !matches!(
        first.operation,
        Operation::Mov
            | Operation::Movzx
            | Operation::Movsx
            | Operation::Lea
            | Operation::And
            | Operation::Or
    ) {
        return false;
    }
    let Some(Operand::Register(destination)) = first.operands.get(0) else {
        return false;
    };
    if !matches!(destination.register, Register::Gpr(_)) {
        return false;
    }
    // A high-byte source can be clobbered by the first write (for example MOVZX EAX, AH clears
    // AH). Exclude all high-byte operands rather than reason about each alias pattern.
    if (0..first.operands.len())
        .filter_map(|index| first.operands.get(index))
        .any(|operand| {
            matches!(
                operand,
                Operand::Register(register) if matches!(register.register, Register::HighByte(_))
            )
        })
    {
        return false;
    }
    if first.operation == Operation::Lea {
        let Some(Operand::Memory(memory)) = first.operands.get(1) else {
            return false;
        };
        // RIP-relative LEA depends on the instruction address, which is not part of the operand.
        if memory.rip_relative {
            return false;
        }
        let Register::Gpr(destination) = destination.register else {
            return false;
        };
        if memory.base == Some(destination) || memory.index == Some(destination) {
            return false;
        }
    } else if has_memory_access(first) {
        return false;
    }
    true
}

fn can_skip_instruction(instruction: &Instruction) -> bool {
    !instruction.encoding.lock && instruction.encoding.segment.is_none()
}

fn can_fold_pair(
    first: &Instruction,
    second: &Instruction,
    materialize_second: bool,
) -> Option<u64> {
    if first.operation != Operation::Mov
        || materialize_second
        || first.encoding.lock
        || first.encoding.segment.is_some()
        || second.encoding.lock
        || second.encoding.segment.is_some()
    {
        return None;
    }
    let Some(Operand::Register(destination)) = first.operands.get(0) else {
        return None;
    };
    if destination.width != Width::Qword || !matches!(destination.register, Register::Gpr(_)) {
        return None;
    }
    let Some(Operand::Immediate(source)) = first.operands.get(1) else {
        return None;
    };
    if !matches!(
        second.operation,
        Operation::Add | Operation::Sub | Operation::And | Operation::Or | Operation::Xor
    ) {
        return None;
    }
    let second_destination = is_full_gpr(*second.operands.get(0)?)?;
    let Register::Gpr(first_gpr) = destination.register else {
        return None;
    };
    if first_gpr != second_destination {
        return None;
    }
    // The first instruction must be an immediate write to the same full register. The second
    // instruction must have an immediate source, so no memory or flag reader sits between them.
    let left = immediate_value(*source, Width::Qword);
    folded_immediate(second, left)
}

/// Analyze one decoded basic block and produce bounded emitter facts.
///
/// `OptimizationLevel::None` computes the same facts but leaves `skip` and `replacements` empty.
/// `OptimizationLevel::Basic` enables self-move removal and a narrow adjacent constant fold.
pub fn analyze_block(instructions: &[Instruction], level: OptimizationLevel) -> BlockFacts {
    let count = instructions.len();
    let mut facts = FactBuilder::new();
    let mut materialize_flags = vec![false; count];

    for (index, instruction) in instructions.iter().enumerate() {
        materialize_flags[index] = flags_are_live(instructions, index);
        facts.flags_read = facts.flags_read.union(instruction.flags.read);
        facts.flags_written = facts
            .flags_written
            .union(instruction.flags.written)
            .union(instruction.flags.undefined);

        if instruction.encoding.lock || instruction.encoding.segment.is_some() {
            facts.conservative();
            continue;
        }

        match instruction.operation {
            Operation::Nop | Operation::Pause => {}
            Operation::Mov
            | Operation::Movzx
            | Operation::Movsx
            | Operation::Lea
            | Operation::Add
            | Operation::Sub
            | Operation::And
            | Operation::Or
            | Operation::Xor
            | Operation::Cmp
            | Operation::Test
            | Operation::Inc
            | Operation::Dec
            | Operation::Neg
            | Operation::Not
            | Operation::Cmov(_)
            | Operation::Setcc(_) => {
                let destination_read = matches!(
                    instruction.operation,
                    Operation::Add
                        | Operation::Sub
                        | Operation::And
                        | Operation::Or
                        | Operation::Xor
                        | Operation::Cmp
                        | Operation::Test
                        | Operation::Inc
                        | Operation::Dec
                        | Operation::Neg
                        | Operation::Not
                        | Operation::Cmov(_)
                );
                if instruction.operation == Operation::Lea {
                    if let Some(source) = instruction.operands.get(1) {
                        facts.read_lea_address(*source);
                    }
                } else {
                    if destination_read {
                        if let Some(destination) = instruction.operands.get(0) {
                            facts.read_operand(*destination);
                        }
                    }
                    if let Some(source) = instruction.operands.get(1) {
                        facts.read_operand(*source);
                    }
                }
                if !matches!(instruction.operation, Operation::Cmp | Operation::Test) {
                    if let Some(destination) = instruction.operands.get(0) {
                        facts.write_operand(*destination);
                    }
                }
            }
            Operation::Push => {
                if let Some(source) = instruction.operands.get(0) {
                    facts.read_operand(*source);
                }
                facts.read_gpr(Gpr::Rsp);
                facts.write_gpr(Gpr::Rsp);
                facts.uses_memory = true;
            }
            Operation::Pop => {
                if let Some(destination) = instruction.operands.get(0) {
                    facts.write_operand(*destination);
                }
                facts.read_gpr(Gpr::Rsp);
                facts.write_gpr(Gpr::Rsp);
                facts.uses_memory = true;
            }
            Operation::Jmp => {}
            Operation::Jcc(_) => {}
            Operation::Call => {
                facts.read_gpr(Gpr::Rsp);
                facts.write_gpr(Gpr::Rsp);
                facts.uses_memory = true;
            }
            Operation::Ret => {
                facts.read_gpr(Gpr::Rsp);
                facts.write_gpr(Gpr::Rsp);
                facts.uses_memory = true;
            }
            Operation::Simd(_) | Operation::Vex(_) => {
                facts.uses_vectors = true;
                for index in 0..instruction.operands.len() {
                    if let Some(operand) = instruction.operands.get(index) {
                        facts.read_operand(*operand);
                    }
                }
                if let Some(destination) = instruction.operands.get(0) {
                    facts.write_operand(*destination);
                }
            }
            _ => facts.conservative(),
        }
    }

    let mut skip = vec![false; count];
    let mut replacements = vec![None; count];
    if level == OptimizationLevel::Basic {
        for index in 0..count {
            let instruction = &instructions[index];
            if is_redundant_move(instruction) || is_redundant_vector_move(instruction) {
                skip[index] = true;
            }
            // A compare/test with no flag observer and no memory operand has no result and can
            // be removed. A memory operand is kept because a guest load can fault observably.
            let no_memory = (0..instruction.operands.len())
                .filter_map(|operand| instruction.operands.get(operand))
                .all(|operand| !matches!(operand, Operand::Memory(_)));
            if matches!(instruction.operation, Operation::Cmp | Operation::Test)
                && !materialize_flags[index]
                && no_memory
                && can_skip_instruction(instruction)
            {
                skip[index] = true;
            }
            if index + 1 < count
                && !skip[index]
                && !skip[index + 1]
                && !materialize_flags[index + 1]
                && is_idempotent_duplicate(instruction, &instructions[index + 1])
            {
                skip[index + 1] = true;
            }
            // AND/OR with the same register is a no-op when flags are dead. A dword write must
            // stay because it clears the upper 32 bits even when the low result is unchanged.
            if matches!(instruction.operation, Operation::And | Operation::Or)
                && !materialize_flags[index]
                && can_skip_instruction(instruction)
            {
                if let (Some(Operand::Register(destination)), Some(Operand::Register(source))) =
                    (instruction.operands.get(0), instruction.operands.get(1))
                {
                    if destination.register == source.register
                        && destination.width == source.width
                        && destination.width != Width::Dword
                    {
                        skip[index] = true;
                    }
                }
            }
        }
        for index in 0..count.saturating_sub(1) {
            if skip[index] || skip[index + 1] {
                continue;
            }
            if let Some(value) = can_fold_pair(
                &instructions[index],
                &instructions[index + 1],
                materialize_flags[index + 1],
            ) {
                if let Some(replacement) = replacement_mov(&instructions[index + 1], value) {
                    skip[index] = true;
                    replacements[index + 1] = Some(replacement);
                }
            }
        }
    }

    let (read_gprs, written_gprs, flags_read, flags_written, uses_memory, uses_vectors) =
        facts.finish();
    BlockFacts {
        read_gprs,
        written_gprs,
        flags_read,
        flags_written,
        uses_memory,
        uses_vectors,
        skip,
        replacements,
        materialize_flags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86::{decode_one, Gpr, Operation};

    fn decode_block(bytes: &[u8]) -> Vec<Instruction> {
        let mut instructions = Vec::new();
        let mut offset = 0usize;
        while offset < bytes.len() {
            let instruction = decode_one(&bytes[offset..], 0x1000 + offset as u64)
                .expect("decode test instruction");
            offset += usize::from(instruction.length);
            instructions.push(instruction);
        }
        instructions
    }

    fn bit(gpr: Gpr) -> u16 {
        1u16 << gpr.index()
    }

    #[test]
    fn empty_block_has_empty_facts() {
        let facts = analyze_block(&[], OptimizationLevel::Basic);
        assert_eq!(facts.read_gprs, 0);
        assert_eq!(facts.written_gprs, 0);
        assert!(!facts.uses_memory);
        assert!(facts.skip.is_empty());
        assert!(facts.replacements.is_empty());
        assert!(facts.materialize_flags.is_empty());
    }

    #[test]
    fn mov_reads_source_and_writes_destination() {
        let facts = analyze_block(&decode_block(&[0x48, 0x89, 0xd8]), OptimizationLevel::Basic);
        assert_eq!(facts.read_gprs, bit(Gpr::Rbx));
        assert_eq!(facts.written_gprs, bit(Gpr::Rax));
        assert!(!facts.uses_memory);
        assert!(facts.flags_read.is_empty());
        assert!(facts.flags_written.is_empty());
    }

    #[test]
    fn lea_forms_an_address_without_touching_memory() {
        let facts = analyze_block(
            &decode_block(&[0x48, 0x8d, 0x43, 0x10]),
            OptimizationLevel::Basic,
        );
        assert_eq!(facts.read_gprs, bit(Gpr::Rbx));
        assert_eq!(facts.written_gprs, bit(Gpr::Rax));
        assert!(!facts.uses_memory);
    }

    #[test]
    fn memory_load_marks_memory_and_base() {
        let facts = analyze_block(&decode_block(&[0x48, 0x8b, 0x03]), OptimizationLevel::Basic);
        assert_eq!(facts.read_gprs, bit(Gpr::Rbx));
        assert_eq!(facts.written_gprs, bit(Gpr::Rax));
        assert!(facts.uses_memory);
    }

    #[test]
    fn stack_operations_mark_rsp_and_memory() {
        let push = analyze_block(&decode_block(&[0x50]), OptimizationLevel::Basic);
        assert_eq!(push.read_gprs, bit(Gpr::Rax) | bit(Gpr::Rsp));
        assert_eq!(push.written_gprs, bit(Gpr::Rsp));
        assert!(push.uses_memory);

        let ret = analyze_block(&decode_block(&[0xc3]), OptimizationLevel::Basic);
        assert_eq!(ret.read_gprs, bit(Gpr::Rsp));
        assert_eq!(ret.written_gprs, bit(Gpr::Rsp));
        assert!(ret.uses_memory);
    }

    #[test]
    fn compare_and_test_read_their_destination() {
        let cmp = analyze_block(&decode_block(&[0x48, 0x39, 0xd8]), OptimizationLevel::Basic);
        assert_eq!(cmp.read_gprs, bit(Gpr::Rax) | bit(Gpr::Rbx));
        assert_eq!(cmp.written_gprs, 0);

        let test = analyze_block(&decode_block(&[0x48, 0x85, 0xc0]), OptimizationLevel::Basic);
        assert_eq!(test.read_gprs, bit(Gpr::Rax));
        assert_eq!(test.written_gprs, 0);
    }

    #[test]
    fn dead_register_compare_is_removed_but_memory_compare_is_kept() {
        // A later arithmetic writer makes the compare flags dead. A final compare cannot be
        // removed because the block-end flags may still be observed by the next block.
        let register = analyze_block(
            &decode_block(&[0x48, 0x39, 0xd8, 0x48, 0x01, 0xd8]),
            OptimizationLevel::Basic,
        );
        assert!(register.skip[0]);

        let memory = analyze_block(
            &decode_block(&[0x48, 0x3b, 0x03, 0x48, 0x01, 0xd8]),
            OptimizationLevel::Basic,
        );
        assert!(!memory.skip[0]);
    }

    #[test]
    fn self_and_or_with_dead_flags_is_removed() {
        let and = analyze_block(
            &decode_block(&[0x48, 0x21, 0xc0, 0x48, 0x01, 0xd8]),
            OptimizationLevel::Basic,
        );
        assert!(and.skip[0]);
        let or = analyze_block(
            &decode_block(&[0x48, 0x09, 0xc0, 0x48, 0x01, 0xd8]),
            OptimizationLevel::Basic,
        );
        assert!(or.skip[0]);
        let live = analyze_block(
            &decode_block(&[0x48, 0x21, 0xc0, 0x75, 0x00]),
            OptimizationLevel::Basic,
        );
        assert!(!live.skip[0]);
    }

    #[test]
    fn repeated_idempotent_instruction_is_removed() {
        let mov = analyze_block(
            &decode_block(&[0x48, 0x89, 0xd8, 0x48, 0x89, 0xd8]),
            OptimizationLevel::Basic,
        );
        assert!(!mov.skip[0]);
        assert!(mov.skip[1]);

        let add = analyze_block(
            &decode_block(&[0x48, 0x01, 0xd8, 0x48, 0x01, 0xd8]),
            OptimizationLevel::Basic,
        );
        assert!(!add.skip[1]);
    }

    #[test]
    fn self_referential_lea_and_high_byte_movx_are_not_cse_removed() {
        let lea_base = analyze_block(
            &decode_block(&[0x48, 0x8d, 0x40, 0x01, 0x48, 0x8d, 0x40, 0x01]),
            OptimizationLevel::Basic,
        );
        assert!(!lea_base.skip[1]);

        let lea_index = analyze_block(
            &decode_block(&[0x48, 0x8d, 0x04, 0x48, 0x48, 0x8d, 0x04, 0x48]),
            OptimizationLevel::Basic,
        );
        assert!(!lea_index.skip[1]);

        let lea_rip = analyze_block(
            &decode_block(&[
                0x48, 0x8d, 0x05, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x05, 0x00, 0x00, 0x00, 0x00,
            ]),
            OptimizationLevel::Basic,
        );
        assert!(!lea_rip.skip[1]);

        let movzx = analyze_block(
            &decode_block(&[0x0f, 0xb6, 0xc4, 0x0f, 0xb6, 0xc4]),
            OptimizationLevel::Basic,
        );
        assert!(!movzx.skip[1]);
    }

    #[test]
    fn segment_prefixed_self_move_is_not_skipped() {
        let instructions = decode_block(&[0x64, 0x48, 0x89, 0xc0]);
        let facts = analyze_block(&instructions, OptimizationLevel::Basic);
        assert!(!facts.skip[0]);
    }

    #[test]
    fn condition_reads_flags() {
        let facts = analyze_block(&decode_block(&[0x75, 0x00]), OptimizationLevel::Basic);
        assert!(facts.flags_read.contains(FlagSet::ZF));
        assert!(!facts.uses_memory);
    }

    #[test]
    fn legacy_vector_self_move_is_skipped_but_vex128_is_kept() {
        let legacy = analyze_block(
            &decode_block(&[0x0f, 0x28, 0xc0]), // movaps xmm0, xmm0
            OptimizationLevel::Basic,
        );
        assert!(legacy.skip[0]);

        let vex = analyze_block(
            &decode_block(&[0xc5, 0xf8, 0x10, 0xc0]), // vmovups xmm0, xmm0
            OptimizationLevel::Basic,
        );
        assert!(!vex.skip[0], "VEX.128 must clear the upper YMM state");
    }

    #[test]
    fn qword_self_move_is_skipped_but_dword_is_kept() {
        let qword = decode_block(&[0x48, 0x89, 0xc0]);
        assert!(is_redundant_move(&qword[0]));
        assert!(analyze_block(&qword, OptimizationLevel::Basic).skip[0]);

        let dword = decode_block(&[0x89, 0xc0]);
        assert!(!is_redundant_move(&dword[0]));
        assert!(!analyze_block(&dword, OptimizationLevel::Basic).skip[0]);
    }

    #[test]
    fn dead_flags_are_not_materialized() {
        let instructions = decode_block(&[
            0x48, 0xc7, 0xc0, 5, 0, 0, 0, // mov rax, 5
            0x48, 0x83, 0xc0, 1, // add rax, 1
            0x48, 0x83, 0xc0, 1, // add rax, 1
        ]);
        let facts = analyze_block(&instructions, OptimizationLevel::Basic);
        assert!(!facts.materialize_flags[0]);
        assert!(!facts.materialize_flags[1]);
        assert!(facts.materialize_flags[2]);
    }

    #[test]
    fn adjacent_constant_fold_is_valid_and_keeps_length() {
        let instructions = decode_block(&[
            0x48, 0xc7, 0xc0, 5, 0, 0, 0, // mov rax, 5
            0x48, 0x83, 0xc0, 3, // add rax, 3
            0x48, 0x83, 0xc0, 1, // add rax, 1
        ]);
        let facts = analyze_block(&instructions, OptimizationLevel::Basic);
        assert!(facts.skip[0]);
        assert!(!facts.skip[1]);
        let replacement = facts.replacements[1].expect("folded move");
        assert_eq!(replacement.operation, Operation::Mov);
        assert_eq!(replacement.operands.get(0), instructions[1].operands.get(0));
        match replacement.operands.get(1) {
            Some(Operand::Immediate(immediate)) => assert_eq!(immediate.value, 8),
            other => panic!("expected folded immediate, got {other:?}"),
        }
        assert_eq!(facts.skip.len(), instructions.len());
        assert_eq!(facts.materialize_flags.len(), instructions.len());
    }

    #[test]
    fn no_fold_when_second_flags_are_observable() {
        let instructions = decode_block(&[
            0x48, 0xc7, 0xc0, 5, 0, 0, 0, // mov rax, 5
            0x48, 0x83, 0xc0, 3, // add rax, 3
            0x75, 0x00, // jne next
        ]);
        let facts = analyze_block(&instructions, OptimizationLevel::Basic);
        assert!(!facts.skip[0]);
        assert!(facts.replacements[1].is_none());
    }
}
