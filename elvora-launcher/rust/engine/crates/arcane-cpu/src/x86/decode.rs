//! A fail-closed x86-64 decoder for the ARCANE instruction subset.
//!
//! The decoder consumes bytes and returns a fixed-size [`Instruction`](super::ir::Instruction).
//! It never executes, resolves a guest address or emits host code. Unsupported, invalid,
//! truncated and privileged encodings return a structured [`DecodeError`].
//!
//! The subset is deliberately smaller than full x86-64. Coverage and the unsupported families
//! are documented in `engine/docs/x86-decoder.md`.

use super::error::{
    DecodeError, DecodeErrorKind, InvalidEncoding, PrivilegedInstruction, UnsupportedInstruction,
};
use super::ir::{
    AddressWidth, Condition, ControlFlow, ConvertOp, Encoding, FenceKind, FlagEffects, FlagSet,
    Gpr, HighByte, Immediate, Instruction, MemoryAccess, MemoryOperand, OpcodeMap, Operand,
    Operands, Operation, Register, RepeatPrefix, SegmentRegister, SimdOp, StackEffect, TrapKind,
    VexInfo, VexOp, Width, MAX_INSTRUCTION_LEN,
};
use crate::Memory;

/// Decode exactly one instruction from a byte slice. The slice may contain trailing bytes.
pub fn decode_one(code: &[u8], address: u64) -> Result<Instruction, DecodeError> {
    Decoder::new(code, address).decode_next()
}

/// A sequential decoder over a byte window. `decode_next` advances only after a successful decode.
pub struct Decoder<'a> {
    code: &'a [u8],
    base: u64,
    offset: usize,
}

impl<'a> Decoder<'a> {
    pub fn new(code: &'a [u8], base_address: u64) -> Self {
        Self {
            code,
            base: base_address,
            offset: 0,
        }
    }

    pub fn position(&self) -> usize {
        self.offset
    }

    pub fn address(&self) -> u64 {
        self.base.wrapping_add(self.offset as u64)
    }

    pub fn remaining(&self) -> &'a [u8] {
        &self.code[self.offset..]
    }

    pub fn is_empty(&self) -> bool {
        self.offset >= self.code.len()
    }

    pub fn decode_next(&mut self) -> Result<Instruction, DecodeError> {
        let mut reader = Reader::new(&self.code[self.offset..], self.address());
        let instruction = decode_instruction(&mut reader)?;
        self.offset += usize::from(instruction.length);
        Ok(instruction)
    }
}

/// Decode one instruction from guest memory. A wide fetch is tried first, then byte-by-byte so an
/// instruction that starts at an executable page boundary can still be decoded.
pub fn decode_at(memory: &dyn Memory, address: u64) -> Result<Instruction, DecodeError> {
    let mut bytes = [0_u8; MAX_INSTRUCTION_LEN];
    if memory.fetch(address, &mut bytes).is_ok() {
        return decode_one(&bytes, address);
    }

    let mut available = 0_usize;
    for index in 0..MAX_INSTRUCTION_LEN {
        if memory
            .fetch(
                address.wrapping_add(index as u64),
                &mut bytes[index..=index],
            )
            .is_err()
        {
            break;
        }
        available += 1;
    }
    if available == 0 {
        return Err(DecodeError::memory(address, MAX_INSTRUCTION_LEN));
    }

    match decode_one(&bytes[..available], address) {
        Ok(instruction) => Ok(instruction),
        Err(mut error) => {
            if error.is_truncated() {
                error.kind = DecodeErrorKind::Memory {
                    requested: MAX_INSTRUCTION_LEN,
                };
            }
            Err(error)
        }
    }
}

#[derive(Clone, Copy)]
struct Prefixes {
    lock: bool,
    repeat: RepeatPrefix,
    segment: Option<SegmentRegister>,
    operand_override: bool,
    address_override: bool,
    rex: Option<u8>,
}

impl Default for Prefixes {
    fn default() -> Self {
        Self {
            lock: false,
            repeat: RepeatPrefix::None,
            segment: None,
            operand_override: false,
            address_override: false,
            rex: None,
        }
    }
}

impl Prefixes {
    fn ext(self) -> Ext {
        let rex = self.rex.unwrap_or(0);
        Ext {
            r: rex & 0x04 != 0,
            x: rex & 0x02 != 0,
            b: rex & 0x01 != 0,
        }
    }

    fn int_width(self) -> Width {
        if self.rex.is_some_and(|rex| rex & 0x08 != 0) {
            Width::Qword
        } else if self.operand_override {
            Width::Word
        } else {
            Width::Dword
        }
    }

    fn stack_width(self) -> Width {
        if self.operand_override {
            Width::Word
        } else {
            Width::Qword
        }
    }
}

#[derive(Clone, Copy)]
struct Ext {
    r: bool,
    x: bool,
    b: bool,
}

#[derive(Clone, Copy)]
struct Vex {
    map: u8,
    vvvv: u8,
    l: bool,
    w: bool,
    pp: u8,
    r: bool,
    x: bool,
    b: bool,
}

struct Reader<'a> {
    code: &'a [u8],
    base: u64,
    start: usize,
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(code: &'a [u8], base: u64) -> Self {
        Self {
            code,
            base,
            start: 0,
            position: 0,
        }
    }

    fn address(&self) -> u64 {
        self.base.wrapping_add((self.position - self.start) as u64)
    }

    fn consumed(&self) -> usize {
        self.position - self.start
    }

    fn available(&self) -> u8 {
        self.code
            .len()
            .saturating_sub(self.start)
            .min(MAX_INSTRUCTION_LEN) as u8
    }

    fn error(&self, kind: DecodeErrorKind) -> DecodeError {
        let mut bytes = [0_u8; MAX_INSTRUCTION_LEN];
        let length = self
            .code
            .len()
            .saturating_sub(self.start)
            .min(MAX_INSTRUCTION_LEN);
        bytes[..length].copy_from_slice(&self.code[self.start..self.start + length]);
        DecodeError::new(
            self.base,
            bytes,
            self.available(),
            self.consumed() as u8,
            kind,
        )
    }

    fn peek(&self) -> Result<u8, DecodeError> {
        if self.consumed() >= MAX_INSTRUCTION_LEN {
            return Err(self.error(DecodeErrorKind::TooLong));
        }
        self.code
            .get(self.position)
            .copied()
            .ok_or_else(|| self.truncated(1))
    }

    fn byte(&mut self) -> Result<u8, DecodeError> {
        let byte = self.peek()?;
        self.position += 1;
        Ok(byte)
    }

    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let end = self.consumed().saturating_add(N);
        if end > MAX_INSTRUCTION_LEN {
            return Err(self.error(DecodeErrorKind::TooLong));
        }
        if self.position + N > self.code.len() {
            return Err(self.truncated(N));
        }
        let mut result = [0_u8; N];
        result.copy_from_slice(&self.code[self.position..self.position + N]);
        self.position += N;
        Ok(result)
    }

    fn truncated(&self, needed: usize) -> DecodeError {
        self.error(DecodeErrorKind::Truncated {
            needed: self.consumed().saturating_add(needed).min(255) as u8,
            available: self.available(),
        })
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.bytes::<2>()?))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.bytes::<4>()?))
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.bytes::<8>()?))
    }

    fn i8(&mut self) -> Result<i8, DecodeError> {
        Ok(self.byte()? as i8)
    }

    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.u32()? as i32)
    }
}

#[derive(Clone, Copy)]
enum Rm {
    Register(u8),
    Memory(MemoryOperand),
}

#[derive(Clone, Copy)]
struct ModRm {
    reg: u8,
    /// The raw three-bit ModR/M.reg field. Opcode groups use this value and ignore REX.R.
    group: u8,
    rm: Rm,
}

struct Parts {
    operation: Operation,
    operands: Operands,
    flags: FlagEffects,
    control: ControlFlow,
    stack: StackEffect,
}

fn simple(operation: Operation, operands: Operands) -> Parts {
    Parts {
        operation,
        operands,
        flags: FlagEffects::none(),
        control: ControlFlow::Next,
        stack: StackEffect::None,
    }
}

fn ops(items: &[Operand]) -> Operands {
    let mut operands = Operands::empty();
    for item in items {
        operands.push(*item);
    }
    operands
}

fn gpr(index: u8) -> Gpr {
    Gpr::from_index(index).expect("decoded register index is below 16")
}

fn gpr_operand(index: u8, width: Width) -> Operand {
    Operand::register(Register::Gpr(gpr(index)), width)
}

fn xmm_operand(index: u8) -> Operand {
    Operand::register(Register::Xmm(index), Width::Xmmword)
}

fn ymm_operand(index: u8) -> Operand {
    Operand::register(Register::Ymm(index), Width::Ymmword)
}

fn register_operand(register: Register, width: Width) -> Operand {
    Operand::register(register, width)
}

fn byte_register(index: u8, rex_present: bool) -> Register {
    if !rex_present && (4..=7).contains(&index) {
        Register::HighByte(match index {
            4 => HighByte::Ah,
            5 => HighByte::Ch,
            6 => HighByte::Dh,
            _ => HighByte::Bh,
        })
    } else {
        Register::Gpr(gpr(index))
    }
}

fn reg_gpr(index: u8, width: Width, rex_present: bool) -> Operand {
    if width == Width::Byte {
        register_operand(byte_register(index, rex_present), Width::Byte)
    } else {
        gpr_operand(index, width)
    }
}

fn rm_gpr(rm: Rm, width: Width, rex_present: bool) -> Operand {
    match rm {
        Rm::Register(index) if width == Width::Byte => {
            register_operand(byte_register(index, rex_present), Width::Byte)
        }
        Rm::Register(index) => gpr_operand(index, width),
        Rm::Memory(memory) => Operand::Memory(memory),
    }
}

fn rm_xmm(rm: Rm) -> Operand {
    match rm {
        Rm::Register(index) => xmm_operand(index),
        Rm::Memory(memory) => Operand::Memory(memory),
    }
}

fn rm_vector(rm: Rm, width: Width) -> Operand {
    match rm {
        Rm::Register(index) if width == Width::Ymmword => ymm_operand(index),
        Rm::Register(index) => xmm_operand(index),
        Rm::Memory(memory) => Operand::Memory(memory),
    }
}

fn access(operand: Operand, memory_access: MemoryAccess) -> Operand {
    match operand {
        Operand::Memory(mut memory) => {
            memory.access = memory_access;
            Operand::Memory(memory)
        }
        other => other,
    }
}

