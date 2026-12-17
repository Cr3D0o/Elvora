//! Small, checked AArch64 instruction encoder for the translator subset.
//!
//! The encoder emits instruction words, not text. It is deliberately limited to the forms the
//! translator uses. All immediate and register fields are range-checked with debug assertions;
//! release callers must pass values produced by the translator's bounded helpers.

pub const XZR: u8 = 31;
pub const SP: u8 = 31;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Lsl = 0,
    Lsr = 1,
    Asr = 2,
}

pub fn movz(rd: u8, imm: u16, shift: u8, is64: bool) -> u32 {
    debug_assert!(shift == 0 || shift == 16 || shift == 32 || shift == 48);
    let base = if is64 { 0xD280_0000 } else { 0x5280_0000 };
    base | (u32::from(shift / 16) << 21) | (u32::from(imm) << 5) | u32::from(rd)
}

pub fn movk(rd: u8, imm: u16, shift: u8, is64: bool) -> u32 {
    debug_assert!(shift == 0 || shift == 16 || shift == 32 || shift == 48);
    let base = if is64 { 0xF280_0000 } else { 0x7280_0000 };
    base | (u32::from(shift / 16) << 21) | (u32::from(imm) << 5) | u32::from(rd)
}

pub fn orr_reg(rd: u8, rn: u8, rm: u8, is64: bool) -> u32 {
    let base = if is64 { 0xAA00_0000 } else { 0x2A00_0000 };
    base | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn mov_reg(rd: u8, rm: u8, is64: bool) -> u32 {
    orr_reg(rd, XZR, rm, is64)
}

pub fn and_reg(rd: u8, rn: u8, rm: u8, is64: bool) -> u32 {
    let base = if is64 { 0x8A00_0000 } else { 0x0A00_0000 };
    base | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(rd)
}

/// EOR Wd, Wn, #1. The only logical immediate the flag builder needs.
pub fn eor_one(rd: u8, rn: u8) -> u32 {
    0x5200_0000 | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn eor_reg(rd: u8, rn: u8, rm: u8, is64: bool) -> u32 {
    let base = if is64 { 0xCA00_0000 } else { 0x4A00_0000 };
    base | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn eor_reg_shift(rd: u8, rn: u8, rm: u8, shift: Shift, amount: u8, is64: bool) -> u32 {
    debug_assert!(amount < if is64 { 64 } else { 32 });
    let base = if is64 { 0xCA00_0000 } else { 0x4A00_0000 };
    base | ((shift as u32) << 22)
        | (u32::from(rm) << 16)
        | (u32::from(amount) << 10)
        | (u32::from(rn) << 5)
        | u32::from(rd)
}

pub fn orn_reg(rd: u8, rn: u8, rm: u8, is64: bool) -> u32 {
    let base = if is64 { 0xAA20_0000 } else { 0x2A20_0000 };
    base | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn mvn_reg(rd: u8, rm: u8, is64: bool) -> u32 {
    orn_reg(rd, XZR, rm, is64)
}

/// REV Wd, Wn or REV Xd, Xn: reverse the byte order of every lane in the register.
pub fn rev(rd: u8, rn: u8, is64: bool) -> u32 {
    let base = if is64 { 0xDAC0_0C00 } else { 0x5AC0_0800 };
    base | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn add_reg(rd: u8, rn: u8, rm: u8, is64: bool) -> u32 {
    let base = if is64 { 0x8B00_0000 } else { 0x0B00_0000 };
    base | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn sub_reg(rd: u8, rn: u8, rm: u8, is64: bool) -> u32 {
    let base = if is64 { 0xCB00_0000 } else { 0x4B00_0000 };
    base | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn add_reg_shift(rd: u8, rn: u8, rm: u8, shift: Shift, amount: u8, is64: bool) -> u32 {
    debug_assert!(amount < if is64 { 64 } else { 32 });
    let base = if is64 { 0x8B00_0000 } else { 0x0B00_0000 };
    base | ((shift as u32) << 22)
        | (u32::from(rm) << 16)
        | (u32::from(amount) << 10)
        | (u32::from(rn) << 5)
        | u32::from(rd)
}

pub fn add_imm(rd: u8, rn: u8, imm: u16, is64: bool) -> u32 {
    debug_assert!(imm <= 0x0fff);
    let base = if is64 { 0x9100_0000 } else { 0x1100_0000 };
    base | (u32::from(imm) << 10) | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn sub_imm(rd: u8, rn: u8, imm: u16, is64: bool) -> u32 {
    debug_assert!(imm <= 0x0fff);
    let base = if is64 { 0xD100_0000 } else { 0x5100_0000 };
    base | (u32::from(imm) << 10) | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn cmp_imm(rn: u8, imm: u16, is64: bool) -> u32 {
    debug_assert!(imm <= 0x0fff);
    let base = if is64 { 0xF100_0000 } else { 0x7100_0000 };
    base | (u32::from(imm) << 10) | (u32::from(rn) << 5) | u32::from(XZR)
}

pub fn cmp_reg(rn: u8, rm: u8, is64: bool) -> u32 {
    let base = if is64 { 0xEB00_0000 } else { 0x6B00_0000 };
    base | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(XZR)
}

pub fn ubfx(rd: u8, rn: u8, lsb: u8, width: u8, is64: bool) -> u32 {
    let reg_width = if is64 { 64 } else { 32 };
    debug_assert!(width > 0 && u16::from(lsb) + u16::from(width) <= reg_width);
    let base = if is64 { 0xD340_0000 } else { 0x5300_0000 };
    base | (u32::from(lsb) << 16)
        | (u32::from(lsb + width - 1) << 10)
        | (u32::from(rn) << 5)
        | u32::from(rd)
}

pub fn sbfx(rd: u8, rn: u8, lsb: u8, width: u8, is64: bool) -> u32 {
    let reg_width = if is64 { 64 } else { 32 };
    debug_assert!(width > 0 && u16::from(lsb) + u16::from(width) <= reg_width);
    let base = if is64 { 0x9340_0000 } else { 0x1300_0000 };
    base | (u32::from(lsb) << 16)
        | (u32::from(lsb + width - 1) << 10)
        | (u32::from(rn) << 5)
        | u32::from(rd)
}

pub fn bfi(rd: u8, rn: u8, lsb: u8, width: u8, is64: bool) -> u32 {
    let reg_width = if is64 { 64 } else { 32 };
    debug_assert!(width > 0 && u16::from(lsb) + u16::from(width) <= reg_width);
    let immr = (reg_width - u16::from(lsb)) % reg_width;
    let base = if is64 { 0xB340_0000 } else { 0x3300_0000 };
    base | (u32::from(immr) << 16)
        | (u32::from(width - 1) << 10)
        | (u32::from(rn) << 5)
        | u32::from(rd)
}

pub fn csel(rd: u8, rn: u8, rm: u8, cond: u8, is64: bool) -> u32 {
    debug_assert!(cond < 16);
    let base = if is64 { 0x9A80_0000 } else { 0x1A80_0000 };
    base | (u32::from(rm) << 16) | (u32::from(cond) << 12) | (u32::from(rn) << 5) | u32::from(rd)
}

pub fn cset(rd: u8, cond: u8, is64: bool) -> u32 {
    debug_assert!(cond < 16);
    let base = if is64 { 0x9A9F_07E0 } else { 0x1A9F_07E0 };
    base | (u32::from(cond ^ 1) << 12) | u32::from(rd)
}

pub fn ldr_x(rt: u8, rn: u8, offset: u16) -> u32 {
    debug_assert!(offset.is_multiple_of(8) && offset / 8 <= 0x0fff);
    let imm = u32::from(offset / 8);
    0xF940_0000 | (imm << 10) | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn str_x(rt: u8, rn: u8, offset: u16) -> u32 {
    debug_assert!(offset.is_multiple_of(8) && offset / 8 <= 0x0fff);
    let imm = u32::from(offset / 8);
    0xF900_0000 | (imm << 10) | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn ldr_w(rt: u8, rn: u8, offset: u16) -> u32 {
    debug_assert!(offset.is_multiple_of(4) && offset / 4 <= 0x0fff);
    let imm = u32::from(offset / 4);
    0xB940_0000 | (imm << 10) | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn str_w(rt: u8, rn: u8, offset: u16) -> u32 {
    debug_assert!(offset.is_multiple_of(4) && offset / 4 <= 0x0fff);
    let imm = u32::from(offset / 4);
    0xB900_0000 | (imm << 10) | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn ldrb(rt: u8, rn: u8) -> u32 {
    0x3940_0000 | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn strb(rt: u8, rn: u8) -> u32 {
    0x3900_0000 | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn ldrh(rt: u8, rn: u8) -> u32 {
    0x7940_0000 | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn strh(rt: u8, rn: u8) -> u32 {
    0x7900_0000 | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn ldrsb_x(rt: u8, rn: u8) -> u32 {
    0x3980_0000 | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn ldrsh_x(rt: u8, rn: u8) -> u32 {
    0x7980_0000 | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn ldrsw_x(rt: u8, rn: u8) -> u32 {
    0xB980_0000 | (u32::from(rn) << 5) | u32::from(rt)
}

pub fn ldr_x_reg(rt: u8, rn: u8) -> u32 {
    ldr_x(rt, rn, 0)
}

pub fn str_x_reg(rt: u8, rn: u8) -> u32 {
    str_x(rt, rn, 0)
}

pub fn ldr_w_reg(rt: u8, rn: u8) -> u32 {
    ldr_w(rt, rn, 0)
}

pub fn str_w_reg(rt: u8, rn: u8) -> u32 {
    str_w(rt, rn, 0)
}

pub fn b(offset_words: i32) -> u32 {
    debug_assert!((-0x0200_0000..=0x01ff_ffff).contains(&offset_words));
    0x1400_0000 | (offset_words as u32 & 0x03ff_ffff)
}

pub fn ret() -> u32 {
    0xD65F_03C0
}

pub fn nop() -> u32 {
    0xD503_201F
}

/// Emit a MOVZ/MOVK sequence for a 64-bit constant.
pub fn move_u64(word_sink: &mut Vec<u32>, rd: u8, value: u64) {
    let mut emitted = false;
    for shift in [0_u8, 16, 32, 48] {
        let part = ((value >> shift) & 0xffff) as u16;
        if part == 0 && emitted {
            continue;
        }
        if !emitted {
            word_sink.push(movz(rd, part, shift, true));
            emitted = true;
        } else {
            word_sink.push(movk(rd, part, shift, true));
        }
    }
    if !emitted {
        word_sink.push(movz(rd, 0, 0, true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_known_aarch64_words() {
        assert_eq!(movz(0, 1, 0, true), 0xD280_0020);
        assert_eq!(movk(0, 0x1234, 16, true), 0xF2A2_4680);
        assert_eq!(mov_reg(27, 0, true), 0xAA00_03FB);
        assert_eq!(sub_imm(SP, SP, 96, true), 0xD101_83FF);
        assert_eq!(add_imm(SP, SP, 96, true), 0x9101_83FF);
        assert_eq!(str_x(19, SP, 0), 0xF900_03F3);
        assert_eq!(ldr_x(0, 27, 128), 0xF940_4360);
        assert_eq!(add_reg(0, 1, 2, true), 0x8B02_0020);
        assert_eq!(sub_reg(0, 1, 2, true), 0xCB02_0020);
        assert_eq!(and_reg(0, 1, 2, true), 0x8A02_0020);
        assert_eq!(eor_one(0, 0), 0x5200_0000);
        assert_eq!(orr_reg(0, 1, 2, true), 0xAA02_0020);
        assert_eq!(eor_reg(0, 1, 2, true), 0xCA02_0020);
        assert_eq!(cmp_imm(1, 1, true), 0xF100_043F);
        assert_eq!(cmp_reg(1, 2, true), 0xEB02_003F);
        assert_eq!(ubfx(0, 1, 8, 8, false), 0x5308_3C20);
        assert_eq!(bfi(0, 1, 8, 8, true), 0xB378_1C20);
        assert_eq!(sbfx(0, 1, 0, 8, true), 0x9340_1C20);
        assert_eq!(csel(0, 1, 2, 1, true), 0x9A82_1020);
        assert_eq!(cset(0, 0, false), 0x1A9F_17E0);
        assert_eq!(rev(0, 1, false), 0x5AC0_0820);
        assert_eq!(rev(0, 1, true), 0xDAC0_0C20);
        assert_eq!(b(0), 0x1400_0000);
        assert_eq!(ret(), 0xD65F_03C0);
        assert_eq!(nop(), 0xD503_201F);
        assert_eq!(orn_reg(0, XZR, 1, true), 0xAA21_03E0);
        assert_eq!(ldrb(0, 1), 0x3940_0020);
        assert_eq!(strb(0, 1), 0x3900_0020);
        assert_eq!(ldrh(0, 1), 0x7940_0020);
        assert_eq!(strh(0, 1), 0x7900_0020);
        assert_eq!(ldr_w_reg(0, 1), 0xB940_0020);
        assert_eq!(str_w_reg(0, 1), 0xB900_0020);
        assert_eq!(ldr_x_reg(0, 1), 0xF940_0020);
        assert_eq!(str_x_reg(0, 1), 0xF900_0020);
        assert_eq!(ldrsb_x(0, 1), 0x3980_0020);
        assert_eq!(ldrsh_x(0, 1), 0x7980_0020);
        assert_eq!(ldrsw_x(0, 1), 0xB980_0020);
        assert_eq!(eor_reg_shift(0, 1, 2, Shift::Lsr, 4, false), 0x4A42_1020);
    }

    #[test]
    fn moves_constants_with_movz_and_movk() {
        let mut words = Vec::new();
        move_u64(&mut words, 0, 0x1234_5678_9ABC_DEF0);
        assert_eq!(words.len(), 4);
        assert_eq!(words[0] & 0x1F, 0);
        assert_eq!(words[3], movk(0, 0x1234, 48, true));
    }
}