fn int_immediate(reader: &mut Reader<'_>, width: Width) -> Result<Immediate, DecodeError> {
    Ok(if width == Width::Word {
        Immediate::unsigned(u64::from(reader.u16()?), Width::Word)
    } else {
        let raw = reader.u32()?;
        if width == Width::Qword {
            Immediate::signed(i64::from(raw as i32), Width::Dword)
        } else {
            Immediate::unsigned(u64::from(raw), Width::Dword)
        }
    })
}

fn arithmetic_flags() -> FlagEffects {
    FlagEffects::written(FlagSet::ARITHMETIC)
}

fn alu_flags(operation: Operation) -> FlagEffects {
    if matches!(operation, Operation::And | Operation::Or | Operation::Xor) {
        logical_flags()
    } else if matches!(operation, Operation::Adc | Operation::Sbb) {
        FlagEffects {
            read: FlagSet::CF,
            written: FlagSet::ARITHMETIC,
            undefined: FlagSet::EMPTY,
        }
    } else {
        arithmetic_flags()
    }
}

fn logical_flags() -> FlagEffects {
    FlagEffects {
        read: FlagSet::EMPTY,
        written: FlagSet::CF
            .union(FlagSet::PF)
            .union(FlagSet::ZF)
            .union(FlagSet::SF)
            .union(FlagSet::OF),
        undefined: FlagSet::AF,
    }
}

fn inc_dec_flags() -> FlagEffects {
    FlagEffects::written(
        FlagSet::PF
            .union(FlagSet::AF)
            .union(FlagSet::ZF)
            .union(FlagSet::SF)
            .union(FlagSet::OF),
    )
}

fn rotate_flags() -> FlagEffects {
    FlagEffects {
        read: FlagSet::EMPTY,
        written: FlagSet::CF,
        undefined: FlagSet::OF,
    }
}

fn shift_flags() -> FlagEffects {
    FlagEffects {
        read: FlagSet::EMPTY,
        written: FlagSet::CF
            .union(FlagSet::PF)
            .union(FlagSet::ZF)
            .union(FlagSet::SF)
            .union(FlagSet::OF),
        undefined: FlagSet::AF,
    }
}

fn mul_flags() -> FlagEffects {
    FlagEffects {
        read: FlagSet::EMPTY,
        written: FlagSet::CF.union(FlagSet::OF),
        undefined: FlagSet::PF
            .union(FlagSet::AF)
            .union(FlagSet::ZF)
            .union(FlagSet::SF),
    }
}

fn div_flags() -> FlagEffects {
    FlagEffects {
        read: FlagSet::EMPTY,
        written: FlagSet::EMPTY,
        undefined: FlagSet::ARITHMETIC,
    }
}

fn condition_flags(condition: Condition) -> FlagEffects {
    FlagEffects::read(condition.flags())
}

fn all_flags() -> FlagSet {
    FlagSet::CF
        .union(FlagSet::PF)
        .union(FlagSet::AF)
        .union(FlagSet::ZF)
        .union(FlagSet::SF)
        .union(FlagSet::OF)
        .union(FlagSet::DF)
        .union(FlagSet::IF)
}

fn unsupported(
    reader: &Reader<'_>,
    map: OpcodeMap,
    opcode: u8,
    family: &'static str,
    reason: &'static str,
) -> DecodeError {
    reader.error(DecodeErrorKind::Unsupported(UnsupportedInstruction {
        opcode_map: map,
        opcode,
        family,
        reason,
    }))
}

fn invalid(reader: &Reader<'_>, reason: InvalidEncoding) -> DecodeError {
    reader.error(DecodeErrorKind::Invalid(reason))
}

fn privileged(reader: &Reader<'_>, opcode: u8, name: &'static str) -> DecodeError {
    reader.error(DecodeErrorKind::Privileged(PrivilegedInstruction {
        opcode,
        name,
    }))
}

fn read_prefixes(reader: &mut Reader<'_>) -> Result<Prefixes, DecodeError> {
    let mut prefixes = Prefixes::default();
    loop {
        let byte = reader.peek()?;
        match byte {
            0x66 => {
                reader.byte()?;
                prefixes.operand_override = true;
                prefixes.rex = None;
            }
            0x67 => {
                reader.byte()?;
                prefixes.address_override = true;
                prefixes.rex = None;
            }
            0xf0 => {
                reader.byte()?;
                prefixes.lock = true;
                prefixes.rex = None;
            }
            0xf2 => {
                reader.byte()?;
                prefixes.repeat = RepeatPrefix::Repne;
                prefixes.rex = None;
            }
            0xf3 => {
                reader.byte()?;
                prefixes.repeat = RepeatPrefix::Rep;
                prefixes.rex = None;
            }
            0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 => {
                reader.byte()?;
                prefixes.segment = SegmentRegister::from_prefix(byte);
                prefixes.rex = None;
            }
            0x40..=0x4f => {
                reader.byte()?;
                prefixes.rex = Some(byte);
            }
            _ => return Ok(prefixes),
        }
    }
}

fn map_from_vex(map: u8) -> OpcodeMap {
    match map {
        1 => OpcodeMap::TwoByte,
        2 => OpcodeMap::ThreeByte38,
        _ => OpcodeMap::ThreeByte3A,
    }
}

fn read_vex(reader: &mut Reader<'_>, first: u8, prefixes: &Prefixes) -> Result<Vex, DecodeError> {
    if prefixes.lock || prefixes.operand_override || prefixes.repeat != RepeatPrefix::None {
        return Err(invalid(reader, InvalidEncoding::BadVex));
    }

    if first == 0xc5 {
        let byte = reader.byte()?;
        return Ok(Vex {
            map: 1,
            vvvv: (!byte >> 3) & 0x0f,
            l: byte & 0x04 != 0,
            w: false,
            pp: byte & 0x03,
            r: (byte & 0x80) == 0,
            x: false,
            b: false,
        });
    }

    let first_byte = reader.byte()?;
    let second_byte = reader.byte()?;
    let map = first_byte & 0x1f;
    if map == 0 || map > 3 {
        return Err(invalid(reader, InvalidEncoding::BadVex));
    }
    Ok(Vex {
        map,
        vvvv: (!second_byte >> 3) & 0x0f,
        l: second_byte & 0x04 != 0,
        w: second_byte & 0x80 != 0,
        pp: second_byte & 0x03,
        r: (first_byte & 0x80) == 0,
        x: (first_byte & 0x40) == 0,
        b: (first_byte & 0x20) == 0,
    })
}

fn read_modrm(
    reader: &mut Reader<'_>,
    prefixes: &Prefixes,
    ext: Ext,
    memory_width: Width,
) -> Result<ModRm, DecodeError> {
    let modrm = reader.byte()?;
    let mode = modrm >> 6;
    let group = (modrm >> 3) & 7;
    let reg = group | if ext.r { 8 } else { 0 };
    let rm_low = modrm & 7;

    if mode == 3 {
        let rm = Rm::Register(rm_low | if ext.b { 8 } else { 0 });
        return Ok(ModRm { reg, group, rm });
    }

    let address_width = if prefixes.address_override {
        AddressWidth::Bits32
    } else {
        AddressWidth::Bits64
    };
    let mut base = None;
    let mut index = None;
    let mut scale = 1_u8;
    let mut displacement = 0_i64;
    let mut rip_relative = false;

    if rm_low == 4 {
        let sib = reader.byte()?;
        scale = 1_u8 << (sib >> 6);
        let index_low = (sib >> 3) & 7;
        if index_low != 4 || ext.x {
            index = Some(gpr(index_low | if ext.x { 8 } else { 0 }));
        }
        let base_low = sib & 7;
        if mode == 0 && base_low == 5 {
            displacement = i64::from(reader.i32()?);
        } else {
            base = Some(gpr(base_low | if ext.b { 8 } else { 0 }));
            if mode == 1 {
                displacement = i64::from(reader.i8()?);
            } else if mode == 2 {
                displacement = i64::from(reader.i32()?);
            }
        }
    } else if mode == 0 && rm_low == 5 {
        if address_width == AddressWidth::Bits32 {
            return Err(unsupported(
                reader,
                OpcodeMap::OneByte,
                0x67,
                "addressing",
                "EIP-relative addressing is not in this subset",
            ));
        }
        rip_relative = true;
        displacement = i64::from(reader.i32()?);
    } else {
        base = Some(gpr(rm_low | if ext.b { 8 } else { 0 }));
        if mode == 1 {
            displacement = i64::from(reader.i8()?);
        } else if mode == 2 {
            displacement = i64::from(reader.i32()?);
        }
    }

    Ok(ModRm {
        reg,
        group,
        rm: Rm::Memory(MemoryOperand {
            base,
            index,
            scale,
            displacement,
            segment: prefixes.segment,
            address_width,
            width: memory_width,
            rip_relative,
            access: MemoryAccess::Read,
        }),
    })
}

fn validate_lock(
    reader: &Reader<'_>,
    prefixes: &Prefixes,
    operation: Operation,
    operands: &Operands,
) -> Result<(), DecodeError> {
    if !prefixes.lock {
        return Ok(());
    }
    if !matches!(operands.get(0), Some(Operand::Memory(_))) {
        return Err(invalid(reader, InvalidEncoding::LockOnRegister));
    }
    if !matches!(
        operation,
        Operation::Add
            | Operation::Or
            | Operation::Adc
            | Operation::Sbb
            | Operation::And
            | Operation::Sub
            | Operation::Xor
            | Operation::Inc
            | Operation::Dec
            | Operation::Neg
            | Operation::Not
            | Operation::Xchg
            | Operation::Cmpxchg
            | Operation::Xadd
    ) {
        return Err(invalid(reader, InvalidEncoding::LockOnNonLockable));
    }
    Ok(())
}

fn reject_repeat_prefix(
    reader: &Reader<'_>,
    prefixes: &Prefixes,
    map: OpcodeMap,
    opcode: u8,
    family: &'static str,
) -> Result<(), DecodeError> {
    if prefixes.repeat == RepeatPrefix::None {
        Ok(())
    } else {
        Err(unsupported(
            reader,
            map,
            opcode,
            family,
            "F2/F3 are not valid on this form",
        ))
    }
}

fn decode_instruction(reader: &mut Reader<'_>) -> Result<Instruction, DecodeError> {
    let start = reader.address();
    let prefixes = read_prefixes(reader)?;
    let first = reader.byte()?;

    if first == 0x62 {
        return Err(unsupported(
            reader,
            OpcodeMap::OneByte,
            0x62,
            "AVX-512/EVEX",
            "EVEX is not supported",
        ));
    }
    if (0xd8..=0xdf).contains(&first) {
        return Err(unsupported(
            reader,
            OpcodeMap::OneByte,
            first,
            "x87",
            "x87 floating point is not in this subset",
        ));
    }
    if first == 0x8f {
        if let Ok(next) = reader.peek() {
            if (next >> 3) & 7 != 0 {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    0x8f,
                    "XOP",
                    "XOP is not supported",
                ));
            }
        }
    }

    let (map, opcode, vex) = if first == 0xc4 || first == 0xc5 {
        if prefixes.rex.is_some() {
            return Err(invalid(reader, InvalidEncoding::RexBeforeVex));
        }
        let vex = read_vex(reader, first, &prefixes)?;
        let opcode = reader.byte()?;
        (map_from_vex(vex.map), opcode, Some(vex))
    } else if first == 0x0f {
        let second = reader.byte()?;
        match second {
            0x38 => {
                let third = reader.byte()?;
                (OpcodeMap::ThreeByte38, third, None)
            }
            0x3a => {
                let third = reader.byte()?;
                return Err(unsupported(
                    reader,
                    OpcodeMap::ThreeByte3A,
                    third,
                    "three-byte AVX",
                    "0F 3A forms are not in this subset",
                ));
            }
            0x0f => {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    0x0f,
                    "3DNow!",
                    "3DNow! is not supported",
                ));
            }
            _ => (OpcodeMap::TwoByte, second, None),
        }
    } else {
        (OpcodeMap::OneByte, first, None)
    };

    let encoding = Encoding {
        lock: prefixes.lock,
        repeat: prefixes.repeat,
        segment: prefixes.segment,
        operand_size_override: prefixes.operand_override,
        address_size_override: prefixes.address_override,
        rex: prefixes.rex,
        vex: vex.map(|vex| VexInfo {
            map: map_from_vex(vex.map),
            vvvv: vex.vvvv,
            l: vex.l,
            w: vex.w,
            pp: vex.pp,
            r: vex.r,
            x: vex.x,
            b: vex.b,
        }),
        opcode_map: map,
        opcode,
    };

    let parts = if let Some(vex) = vex {
        decode_vex(reader, &prefixes, map, opcode, vex)?
    } else {
        match map {
            OpcodeMap::OneByte => decode_one_byte(reader, &prefixes, opcode)?,
            OpcodeMap::TwoByte => decode_two_byte(reader, &prefixes, opcode)?,
            OpcodeMap::ThreeByte38 => decode_three_byte_38(reader, &prefixes, opcode)?,
            OpcodeMap::ThreeByte3A => {
                return Err(unsupported(
                    reader,
                    map,
                    opcode,
                    "three-byte AVX",
                    "0F 3A forms are not in this subset",
                ));
            }
        }
    };

    validate_lock(reader, &prefixes, parts.operation, &parts.operands)?;
    let length = reader.address().wrapping_sub(start);
    if length == 0 || length > MAX_INSTRUCTION_LEN as u64 {
        return Err(reader.error(DecodeErrorKind::TooLong));
    }

    Ok(Instruction {
        address: start,
        length: length as u8,
        operation: parts.operation,
        operands: parts.operands,
        flags: parts.flags,
        control: parts.control,
        stack: parts.stack,
        encoding,
    })
}

fn alu_operation(group: u8) -> Operation {
    match group {
        0 => Operation::Add,
        1 => Operation::Or,
        2 => Operation::Adc,
        3 => Operation::Sbb,
        4 => Operation::And,
        5 => Operation::Sub,
        6 => Operation::Xor,
        _ => Operation::Cmp,
    }
}

fn decode_one_byte(
    reader: &mut Reader<'_>,
    prefixes: &Prefixes,
    opcode: u8,
) -> Result<Parts, DecodeError> {
    if prefixes.repeat != RepeatPrefix::None && !matches!(opcode, 0x90 | 0xc2 | 0xc3) {
        return Err(unsupported(
            reader,
            OpcodeMap::OneByte,
            opcode,
            "repeat prefix",
            "a repeat prefix is only valid on a string instruction, PAUSE, or RET here",
        ));
    }

    let ext = prefixes.ext();
    let rex_present = prefixes.rex.is_some();
    let int_width = prefixes.int_width();
    let stack_width = prefixes.stack_width();

    match opcode {
        0x00..=0x3b if opcode & 7 <= 3 => {
            let operation = alu_operation(opcode >> 3);
            let width = if opcode & 1 == 0 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let register = reg_gpr(modrm.reg, width, rex_present);
            let rm = rm_gpr(modrm.rm, width, rex_present);
            let (destination, source) = if opcode & 2 == 0 {
                (rm, register)
            } else {
                (register, rm)
            };
            let destination = access(
                destination,
                if operation == Operation::Cmp {
                    MemoryAccess::Read
                } else {
                    MemoryAccess::ReadWrite
                },
            );
            let source = access(source, MemoryAccess::Read);
            let flags = alu_flags(operation);
            let parts = Parts {
                operation,
                operands: ops(&[destination, source]),
                flags,
                control: ControlFlow::Next,
                stack: StackEffect::None,
            };
            Ok(parts)
        }
        0x04 | 0x0c | 0x14 | 0x1c | 0x24 | 0x2c | 0x34 | 0x3c => {
            let operation = alu_operation((opcode >> 3) & 7);
            let immediate = Immediate::unsigned(u64::from(reader.byte()?), Width::Byte);
            let destination = access(
                gpr_operand(0, Width::Byte),
                if operation == Operation::Cmp {
                    MemoryAccess::Read
                } else {
                    MemoryAccess::ReadWrite
                },
            );
            Ok(Parts {
                operation,
                operands: ops(&[destination, Operand::Immediate(immediate)]),
                flags: alu_flags(operation),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x05 | 0x0d | 0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d => {
            let operation = alu_operation((opcode >> 3) & 7);
            let immediate = int_immediate(reader, int_width)?;
            let destination = access(
                gpr_operand(0, int_width),
                if operation == Operation::Cmp {
                    MemoryAccess::Read
                } else {
                    MemoryAccess::ReadWrite
                },
            );
            Ok(Parts {
                operation,
                operands: ops(&[destination, Operand::Immediate(immediate)]),
                flags: alu_flags(operation),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x50..=0x57 => {
            let index = (opcode & 7) | if ext.b { 8 } else { 0 };
            Ok(Parts {
                operation: Operation::Push,
                operands: ops(&[access(gpr_operand(index, stack_width), MemoryAccess::Read)]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::Push {
                    bytes: stack_width.bytes(),
                },
            })
        }
        0x58..=0x5f => {
            let index = (opcode & 7) | if ext.b { 8 } else { 0 };
            Ok(Parts {
                operation: Operation::Pop,
                operands: ops(&[access(gpr_operand(index, stack_width), MemoryAccess::Write)]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::Pop {
                    bytes: stack_width.bytes(),
                },
            })
        }
        0x63 => {
            if !rex_present || prefixes.rex.is_none_or(|rex| rex & 0x08 == 0) {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    0x63,
                    "MOVSXD",
                    "only the REX.W 64-bit form is supported",
                ));
            }
            let modrm = read_modrm(reader, prefixes, ext, Width::Dword)?;
            let destination = access(gpr_operand(modrm.reg, Width::Qword), MemoryAccess::Write);
            let source = access(
                rm_gpr(modrm.rm, Width::Dword, rex_present),
                MemoryAccess::Read,
            );
            Ok(Parts {
                operation: Operation::Movsx,
                operands: ops(&[destination, source]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x68 => {
            let width = stack_width;
            let immediate = if width == Width::Word {
                Immediate::signed(i64::from(reader.u16()? as i16), Width::Word)
            } else {
                Immediate::signed(i64::from(reader.i32()?), Width::Dword)
            };
            Ok(Parts {
                operation: Operation::Push,
                operands: ops(&[Operand::Immediate(immediate)]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::Push {
                    bytes: width.bytes(),
                },
            })
        }
        0x6a => {
            let displacement = reader.i8()?;
            Ok(Parts {
                operation: Operation::Push,
                operands: ops(&[Operand::Immediate(Immediate::signed(
                    i64::from(displacement),
                    Width::Byte,
                ))]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::Push {
                    bytes: stack_width.bytes(),
                },
            })
        }
        0x70..=0x7f => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "Jcc",
                    "the 16-bit relative form is not supported",
                ));
            }
            let displacement = i64::from(reader.i8()?);
            let condition = Condition::from_low_nibble(opcode & 0x0f);
            let target = reader.address().wrapping_add(displacement as u64);
            Ok(Parts {
                operation: Operation::Jcc(condition),
                operands: ops(&[Operand::Immediate(Immediate::signed(
                    displacement,
                    Width::Byte,
                ))]),
                flags: condition_flags(condition),
                control: ControlFlow::ConditionalJump {
                    condition,
                    target,
                    displacement,
                },
                stack: StackEffect::None,
            })
        }
        0x80 | 0x81 | 0x83 => {
            let width = if opcode == 0x80 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let operation = alu_operation(modrm.group);
            let immediate = match opcode {
                0x83 => Immediate::signed(i64::from(reader.i8()?), Width::Byte),
                0x80 => Immediate::unsigned(u64::from(reader.byte()?), Width::Byte),
                _ if width == Width::Word => {
                    Immediate::unsigned(u64::from(reader.u16()?), Width::Word)
                }
                _ => {
                    let raw = reader.u32()?;
                    if width == Width::Qword {
                        Immediate::signed(i64::from(raw as i32), Width::Dword)
                    } else {
                        Immediate::unsigned(u64::from(raw), Width::Dword)
                    }
                }
            };
            let destination = access(
                rm_gpr(modrm.rm, width, rex_present),
                if operation == Operation::Cmp {
                    MemoryAccess::Read
                } else {
                    MemoryAccess::ReadWrite
                },
            );
            Ok(Parts {
                operation,
                operands: ops(&[destination, Operand::Immediate(immediate)]),
                flags: alu_flags(operation),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x84 | 0x85 => {
            let width = if opcode == 0x84 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let destination = access(rm_gpr(modrm.rm, width, rex_present), MemoryAccess::Read);
            let source = access(reg_gpr(modrm.reg, width, rex_present), MemoryAccess::Read);
            Ok(Parts {
                operation: Operation::Test,
                operands: ops(&[destination, source]),
                flags: logical_flags(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x86 | 0x87 => {
            let width = if opcode == 0x86 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let destination = access(
                rm_gpr(modrm.rm, width, rex_present),
                MemoryAccess::ReadWrite,
            );
            let source = access(
                reg_gpr(modrm.reg, width, rex_present),
                MemoryAccess::ReadWrite,
            );
            Ok(Parts {
                operation: Operation::Xchg,
                operands: ops(&[destination, source]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x88..=0x8b => {
            let width = if opcode & 1 == 0 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let register = reg_gpr(modrm.reg, width, rex_present);
            let rm = rm_gpr(modrm.rm, width, rex_present);
            let (destination, source) = if opcode & 2 == 0 {
                (rm, register)
            } else {
                (register, rm)
            };
            Ok(Parts {
                operation: Operation::Mov,
                operands: ops(&[
                    access(destination, MemoryAccess::Write),
                    access(source, MemoryAccess::Read),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x8d => {
            let modrm = read_modrm(reader, prefixes, ext, int_width)?;
            let Rm::Memory(memory) = modrm.rm else {
                return Err(invalid(reader, InvalidEncoding::UnexpectedOperand));
            };
            Ok(Parts {
                operation: Operation::Lea,
                operands: ops(&[
                    access(gpr_operand(modrm.reg, int_width), MemoryAccess::Write),
                    Operand::Memory(MemoryOperand {
                        access: MemoryAccess::None,
                        ..memory
                    }),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x8f => {
            let modrm = read_modrm(reader, prefixes, ext, stack_width)?;
            if modrm.group != 0 {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    0x8f,
                    "POP",
                    "only the /0 group is POP",
                ));
            }
            Ok(Parts {
                operation: Operation::Pop,
                operands: ops(&[access(
                    rm_gpr(modrm.rm, stack_width, rex_present),
                    MemoryAccess::Write,
                )]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::Pop {
                    bytes: stack_width.bytes(),
                },
            })
        }
        0x90 => Ok(simple(
            if prefixes.repeat == RepeatPrefix::Rep
                && !prefixes.operand_override
                && !prefixes.address_override
                && prefixes.segment.is_none()
                && !prefixes.lock
            {
                Operation::Pause
            } else {
                Operation::Nop
            },
            Operands::empty(),
        )),
        0x91..=0x97 => {
            let width = if prefixes.operand_override {
                Width::Word
            } else {
                Width::Qword
            };
            let index = (opcode & 7) | if ext.b { 8 } else { 0 };
            Ok(Parts {
                operation: Operation::Xchg,
                operands: ops(&[
                    access(gpr_operand(0, width), MemoryAccess::ReadWrite),
                    access(gpr_operand(index, width), MemoryAccess::ReadWrite),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x98 => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    0x98,
                    "CBW",
                    "the 16-bit convert form is not supported",
                ));
            }
            let operation = if rex_present && prefixes.rex.is_some_and(|rex| rex & 0x08 != 0) {
                Operation::Convert(ConvertOp::Cdqe)
            } else {
                Operation::Convert(ConvertOp::Cwde)
            };
            Ok(simple(operation, Operands::empty()))
        }
        0x99 => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    0x99,
                    "CWD",
                    "the 16-bit convert form is not supported",
                ));
            }
            let operation = if rex_present && prefixes.rex.is_some_and(|rex| rex & 0x08 != 0) {
                Operation::Convert(ConvertOp::Cqo)
            } else {
                Operation::Convert(ConvertOp::Cdq)
            };
            Ok(simple(operation, Operands::empty()))
        }
        0x9c | 0x9d => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "PUSHF/POPF",
                    "the 16-bit form is not supported",
                ));
            }
            Ok(Parts {
                operation: if opcode == 0x9c {
                    Operation::Pushfq
                } else {
                    Operation::Popfq
                },
                operands: Operands::empty(),
                flags: if opcode == 0x9c {
                    FlagEffects::read(all_flags())
                } else {
                    FlagEffects::written(all_flags())
                },
                control: ControlFlow::Next,
                stack: if opcode == 0x9c {
                    StackEffect::Push { bytes: 8 }
                } else {
                    StackEffect::Pop { bytes: 8 }
                },
            })
        }
        0xa8 | 0xa9 => {
            let width = if opcode == 0xa8 {
                Width::Byte
            } else {
                int_width
            };
            let immediate = if width == Width::Byte {
                Immediate::unsigned(u64::from(reader.byte()?), Width::Byte)
            } else {
                int_immediate(reader, width)?
            };
            Ok(Parts {
                operation: Operation::Test,
                operands: ops(&[
                    access(gpr_operand(0, width), MemoryAccess::Read),
                    Operand::Immediate(immediate),
                ]),
                flags: logical_flags(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xa4..=0xa7 | 0xaa..=0xaf => Err(unsupported(
            reader,
            OpcodeMap::OneByte,
            opcode,
            "string",
            "legacy string instructions are not in this subset",
        )),
        0xb0..=0xb7 => {
            let index = (opcode & 7) | if ext.b { 8 } else { 0 };
            let value = reader.byte()?;
            Ok(Parts {
                operation: Operation::Mov,
                operands: ops(&[
                    access(
                        register_operand(byte_register(index, rex_present), Width::Byte),
                        MemoryAccess::Write,
                    ),
                    Operand::Immediate(Immediate::unsigned(u64::from(value), Width::Byte)),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xb8..=0xbf => {
            let index = (opcode & 7) | if ext.b { 8 } else { 0 };
            let immediate = match int_width {
                Width::Qword => Immediate {
                    value: reader.u64()?,
                    width: Width::Qword,
                    signed: false,
                },
                Width::Word => Immediate::unsigned(u64::from(reader.u16()?), Width::Word),
                _ => Immediate::unsigned(u64::from(reader.u32()?), Width::Dword),
            };
            Ok(Parts {
                operation: Operation::Mov,
                operands: ops(&[
                    access(gpr_operand(index, int_width), MemoryAccess::Write),
                    Operand::Immediate(immediate),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xc0 | 0xc1 => {
            let width = if opcode == 0xc0 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let Some(operation) = shift_operation(modrm.group) else {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "shift/rotate",
                    "RCL and RCR are not supported",
                ));
            };
            let immediate = Immediate::unsigned(u64::from(reader.byte()?), Width::Byte);
            Ok(Parts {
                operation,
                operands: ops(&[
                    access(
                        rm_gpr(modrm.rm, width, rex_present),
                        MemoryAccess::ReadWrite,
                    ),
                    Operand::Immediate(immediate),
                ]),
                flags: if matches!(operation, Operation::Rol | Operation::Ror) {
                    rotate_flags()
                } else {
                    shift_flags()
                },
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xc2 => {
            let adjust = reader.u16()?;
            Ok(Parts {
                operation: Operation::Ret,
                operands: ops(&[Operand::Immediate(Immediate::unsigned(
                    u64::from(adjust),
                    Width::Word,
                ))]),
                flags: FlagEffects::none(),
                control: ControlFlow::Return { adjust },
                stack: StackEffect::Return {
                    bytes: stack_width.bytes(),
                    adjust,
                },
            })
        }
        0xc3 => Ok(Parts {
            operation: Operation::Ret,
            operands: Operands::empty(),
            flags: FlagEffects::none(),
            control: ControlFlow::Return { adjust: 0 },
            stack: StackEffect::Return {
                bytes: stack_width.bytes(),
                adjust: 0,
            },
        }),
        0xc6 | 0xc7 => {
            let width = if opcode == 0xc6 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            if modrm.group != 0 {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "MOV immediate",
                    "only the /0 group is MOV",
                ));
            }
            let immediate = match opcode {
                0xc6 => Immediate::unsigned(u64::from(reader.byte()?), Width::Byte),
                0xc7 if width == Width::Word => {
                    Immediate::unsigned(u64::from(reader.u16()?), Width::Word)
                }
                0xc7 => {
                    let raw = reader.u32()?;
                    if width == Width::Qword {
                        Immediate::signed(i64::from(raw as i32), Width::Dword)
                    } else {
                        Immediate::unsigned(u64::from(raw), Width::Dword)
                    }
                }
                _ => unreachable!(),
            };
            Ok(Parts {
                operation: Operation::Mov,
                operands: ops(&[
                    access(rm_gpr(modrm.rm, width, rex_present), MemoryAccess::Write),
                    Operand::Immediate(immediate),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xc9 => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "LEAVE",
                    "the 16-bit stack form is not supported",
                ));
            }
            Ok(Parts {
                operation: Operation::Leave,
                operands: Operands::empty(),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::Leave,
            })
        }
        0xcc => Ok(Parts {
            operation: Operation::Int3,
            operands: Operands::empty(),
            flags: FlagEffects::none(),
            control: ControlFlow::Trap(TrapKind::Breakpoint),
            stack: StackEffect::None,
        }),
        0xd0..=0xd3 => {
            let width = if opcode & 1 == 0 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let Some(operation) = shift_operation(modrm.group) else {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "shift/rotate",
                    "RCL and RCR are not supported",
                ));
            };
            let count = match opcode {
                0xd0 | 0xd1 => Operand::Immediate(Immediate::unsigned(1, Width::Byte)),
                _ => register_operand(Register::Gpr(Gpr::Rcx), Width::Byte),
            };
            Ok(Parts {
                operation,
                operands: ops(&[
                    access(
                        rm_gpr(modrm.rm, width, rex_present),
                        MemoryAccess::ReadWrite,
                    ),
                    count,
                ]),
                flags: if matches!(operation, Operation::Rol | Operation::Ror) {
                    rotate_flags()
                } else {
                    shift_flags()
                },
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xe8 => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "CALL",
                    "the 16-bit relative form is not supported",
                ));
            }
            let displacement = i64::from(reader.i32()?);
            let target = reader.address().wrapping_add(displacement as u64);
            Ok(Parts {
                operation: Operation::Call,
                operands: ops(&[Operand::Immediate(Immediate::signed(
                    displacement,
                    Width::Dword,
                ))]),
                flags: FlagEffects::none(),
                control: ControlFlow::Call {
                    target,
                    displacement,
                },
                stack: StackEffect::Call { bytes: 8 },
            })
        }
        0xe9 => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "JMP",
                    "the 16-bit relative form is not supported",
                ));
            }
            let displacement = i64::from(reader.i32()?);
            let target = reader.address().wrapping_add(displacement as u64);
            Ok(Parts {
                operation: Operation::Jmp,
                operands: ops(&[Operand::Immediate(Immediate::signed(
                    displacement,
                    Width::Dword,
                ))]),
                flags: FlagEffects::none(),
                control: ControlFlow::Jump {
                    target,
                    displacement,
                },
                stack: StackEffect::None,
            })
        }
        0xeb => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "JMP",
                    "the 16-bit relative form is not supported",
                ));
            }
            let displacement = i64::from(reader.i8()?);
            let target = reader.address().wrapping_add(displacement as u64);
            Ok(Parts {
                operation: Operation::Jmp,
                operands: ops(&[Operand::Immediate(Immediate::signed(
                    displacement,
                    Width::Byte,
                ))]),
                flags: FlagEffects::none(),
                control: ControlFlow::Jump {
                    target,
                    displacement,
                },
                stack: StackEffect::None,
            })
        }
        0xf4 => Ok(Parts {
            operation: Operation::Hlt,
            operands: Operands::empty(),
            flags: FlagEffects::none(),
            control: ControlFlow::Halt,
            stack: StackEffect::None,
        }),
        0xf6 | 0xf7 => {
            let width = if opcode == 0xf6 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            match modrm.group {
                0 => {
                    let immediate = if width == Width::Byte {
                        Immediate::unsigned(u64::from(reader.byte()?), Width::Byte)
                    } else {
                        int_immediate(reader, width)?
                    };
                    Ok(Parts {
                        operation: Operation::Test,
                        operands: ops(&[
                            access(rm_gpr(modrm.rm, width, rex_present), MemoryAccess::Read),
                            Operand::Immediate(immediate),
                        ]),
                        flags: logical_flags(),
                        control: ControlFlow::Next,
                        stack: StackEffect::None,
                    })
                }
                2 | 3 => {
                    let operation = if modrm.group == 2 {
                        Operation::Not
                    } else {
                        Operation::Neg
                    };
                    Ok(Parts {
                        operation,
                        operands: ops(&[access(
                            rm_gpr(modrm.rm, width, rex_present),
                            MemoryAccess::ReadWrite,
                        )]),
                        flags: if modrm.group == 2 {
                            FlagEffects::none()
                        } else {
                            arithmetic_flags()
                        },
                        control: ControlFlow::Next,
                        stack: StackEffect::None,
                    })
                }
                4..=7 => {
                    let operation = match modrm.group {
                        4 => Operation::Mul,
                        5 => Operation::Imul,
                        6 => Operation::Div,
                        _ => Operation::Idiv,
                    };
                    Ok(Parts {
                        operation,
                        operands: ops(&[access(
                            rm_gpr(modrm.rm, width, rex_present),
                            MemoryAccess::Read,
                        )]),
                        flags: if modrm.group <= 5 {
                            mul_flags()
                        } else {
                            div_flags()
                        },
                        control: ControlFlow::Next,
                        stack: StackEffect::None,
                    })
                }
                _ => Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "F6/F7 group",
                    "group /1 is not in this subset",
                )),
            }
        }
        0xfe | 0xff => {
            let modrm = read_modrm(
                reader,
                prefixes,
                ext,
                if opcode == 0xfe {
                    Width::Byte
                } else {
                    int_width
                },
            )?;
            let width = if opcode == 0xfe {
                Width::Byte
            } else {
                int_width
            };
            if prefixes.operand_override && matches!(modrm.group, 2 | 4) {
                return Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "FE/FF group",
                    "the 16-bit indirect call/jump form is not supported",
                ));
            }
            match modrm.group {
                0 | 1 => {
                    let operation = if modrm.group == 0 {
                        Operation::Inc
                    } else {
                        Operation::Dec
                    };
                    Ok(Parts {
                        operation,
                        operands: ops(&[access(
                            rm_gpr(modrm.rm, width, rex_present),
                            MemoryAccess::ReadWrite,
                        )]),
                        flags: inc_dec_flags(),
                        control: ControlFlow::Next,
                        stack: StackEffect::None,
                    })
                }
                2 => Ok(Parts {
                    operation: Operation::Call,
                    operands: ops(&[access(
                        rm_gpr(modrm.rm, Width::Qword, rex_present),
                        MemoryAccess::Read,
                    )]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::IndirectCall,
                    stack: StackEffect::Call { bytes: 8 },
                }),
                4 => Ok(Parts {
                    operation: Operation::Jmp,
                    operands: ops(&[access(
                        rm_gpr(modrm.rm, Width::Qword, rex_present),
                        MemoryAccess::Read,
                    )]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::IndirectJump,
                    stack: StackEffect::None,
                }),
                6 => Ok(Parts {
                    operation: Operation::Push,
                    operands: ops(&[access(
                        rm_gpr(modrm.rm, stack_width, rex_present),
                        MemoryAccess::Read,
                    )]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::Push {
                        bytes: stack_width.bytes(),
                    },
                }),
                _ => Err(unsupported(
                    reader,
                    OpcodeMap::OneByte,
                    opcode,
                    "FE/FF group",
                    "far calls/jumps and reserved groups are not supported",
                )),
            }
        }
        0xfa | 0xfb => Err(privileged(
            reader,
            opcode,
            if opcode == 0xfa { "cli" } else { "sti" },
        )),
        0xe4..=0xe7 | 0xec..=0xef => Err(privileged(
            reader,
            opcode,
            if opcode & 4 == 0 { "in" } else { "out" },
        )),
        0xea | 0x9a => Err(unsupported(
            reader,
            OpcodeMap::OneByte,
            opcode,
            "far control transfer",
            "far calls and jumps are not supported",
        )),
        0x60 | 0x61 | 0x82 | 0xd4 | 0xd5 | 0xd6 => {
            Err(invalid(reader, InvalidEncoding::InvalidOpcode))
        }
        _ => Err(unsupported(
            reader,
            OpcodeMap::OneByte,
            opcode,
            "one-byte opcode",
            "opcode is not in the documented subset",
        )),
    }
}

fn shift_operation(group: u8) -> Option<Operation> {
    Some(match group {
        0 => Operation::Rol,
        1 => Operation::Ror,
        4 | 6 => Operation::Shl,
        5 => Operation::Shr,
        7 => Operation::Sar,
        _ => return None,
    })
}

fn decode_two_byte(
    reader: &mut Reader<'_>,
    prefixes: &Prefixes,
    opcode: u8,
) -> Result<Parts, DecodeError> {
    let ext = prefixes.ext();
    let rex_present = prefixes.rex.is_some();
    let int_width = prefixes.int_width();

    match opcode {
        0x0b => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "UD2")?;
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "UD2",
                    "the operand-size prefix is not valid",
                ));
            }
            Ok(Parts {
                operation: Operation::Int3,
                operands: Operands::empty(),
                flags: FlagEffects::none(),
                control: ControlFlow::Trap(TrapKind::InvalidOpcode),
                stack: StackEffect::None,
            })
        }
        0x05 => Err(unsupported(
            reader,
            OpcodeMap::TwoByte,
            opcode,
            "system call",
            "SYSCALL is not in this subset",
        )),
        0x07 => Err(privileged(reader, opcode, "sysret")),
        0x20..=0x23 => Err(privileged(
            reader,
            opcode,
            "mov to/from control or debug register",
        )),
        0x30 => Err(privileged(reader, opcode, "wrmsr")),
        0x32 => Err(privileged(reader, opcode, "rdmsr")),
        0x34 => Err(unsupported(
            reader,
            OpcodeMap::TwoByte,
            opcode,
            "system call",
            "SYSENTER is not in this subset",
        )),
        0x35 => Err(privileged(reader, opcode, "sysexit")),
        0x1f => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "NOP")?;
            let modrm = read_modrm(reader, prefixes, ext, int_width)?;
            if modrm.group != 0 {
                return Err(invalid(reader, InvalidEncoding::UnexpectedOperand));
            }
            Ok(Parts {
                operation: Operation::Nop,
                operands: ops(&[Operand::Memory(MemoryOperand {
                    access: MemoryAccess::None,
                    ..match modrm.rm {
                        Rm::Memory(memory) => memory,
                        Rm::Register(_) => {
                            return Err(invalid(reader, InvalidEncoding::UnexpectedOperand));
                        }
                    }
                })]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x18 => Err(unsupported(
            reader,
            OpcodeMap::TwoByte,
            opcode,
            "prefetch",
            "prefetch hints are not in this subset",
        )),
        0x31 => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "RDTSC")?;
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "RDTSC",
                    "the operand-size prefix is not valid",
                ));
            }
            Ok(Parts {
                operation: Operation::Rdtsc,
                operands: Operands::empty(),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xa2 => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "CPUID")?;
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "CPUID",
                    "the operand-size prefix is not valid",
                ));
            }
            Ok(Parts {
                operation: Operation::Cpuid,
                operands: Operands::empty(),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x10 | 0x11 | 0x28 | 0x29 | 0x6f | 0x7f => {
            if prefixes.repeat != RepeatPrefix::None && prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "SSE move",
                    "66 cannot be combined with F2/F3 on this form",
                ));
            }
            if matches!(opcode, 0x28 | 0x29) {
                reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "SSE move")?;
            }
            let (simd, memory_width) = match (opcode, prefixes.repeat, prefixes.operand_override) {
                (0x10 | 0x11, RepeatPrefix::Rep, _) => (SimdOp::Movss, Width::Dword),
                (0x10 | 0x11, RepeatPrefix::Repne, _) => (SimdOp::Movsd, Width::Qword),
                (0x10 | 0x11, _, true) => (SimdOp::Movupd, Width::Xmmword),
                (0x10 | 0x11, _, false) => (SimdOp::Movups, Width::Xmmword),
                (0x28 | 0x29, _, true) => (SimdOp::Movapd, Width::Xmmword),
                (0x28 | 0x29, _, false) => (SimdOp::Movaps, Width::Xmmword),
                (0x6f | 0x7f, RepeatPrefix::Rep, _) => (SimdOp::Movdqu, Width::Xmmword),
                (0x6f | 0x7f, _, true) => (SimdOp::Movdqa, Width::Xmmword),
                _ => {
                    return Err(unsupported(
                        reader,
                        OpcodeMap::TwoByte,
                        opcode,
                        "SSE move",
                        "prefix combination is not supported",
                    ));
                }
            };
            let modrm = read_modrm(reader, prefixes, ext, memory_width)?;
            let register = xmm_operand(modrm.reg);
            let rm = rm_xmm(modrm.rm);
            let (destination, source) = if matches!(opcode, 0x11 | 0x29 | 0x7f) {
                (rm, register)
            } else {
                (register, rm)
            };
            Ok(Parts {
                operation: Operation::Simd(simd),
                operands: ops(&[
                    access(destination, MemoryAccess::Write),
                    access(source, MemoryAccess::Read),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x6e | 0x7e => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "MOVD/MOVQ")?;
            if !prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "MOVD/MOVQ",
                    "66 prefix is required",
                ));
            }
            let width = if rex_present && prefixes.rex.is_some_and(|rex| rex & 0x08 != 0) {
                Width::Qword
            } else {
                Width::Dword
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let simd = if width == Width::Qword {
                SimdOp::Movq
            } else {
                SimdOp::Movd
            };
            let (destination, source) = if opcode == 0x6e {
                (xmm_operand(modrm.reg), rm_gpr(modrm.rm, width, rex_present))
            } else {
                (rm_gpr(modrm.rm, width, rex_present), xmm_operand(modrm.reg))
            };
            Ok(Parts {
                operation: Operation::Simd(simd),
                operands: ops(&[
                    access(destination, MemoryAccess::Write),
                    access(source, MemoryAccess::Read),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x58 | 0x59 | 0x5c | 0x5e | 0x51 => {
            let Some((simd, memory_width)) = sse_arithmetic(opcode, prefixes) else {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "SSE arithmetic",
                    "prefix combination is not supported",
                ));
            };
            let modrm = read_modrm(reader, prefixes, ext, memory_width)?;
            let destination = xmm_operand(modrm.reg);
            let source = access(rm_xmm(modrm.rm), MemoryAccess::Read);
            Ok(Parts {
                operation: Operation::Simd(simd),
                operands: ops(&[destination, source]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x54..=0x57 => {
            let simd = match (opcode, prefixes.operand_override) {
                (0x54, false) => SimdOp::Andps,
                (0x54, true) => SimdOp::Andpd,
                (0x55, false) => SimdOp::Andnps,
                (0x55, true) => SimdOp::Andnpd,
                (0x56, false) => SimdOp::Orps,
                (0x56, true) => SimdOp::Orpd,
                (0x57, false) => SimdOp::Xorps,
                (0x57, true) => SimdOp::Xorpd,
                _ => unreachable!(),
            };
            if prefixes.repeat != RepeatPrefix::None {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "SSE logical",
                    "F2/F3 are not valid on this form",
                ));
            }
            let modrm = read_modrm(reader, prefixes, ext, Width::Xmmword)?;
            Ok(Parts {
                operation: Operation::Simd(simd),
                operands: ops(&[
                    xmm_operand(modrm.reg),
                    access(rm_xmm(modrm.rm), MemoryAccess::Read),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x2e | 0x2f => {
            let simd = match (opcode, prefixes.operand_override) {
                (0x2e, false) => SimdOp::Ucomiss,
                (0x2e, true) => SimdOp::Ucomisd,
                (0x2f, false) => SimdOp::Comiss,
                (0x2f, true) => SimdOp::Comisd,
                _ => unreachable!(),
            };
            if prefixes.repeat != RepeatPrefix::None {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "SSE compare",
                    "F2/F3 are not valid on this form",
                ));
            }
            let memory_width = if prefixes.operand_override {
                Width::Qword
            } else {
                Width::Dword
            };
            let modrm = read_modrm(reader, prefixes, ext, memory_width)?;
            Ok(Parts {
                operation: Operation::Simd(simd),
                operands: ops(&[
                    xmm_operand(modrm.reg),
                    access(rm_xmm(modrm.rm), MemoryAccess::Read),
                ]),
                flags: FlagEffects {
                    read: FlagSet::EMPTY,
                    written: FlagSet::CF.union(FlagSet::PF).union(FlagSet::ZF),
                    undefined: FlagSet::AF.union(FlagSet::OF).union(FlagSet::SF),
                },
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x70 => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "PSHUFD")?;
            if !prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "PSHUFD",
                    "66 prefix is required",
                ));
            }
            let modrm = read_modrm(reader, prefixes, ext, Width::Xmmword)?;
            let immediate =
                Operand::Immediate(Immediate::unsigned(u64::from(reader.byte()?), Width::Byte));
            Ok(Parts {
                operation: Operation::Simd(SimdOp::Pshufd),
                operands: ops(&[
                    xmm_operand(modrm.reg),
                    access(rm_xmm(modrm.rm), MemoryAccess::Read),
                    immediate,
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xd7 => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "PMOVMSKB")?;
            if !prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "PMOVMSKB",
                    "66 prefix is required",
                ));
            }
            let modrm = read_modrm(reader, prefixes, ext, Width::Xmmword)?;
            let Rm::Register(source) = modrm.rm else {
                return Err(invalid(reader, InvalidEncoding::UnexpectedOperand));
            };
            Ok(Parts {
                operation: Operation::Simd(SimdOp::Pmovmskb),
                operands: ops(&[gpr_operand(modrm.reg, Width::Dword), xmm_operand(source)]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xdb | 0xdf | 0xeb | 0xef | 0xfc | 0xfd | 0xfe | 0xd4 | 0xf8 | 0xf9 | 0xfa | 0xfb
        | 0x74 | 0x75 | 0x76 | 0x64 | 0x65 | 0x66 => {
            let Some(simd) = simd_integer(opcode) else {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "SSE integer",
                    "opcode is not in the documented subset",
                ));
            };
            if !prefixes.operand_override || prefixes.repeat != RepeatPrefix::None {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "SSE integer",
                    "the 66 prefix is required and F2/F3 are not valid",
                ));
            }
            let modrm = read_modrm(reader, prefixes, ext, Width::Xmmword)?;
            Ok(Parts {
                operation: Operation::Simd(simd),
                operands: ops(&[
                    xmm_operand(modrm.reg),
                    access(rm_xmm(modrm.rm), MemoryAccess::Read),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x40..=0x4f => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "CMOV")?;
            let condition = Condition::from_low_nibble(opcode & 0x0f);
            let modrm = read_modrm(reader, prefixes, ext, int_width)?;
            Ok(Parts {
                operation: Operation::Cmov(condition),
                operands: ops(&[
                    access(gpr_operand(modrm.reg, int_width), MemoryAccess::Write),
                    access(rm_gpr(modrm.rm, int_width, rex_present), MemoryAccess::Read),
                ]),
                flags: condition_flags(condition),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0x80..=0x8f => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "Jcc",
                    "the 16-bit relative form is not supported",
                ));
            }
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "Jcc")?;
            let condition = Condition::from_low_nibble(opcode & 0x0f);
            let displacement = i64::from(reader.i32()?);
            let target = reader.address().wrapping_add(displacement as u64);
            Ok(Parts {
                operation: Operation::Jcc(condition),
                operands: ops(&[Operand::Immediate(Immediate::signed(
                    displacement,
                    Width::Dword,
                ))]),
                flags: condition_flags(condition),
                control: ControlFlow::ConditionalJump {
                    condition,
                    target,
                    displacement,
                },
                stack: StackEffect::None,
            })
        }
        0x90..=0x9f => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "SETcc",
                    "the operand-size prefix is not valid",
                ));
            }
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "SETcc")?;
            let condition = Condition::from_low_nibble(opcode & 0x0f);
            let modrm = read_modrm(reader, prefixes, ext, Width::Byte)?;
            if modrm.group != 0 {
                return Err(invalid(reader, InvalidEncoding::UnexpectedOperand));
            }
            Ok(Parts {
                operation: Operation::Setcc(condition),
                operands: ops(&[access(
                    rm_gpr(modrm.rm, Width::Byte, rex_present),
                    MemoryAccess::Write,
                )]),
                flags: condition_flags(condition),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xb0 | 0xb1 => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "CMPXCHG")?;
            let width = if opcode == 0xb0 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            Ok(Parts {
                operation: Operation::Cmpxchg,
                operands: ops(&[
                    access(
                        rm_gpr(modrm.rm, width, rex_present),
                        MemoryAccess::ReadWrite,
                    ),
                    access(reg_gpr(modrm.reg, width, rex_present), MemoryAccess::Read),
                ]),
                flags: arithmetic_flags(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xc0 | 0xc1 => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "XADD")?;
            let width = if opcode == 0xc0 {
                Width::Byte
            } else {
                int_width
            };
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            Ok(Parts {
                operation: Operation::Xadd,
                operands: ops(&[
                    access(
                        rm_gpr(modrm.rm, width, rex_present),
                        MemoryAccess::ReadWrite,
                    ),
                    access(
                        reg_gpr(modrm.reg, width, rex_present),
                        MemoryAccess::ReadWrite,
                    ),
                ]),
                flags: arithmetic_flags(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xaf => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "IMUL")?;
            let modrm = read_modrm(reader, prefixes, ext, int_width)?;
            Ok(Parts {
                operation: Operation::Imul,
                operands: ops(&[
                    access(gpr_operand(modrm.reg, int_width), MemoryAccess::ReadWrite),
                    access(rm_gpr(modrm.rm, int_width, rex_present), MemoryAccess::Read),
                ]),
                flags: mul_flags(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xb6 | 0xb7 | 0xbe | 0xbf => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "MOVZX/MOVSX")?;
            let source_width = if matches!(opcode, 0xb6 | 0xbe) {
                Width::Byte
            } else {
                Width::Word
            };
            let operation = if matches!(opcode, 0xb6 | 0xb7) {
                Operation::Movzx
            } else {
                Operation::Movsx
            };
            let modrm = read_modrm(reader, prefixes, ext, source_width)?;
            Ok(Parts {
                operation,
                operands: ops(&[
                    access(gpr_operand(modrm.reg, int_width), MemoryAccess::Write),
                    access(
                        rm_gpr(modrm.rm, source_width, rex_present),
                        MemoryAccess::Read,
                    ),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xb8 | 0xbc | 0xbd => {
            let operation = match (opcode, prefixes.repeat) {
                (0xb8, RepeatPrefix::Rep) => Operation::Popcnt,
                (0xbc, RepeatPrefix::Rep) => Operation::Lzcnt,
                (0xbd, RepeatPrefix::Rep) => Operation::Tzcnt,
                (0xbc, RepeatPrefix::None) => Operation::Bsf,
                (0xbd, RepeatPrefix::None) => Operation::Bsr,
                _ => {
                    return Err(unsupported(
                        reader,
                        OpcodeMap::TwoByte,
                        opcode,
                        "bit count",
                        "this prefix combination is not supported",
                    ));
                }
            };
            let modrm = read_modrm(reader, prefixes, ext, int_width)?;
            Ok(Parts {
                operation,
                operands: ops(&[
                    access(gpr_operand(modrm.reg, int_width), MemoryAccess::Write),
                    access(rm_gpr(modrm.rm, int_width, rex_present), MemoryAccess::Read),
                ]),
                flags: match operation {
                    Operation::Popcnt | Operation::Lzcnt | Operation::Tzcnt => {
                        FlagEffects::written(FlagSet::ARITHMETIC)
                    }
                    _ => FlagEffects {
                        read: FlagSet::EMPTY,
                        written: FlagSet::ZF,
                        undefined: FlagSet::CF
                            .union(FlagSet::PF)
                            .union(FlagSet::AF)
                            .union(FlagSet::SF)
                            .union(FlagSet::OF),
                    },
                },
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xc8..=0xcf => {
            if prefixes.operand_override {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "BSWAP",
                    "the 16-bit form is undefined",
                ));
            }
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "BSWAP")?;
            let index = (opcode & 7) | if ext.b { 8 } else { 0 };
            Ok(Parts {
                operation: Operation::Bswap,
                operands: ops(&[access(
                    gpr_operand(index, int_width),
                    MemoryAccess::ReadWrite,
                )]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xae => {
            reject_repeat_prefix(reader, prefixes, OpcodeMap::TwoByte, opcode, "0F AE group")?;
            let modrm = read_modrm(reader, prefixes, ext, Width::Byte)?;
            if prefixes.operand_override {
                let Rm::Memory(mut memory) = modrm.rm else {
                    return Err(unsupported(
                        reader,
                        OpcodeMap::TwoByte,
                        opcode,
                        "0F AE group",
                        "only CLWB with a memory operand is supported with the operand-size prefix",
                    ));
                };
                if modrm.group != 6 {
                    return Err(unsupported(
                        reader,
                        OpcodeMap::TwoByte,
                        opcode,
                        "0F AE group",
                        "only CLWB is supported with the operand-size prefix",
                    ));
                }
                // CLWB is a cache-maintenance hint; its effective address is not accessed.
                memory.access = MemoryAccess::None;
                return Ok(Parts {
                    operation: Operation::Nop,
                    operands: ops(&[Operand::Memory(memory)]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                });
            }
            let Rm::Register(index) = modrm.rm else {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "0F AE group",
                    "only LFENCE, MFENCE and SFENCE are supported",
                ));
            };
            if index != 0 || !(5..=7).contains(&modrm.group) {
                return Err(unsupported(
                    reader,
                    OpcodeMap::TwoByte,
                    opcode,
                    "0F AE group",
                    "only LFENCE, MFENCE and SFENCE are supported",
                ));
            }
            let fence = match modrm.group {
                5 => FenceKind::Load,
                6 => FenceKind::Full,
                7 => FenceKind::Store,
                _ => unreachable!(),
            };
            Ok(Parts {
                operation: Operation::Fence(fence),
                operands: Operands::empty(),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        _ => Err(unsupported(
            reader,
            OpcodeMap::TwoByte,
            opcode,
            "two-byte opcode",
            "opcode is not in the documented subset",
        )),
    }
}

fn sse_arithmetic(opcode: u8, prefixes: &Prefixes) -> Option<(SimdOp, Width)> {
    let scalar = prefixes.repeat != RepeatPrefix::None;
    if scalar && prefixes.operand_override {
        return None;
    }
    let (base, memory_width) = match (prefixes.repeat, prefixes.operand_override) {
        (RepeatPrefix::None, false) => (0, Width::Xmmword),
        (RepeatPrefix::None, true) => (1, Width::Xmmword),
        (RepeatPrefix::Rep, _) => (2, Width::Dword),
        (RepeatPrefix::Repne, _) => (3, Width::Qword),
    };
    let operation = match (opcode, base) {
        (0x58, 0) => SimdOp::Addps,
        (0x58, 1) => SimdOp::Addpd,
        (0x58, 2) => SimdOp::Addss,
        (0x58, 3) => SimdOp::Addsd,
        (0x59, 0) => SimdOp::Mulps,
        (0x59, 1) => SimdOp::Mulpd,
        (0x59, 2) => SimdOp::Mulss,
        (0x59, 3) => SimdOp::Mulsd,
        (0x5c, 0) => SimdOp::Subps,
        (0x5c, 1) => SimdOp::Subpd,
        (0x5c, 2) => SimdOp::Subss,
        (0x5c, 3) => SimdOp::Subsd,
        (0x5e, 0) => SimdOp::Divps,
        (0x5e, 1) => SimdOp::Divpd,
        (0x5e, 2) => SimdOp::Divss,
        (0x5e, 3) => SimdOp::Divsd,
        (0x51, 0) => SimdOp::Sqrtps,
        (0x51, 1) => SimdOp::Sqrtpd,
        (0x51, 2) => SimdOp::Sqrtss,
        (0x51, 3) => SimdOp::Sqrtsd,
        _ => return None,
    };
    Some((operation, memory_width))
}

fn simd_integer(opcode: u8) -> Option<SimdOp> {
    Some(match opcode {
        0xdb => SimdOp::Pand,
        0xdf => SimdOp::Pandn,
        0xeb => SimdOp::Por,
        0xef => SimdOp::Pxor,
        0xfc => SimdOp::Paddb,
        0xfd => SimdOp::Paddw,
        0xfe => SimdOp::Paddd,
        0xd4 => SimdOp::Paddq,
        0xf8 => SimdOp::Psubb,
        0xf9 => SimdOp::Psubw,
        0xfa => SimdOp::Psubd,
        0xfb => SimdOp::Psubq,
        0x74 => SimdOp::Pcmpeqb,
        0x75 => SimdOp::Pcmpeqw,
        0x76 => SimdOp::Pcmpeqd,
        0x64 => SimdOp::Pcmpgtb,
        0x65 => SimdOp::Pcmpgtw,
        0x66 => SimdOp::Pcmpgtd,
        _ => return None,
    })
}

fn decode_three_byte_38(
    reader: &mut Reader<'_>,
    prefixes: &Prefixes,
    opcode: u8,
) -> Result<Parts, DecodeError> {
    let ext = prefixes.ext();
    match opcode {
        0x00 => {
            if !prefixes.operand_override || prefixes.repeat != RepeatPrefix::None {
                return Err(unsupported(
                    reader,
                    OpcodeMap::ThreeByte38,
                    opcode,
                    "PSHUFB",
                    "66 prefix is required",
                ));
            }
            let modrm = read_modrm(reader, prefixes, ext, Width::Xmmword)?;
            Ok(Parts {
                operation: Operation::Simd(SimdOp::Pshufb),
                operands: ops(&[
                    xmm_operand(modrm.reg),
                    access(rm_xmm(modrm.rm), MemoryAccess::Read),
                ]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        0xf0 | 0xf1 => {
            if prefixes.repeat != RepeatPrefix::None {
                return Err(unsupported(
                    reader,
                    OpcodeMap::ThreeByte38,
                    opcode,
                    "MOVBE",
                    "F2/F3 are not valid on MOVBE",
                ));
            }
            let width = prefixes.int_width();
            let modrm = read_modrm(reader, prefixes, ext, width)?;
            let Rm::Memory(memory) = modrm.rm else {
                return Err(invalid(reader, InvalidEncoding::UnexpectedOperand));
            };
            let register = gpr_operand(modrm.reg, width);
            let (destination, source) = if opcode == 0xf0 {
                (
                    register,
                    Operand::Memory(MemoryOperand {
                        access: MemoryAccess::Read,
                        ..memory
                    }),
                )
            } else {
                (
                    Operand::Memory(MemoryOperand {
                        access: MemoryAccess::Write,
                        ..memory
                    }),
                    register,
                )
            };
            Ok(Parts {
                operation: Operation::Movbe,
                operands: ops(&[destination, source]),
                flags: FlagEffects::none(),
                control: ControlFlow::Next,
                stack: StackEffect::None,
            })
        }
        _ => Err(unsupported(
            reader,
            OpcodeMap::ThreeByte38,
            opcode,
            "0F 38 opcode",
            "opcode is not in the documented subset",
        )),
    }
}

fn decode_vex(
    reader: &mut Reader<'_>,
    prefixes: &Prefixes,
    map: OpcodeMap,
    opcode: u8,
    vex: Vex,
) -> Result<Parts, DecodeError> {
    let ext = Ext {
        r: vex.r,
        x: vex.x,
        b: vex.b,
    };
    let vector_width = if vex.l {
        Width::Ymmword
    } else {
        Width::Xmmword
    };
    let vector_register = |index: u8| -> Operand {
        if vex.l {
            ymm_operand(index)
        } else {
            xmm_operand(index)
        }
    };

    match map {
        OpcodeMap::TwoByte => match opcode {
            0x77 => {
                if vex.vvvv != 0 || vex.l || vex.pp != 0 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                Ok(simple(Operation::Vex(VexOp::Vzeroupper), Operands::empty()))
            }
            0x10 | 0x11 => {
                let scalar_load = opcode == 0x10 && vex.pp >= 2;
                if vex.vvvv != 0 && !scalar_load {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let (operation, memory_width) = match vex.pp {
                    0 => (VexOp::Vmovups, vector_width),
                    1 => (VexOp::Vmovupd, vector_width),
                    2 => (VexOp::Vmovss, Width::Dword),
                    3 => (VexOp::Vmovsd, Width::Qword),
                    _ => unreachable!(),
                };
                if vex.pp >= 2 && vex.l {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let modrm = read_modrm(reader, prefixes, ext, memory_width)?;
                let register = if vex.pp >= 2 {
                    xmm_operand(modrm.reg)
                } else {
                    vector_register(modrm.reg)
                };
                let rm = if vex.pp >= 2 {
                    rm_xmm(modrm.rm)
                } else {
                    rm_vector(modrm.rm, vector_width)
                };
                if scalar_load {
                    return Ok(Parts {
                        operation: Operation::Vex(operation),
                        operands: ops(&[
                            xmm_operand(modrm.reg),
                            xmm_operand(vex.vvvv),
                            access(rm, MemoryAccess::Read),
                        ]),
                        flags: FlagEffects::none(),
                        control: ControlFlow::Next,
                        stack: StackEffect::None,
                    });
                }
                let (destination, source) = if opcode == 0x11 {
                    (rm, register)
                } else {
                    (register, rm)
                };
                Ok(Parts {
                    operation: Operation::Vex(operation),
                    operands: ops(&[
                        access(destination, MemoryAccess::Write),
                        access(source, MemoryAccess::Read),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0x28 | 0x29 => {
                if vex.vvvv != 0 || vex.pp > 1 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let operation = if vex.pp == 1 {
                    VexOp::Vmovapd
                } else {
                    VexOp::Vmovaps
                };
                let modrm = read_modrm(reader, prefixes, ext, vector_width)?;
                let register = vector_register(modrm.reg);
                let rm = rm_vector(modrm.rm, vector_width);
                let (destination, source) = if opcode == 0x29 {
                    (rm, register)
                } else {
                    (register, rm)
                };
                Ok(Parts {
                    operation: Operation::Vex(operation),
                    operands: ops(&[
                        access(destination, MemoryAccess::Write),
                        access(source, MemoryAccess::Read),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0x6f | 0x7f => {
                if vex.vvvv != 0 || !matches!(vex.pp, 1 | 2) {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let operation = if vex.pp == 2 {
                    VexOp::Vmovdqu
                } else {
                    VexOp::Vmovdqa
                };
                let modrm = read_modrm(reader, prefixes, ext, vector_width)?;
                let register = vector_register(modrm.reg);
                let rm = rm_vector(modrm.rm, vector_width);
                let (destination, source) = if opcode == 0x7f {
                    (rm, register)
                } else {
                    (register, rm)
                };
                Ok(Parts {
                    operation: Operation::Vex(operation),
                    operands: ops(&[
                        access(destination, MemoryAccess::Write),
                        access(source, MemoryAccess::Read),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0x58 | 0x59 | 0x5c | 0x5e => {
                let (operation, memory_width, scalar) = match vex.pp {
                    0 => (vex_arithmetic(opcode, 0), vector_width, false),
                    1 => (vex_arithmetic(opcode, 1), vector_width, false),
                    2 => (vex_arithmetic(opcode, 2), Width::Dword, true),
                    3 => (vex_arithmetic(opcode, 3), Width::Qword, true),
                    _ => unreachable!(),
                };
                if scalar && vex.l {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let modrm = read_modrm(reader, prefixes, ext, memory_width)?;
                let destination = if scalar {
                    xmm_operand(modrm.reg)
                } else {
                    vector_register(modrm.reg)
                };
                let source1 = if scalar {
                    xmm_operand(vex.vvvv)
                } else {
                    vector_register(vex.vvvv)
                };
                let source2 = if scalar {
                    rm_xmm(modrm.rm)
                } else {
                    rm_vector(modrm.rm, vector_width)
                };
                Ok(Parts {
                    operation: Operation::Vex(operation),
                    operands: ops(&[
                        destination,
                        access(source1, MemoryAccess::Read),
                        access(source2, MemoryAccess::Read),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0x51 => {
                if vex.vvvv != 0 || vex.pp > 1 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let operation = if vex.pp == 1 {
                    VexOp::Vsqrtpd
                } else {
                    VexOp::Vsqrtps
                };
                let modrm = read_modrm(reader, prefixes, ext, vector_width)?;
                Ok(Parts {
                    operation: Operation::Vex(operation),
                    operands: ops(&[
                        vector_register(modrm.reg),
                        access(rm_vector(modrm.rm, vector_width), MemoryAccess::Read),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0x54..=0x57 => {
                if vex.pp > 1 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let operation = match (opcode, vex.pp) {
                    (0x54, 0) => VexOp::Vandps,
                    (0x54, 1) => VexOp::Vandpd,
                    (0x55, 0) => VexOp::Vandnps,
                    (0x55, 1) => VexOp::Vandnpd,
                    (0x56, 0) => VexOp::Vorps,
                    (0x56, 1) => VexOp::Vorpd,
                    (0x57, 0) => VexOp::Vxorps,
                    (0x57, 1) => VexOp::Vxorpd,
                    _ => unreachable!(),
                };
                let modrm = read_modrm(reader, prefixes, ext, vector_width)?;
                Ok(Parts {
                    operation: Operation::Vex(operation),
                    operands: ops(&[
                        vector_register(modrm.reg),
                        vector_register(vex.vvvv),
                        access(rm_vector(modrm.rm, vector_width), MemoryAccess::Read),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0x2e | 0x2f => {
                if vex.vvvv != 0 || vex.pp > 1 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let operation = match (opcode, vex.pp) {
                    (0x2e, 0) => SimdOp::Ucomiss,
                    (0x2e, 1) => SimdOp::Ucomisd,
                    (0x2f, 0) => SimdOp::Comiss,
                    (0x2f, 1) => SimdOp::Comisd,
                    _ => unreachable!(),
                };
                let memory_width = if vex.pp == 1 {
                    Width::Qword
                } else {
                    Width::Dword
                };
                let modrm = read_modrm(reader, prefixes, ext, memory_width)?;
                Ok(Parts {
                    operation: Operation::Simd(operation),
                    operands: ops(&[
                        xmm_operand(modrm.reg),
                        access(rm_xmm(modrm.rm), MemoryAccess::Read),
                    ]),
                    flags: FlagEffects {
                        read: FlagSet::EMPTY,
                        written: FlagSet::CF.union(FlagSet::PF).union(FlagSet::ZF),
                        undefined: FlagSet::AF.union(FlagSet::OF).union(FlagSet::SF),
                    },
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0x70 => {
                if vex.vvvv != 0 || vex.pp != 1 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let modrm = read_modrm(reader, prefixes, ext, vector_width)?;
                let immediate = Immediate::unsigned(u64::from(reader.byte()?), Width::Byte);
                Ok(Parts {
                    operation: Operation::Vex(VexOp::Vpshufd),
                    operands: ops(&[
                        vector_register(modrm.reg),
                        access(rm_vector(modrm.rm, vector_width), MemoryAccess::Read),
                        Operand::Immediate(immediate),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0xd7 => {
                if vex.vvvv != 0 || vex.pp != 1 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let modrm = read_modrm(reader, prefixes, ext, vector_width)?;
                let Rm::Register(source) = modrm.rm else {
                    return Err(invalid(reader, InvalidEncoding::UnexpectedOperand));
                };
                Ok(Parts {
                    operation: Operation::Vex(VexOp::Vpmovmskb),
                    operands: ops(&[
                        gpr_operand(modrm.reg, Width::Dword),
                        if vex.l {
                            ymm_operand(source)
                        } else {
                            xmm_operand(source)
                        },
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            0x74 | 0x75 | 0x76 | 0x64 | 0x65 | 0x66 | 0xdb | 0xdf | 0xeb | 0xef | 0xfc | 0xfd
            | 0xfe | 0xd4 | 0xf8 | 0xf9 | 0xfa | 0xfb => {
                if vex.pp != 1 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let Some(operation) = vex_integer(opcode) else {
                    return Err(unsupported(
                        reader,
                        map,
                        opcode,
                        "VEX integer",
                        "opcode is not in the documented subset",
                    ));
                };
                let modrm = read_modrm(reader, prefixes, ext, vector_width)?;
                Ok(Parts {
                    operation: Operation::Vex(operation),
                    operands: ops(&[
                        vector_register(modrm.reg),
                        vector_register(vex.vvvv),
                        access(rm_vector(modrm.rm, vector_width), MemoryAccess::Read),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            }
            _ => Err(unsupported(
                reader,
                map,
                opcode,
                "VEX two-byte opcode",
                "opcode is not in the documented VEX subset",
            )),
        },
        OpcodeMap::ThreeByte38 => {
            if opcode == 0x00 {
                if vex.pp != 1 {
                    return Err(invalid(reader, InvalidEncoding::BadVex));
                }
                let modrm = read_modrm(reader, prefixes, ext, vector_width)?;
                Ok(Parts {
                    operation: Operation::Vex(VexOp::Vpshufb),
                    operands: ops(&[
                        vector_register(modrm.reg),
                        vector_register(vex.vvvv),
                        access(rm_vector(modrm.rm, vector_width), MemoryAccess::Read),
                    ]),
                    flags: FlagEffects::none(),
                    control: ControlFlow::Next,
                    stack: StackEffect::None,
                })
            } else {
                Err(unsupported(
                    reader,
                    map,
                    opcode,
                    "VEX 0F 38 opcode",
                    "opcode is not in the documented VEX subset",
                ))
            }
        }
        OpcodeMap::ThreeByte3A => Err(unsupported(
            reader,
            map,
            opcode,
            "VEX 0F 3A opcode",
            "VEX 0F 3A forms are not in this subset",
        )),
        OpcodeMap::OneByte => Err(unsupported(
            reader,
            map,
            opcode,
            "VEX map",
            "invalid VEX map",
        )),
    }
}

fn vex_arithmetic(opcode: u8, base: u8) -> VexOp {
    match (opcode, base) {
        (0x58, 0) => VexOp::Vaddps,
        (0x58, 1) => VexOp::Vaddpd,
        (0x58, 2) => VexOp::Vaddss,
        (0x58, 3) => VexOp::Vaddsd,
        (0x59, 0) => VexOp::Vmulps,
        (0x59, 1) => VexOp::Vmulpd,
        (0x59, 2) => VexOp::Vmulss,
        (0x59, 3) => VexOp::Vmulsd,
        (0x5c, 0) => VexOp::Vsubps,
        (0x5c, 1) => VexOp::Vsubpd,
        (0x5c, 2) => VexOp::Vsubss,
        (0x5c, 3) => VexOp::Vsubsd,
        (0x5e, 0) => VexOp::Vdivps,
        (0x5e, 1) => VexOp::Vdivpd,
        (0x5e, 2) => VexOp::Vdivss,
        (0x5e, 3) => VexOp::Vdivsd,
        _ => VexOp::Vaddps,
    }
}

fn vex_integer(opcode: u8) -> Option<VexOp> {
    Some(match opcode {
        0x74 => VexOp::Vpcmpeqb,
        0x75 => VexOp::Vpcmpeqw,
        0x76 => VexOp::Vpcmpeqd,
        0x64 => VexOp::Vpcmpgtb,
        0x65 => VexOp::Vpcmpgtw,
        0x66 => VexOp::Vpcmpgtd,
        0xdb => VexOp::Vpand,
        0xdf => VexOp::Vpandn,
        0xeb => VexOp::Vpor,
        0xef => VexOp::Vpxor,
        0xfc => VexOp::Vpaddb,
        0xfd => VexOp::Vpaddw,
        0xfe => VexOp::Vpaddd,
        0xd4 => VexOp::Vpaddq,
        0xf8 => VexOp::Vpsubb,
        0xf9 => VexOp::Vpsubw,
        0xfa => VexOp::Vpsubd,
        0xfb => VexOp::Vpsubq,
        _ => return None,
    })
}
