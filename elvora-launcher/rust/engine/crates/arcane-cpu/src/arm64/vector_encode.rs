//! Checked AArch64 Advanced SIMD encoders used by Part 8 lowering.
//!
//! The encoders emit instruction words, not text. They cover only the vector forms the SIMD
//! translator needs. Register numbers are vector numbers (`v0`..`v31`) except `umov_b`, whose
//! destination is a general-purpose `w` register. Every field is range-checked with debug
//! assertions, matching the scalar encoder style in `encode.rs`.

/// Element arrangement for integer SIMD operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VecSize {
    B16 = 0,
    H8 = 1,
    S4 = 2,
    D2 = 3,
}

/// Element arrangement for packed floating-point SIMD operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpSize {
    S4 = 0,
    D2 = 1,
}

fn reg(register: u8) -> u32 {
    debug_assert!(register < 32, "vector register must be v0..v31");
    u32::from(register)
}

fn size_bits(size: VecSize) -> u32 {
    (size as u32) << 22
}

fn fp_size_bits(size: FpSize) -> u32 {
    (size as u32) << 22
}

/// `LDR Qd, [Xn, #imm]` with a 16-byte scaled unsigned offset.
pub fn ldr_q(rt: u8, rn: u8, offset: u16) -> u32 {
    debug_assert!(offset.is_multiple_of(16) && offset / 16 <= 0x0fff);
    let imm = u32::from(offset / 16);
    0x3dc0_0000 | (imm << 10) | (reg(rn) << 5) | reg(rt)
}

/// `STR Qd, [Xn, #imm]` with a 16-byte scaled unsigned offset.
pub fn str_q(rt: u8, rn: u8, offset: u16) -> u32 {
    debug_assert!(offset.is_multiple_of(16) && offset / 16 <= 0x0fff);
    let imm = u32::from(offset / 16);
    0x3d80_0000 | (imm << 10) | (reg(rn) << 5) | reg(rt)
}

/// `ADD Vd.<T>, Vn.<T>, Vm.<T>` for 16b, 8h, 4s or 2d.
pub fn add_vec(rd: u8, rn: u8, rm: u8, size: VecSize) -> u32 {
    0x4e20_8400 | size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `SUB Vd.<T>, Vn.<T>, Vm.<T>` for 16b, 8h, 4s or 2d.
pub fn sub_vec(rd: u8, rn: u8, rm: u8, size: VecSize) -> u32 {
    0x6e20_8400 | size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `AND Vd.16b, Vn.16b, Vm.16b`.
pub fn and_vec(rd: u8, rn: u8, rm: u8) -> u32 {
    0x4e20_1c00 | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `ORR Vd.16b, Vn.16b, Vm.16b`.
pub fn orr_vec(rd: u8, rn: u8, rm: u8) -> u32 {
    0x4ea0_1c00 | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `EOR Vd.16b, Vn.16b, Vm.16b`.
pub fn eor_vec(rd: u8, rn: u8, rm: u8) -> u32 {
    0x6e20_1c00 | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `BIC Vd.16b, Vn.16b, Vm.16b`.
pub fn bic_vec(rd: u8, rn: u8, rm: u8) -> u32 {
    0x4e60_1c00 | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `MOV Vd.16b, Vn.16b` (an ORR of the source with itself).
pub fn mov_vec(rd: u8, rn: u8) -> u32 {
    orr_vec(rd, rn, rn)
}

/// `FADD Vd.<T>, Vn.<T>, Vm.<T>` for 4s or 2d.
pub fn fadd_vec(rd: u8, rn: u8, rm: u8, size: FpSize) -> u32 {
    0x4e20_d400 | fp_size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FSUB Vd.<T>, Vn.<T>, Vm.<T>` for 4s or 2d.
pub fn fsub_vec(rd: u8, rn: u8, rm: u8, size: FpSize) -> u32 {
    0x4ea0_d400 | fp_size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FMUL Vd.<T>, Vn.<T>, Vm.<T>` for 4s or 2d.
pub fn fmul_vec(rd: u8, rn: u8, rm: u8, size: FpSize) -> u32 {
    0x6e20_dc00 | fp_size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FDIV Vd.<T>, Vn.<T>, Vm.<T>` for 4s or 2d.
pub fn fdiv_vec(rd: u8, rn: u8, rm: u8, size: FpSize) -> u32 {
    0x6e20_fc00 | fp_size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FSQRT Vd.<T>, Vn.<T>` for 4s or 2d.
pub fn fsqrt_vec(rd: u8, rn: u8, size: FpSize) -> u32 {
    0x6ea1_f800 | fp_size_bits(size) | (reg(rn) << 5) | reg(rd)
}

/// `FADD Sd, Sn, Sm` or `FADD Dd, Dn, Dm`.
pub fn fadd_scalar(rd: u8, rn: u8, rm: u8, double: bool) -> u32 {
    let base = if double { 0x1e60_2800 } else { 0x1e20_2800 };
    base | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FSUB Sd, Sn, Sm` or `FSUB Dd, Dn, Dm`.
pub fn fsub_scalar(rd: u8, rn: u8, rm: u8, double: bool) -> u32 {
    let base = if double { 0x1e60_3800 } else { 0x1e20_3800 };
    base | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FMUL Sd, Sn, Sm` or `FMUL Dd, Dn, Dm`.
pub fn fmul_scalar(rd: u8, rn: u8, rm: u8, double: bool) -> u32 {
    let base = if double { 0x1e60_0800 } else { 0x1e20_0800 };
    base | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FDIV Sd, Sn, Sm` or `FDIV Dd, Dn, Dm`.
pub fn fdiv_scalar(rd: u8, rn: u8, rm: u8, double: bool) -> u32 {
    let base = if double { 0x1e60_1800 } else { 0x1e20_1800 };
    base | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FSQRT Sd, Sn` or `FSQRT Dd, Dn`.
pub fn fsqrt_scalar(rd: u8, rn: u8, double: bool) -> u32 {
    let base = if double { 0x1e61_c000 } else { 0x1e21_c000 };
    base | (reg(rn) << 5) | reg(rd)
}

/// `CMEQ Vd.<T>, Vn.<T>, Vm.<T>` for 16b, 8h or 4s.
pub fn cmeq_vec(rd: u8, rn: u8, rm: u8, size: VecSize) -> u32 {
    debug_assert!(
        size != VecSize::D2,
        "CMEQ vector D2 is not part of the supported set"
    );
    0x6e20_8e00 | size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `CMGT Vd.<T>, Vn.<T>, Vm.<T>` signed for 16b, 8h or 4s.
pub fn cmgt_signed_vec(rd: u8, rn: u8, rm: u8, size: VecSize) -> u32 {
    debug_assert!(
        size != VecSize::D2,
        "CMGT signed D2 is not part of the supported set"
    );
    0x4e20_3400 | size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `CMEQ Vd.<T>, Vn.<T>, #0` for 16b, 8h or 4s.
pub fn cmeq_zero_vec(rd: u8, rn: u8, size: VecSize) -> u32 {
    debug_assert!(
        size != VecSize::D2,
        "CMEQ #0 D2 is not part of the supported set"
    );
    0x4e20_9800 | size_bits(size) | (reg(rn) << 5) | reg(rd)
}

/// `CMLT Vd.<T>, Vn.<T>, #0` signed for 16b, 8h or 4s.
pub fn cmlt_zero_vec(rd: u8, rn: u8, size: VecSize) -> u32 {
    debug_assert!(
        size != VecSize::D2,
        "CMLT #0 D2 is not part of the supported set"
    );
    0x4e20_a800 | size_bits(size) | (reg(rn) << 5) | reg(rd)
}

/// `FCMEQ Vd.<T>, Vn.<T>, Vm.<T>` for 4s or 2d.
pub fn fcmeq_vec(rd: u8, rn: u8, rm: u8, size: FpSize) -> u32 {
    0x4e20_e400 | fp_size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `FCMGT Vd.<T>, Vn.<T>, Vm.<T>` for 4s or 2d.
pub fn fcmgt_vec(rd: u8, rn: u8, rm: u8, size: FpSize) -> u32 {
    0x6ea0_e400 | fp_size_bits(size) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `TBL Vd.16b, {Vn.16b}, Vm.16b` with one source table.
pub fn tbl1_16b(rd: u8, rn: u8, rm: u8) -> u32 {
    0x4e00_0000 | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `UMOV Wd, Vn.B[lane]`.
pub fn umov_b(rd: u8, rn: u8, lane: u8) -> u32 {
    debug_assert!(lane < 16, "byte lane must be 0..15");
    0x0e01_3c00 | (u32::from(lane) << 17) | (reg(rn) << 5) | reg(rd)
}

/// `MOVI Vd.16b, #0`.
pub fn movi_zero_16b(rd: u8) -> u32 {
    0x4f00_e400 | reg(rd)
}

/// `ZIP1 Vd.16b, Vn.16b, Vm.16b`.
pub fn zip1_16b(rd: u8, rn: u8, rm: u8) -> u32 {
    0x4e00_3800 | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `ZIP2 Vd.16b, Vn.16b, Vm.16b`.
pub fn zip2_16b(rd: u8, rn: u8, rm: u8) -> u32 {
    0x4e00_7800 | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `UZP1 Vd.16b, Vn.16b, Vm.16b`.
pub fn uzp1_16b(rd: u8, rn: u8, rm: u8) -> u32 {
    0x4e00_1800 | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `EXT Vd.16b, Vn.16b, Vm.16b, #imm4`.
pub fn ext_16b(rd: u8, rn: u8, rm: u8, imm: u8) -> u32 {
    debug_assert!(imm < 16, "EXT byte immediate must be 0..15");
    0x6e00_0000 | (u32::from(imm) << 11) | (reg(rm) << 16) | (reg(rn) << 5) | reg(rd)
}

/// `STP XZR, XZR, [Xn, #imm]` with an 8-byte scaled unsigned offset.
pub fn stp_xzr_xzr(rn: u8, offset: u16) -> u32 {
    debug_assert!(offset.is_multiple_of(8) && offset / 8 <= 0x7f);
    let imm7 = u32::from(offset / 8);
    0xa900_0000 | (imm7 << 15) | (31 << 10) | (reg(rn) << 5) | 31
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_vector_memory_operations() {
        assert_eq!(ldr_q(16, 27, 160), 0x3dc0_2b70);
        assert_eq!(str_q(16, 27, 160), 0x3d80_2b70);
        assert_eq!(ldr_q(0, 2, 0), 0x3dc0_0040);
        assert_eq!(str_q(0, 2, 16), 0x3d80_0440);
        assert_eq!(stp_xzr_xzr(27, 416), 0xa91a_7f7f);
        assert_eq!(stp_xzr_xzr(27, 0), 0xa900_7f7f);
    }

    #[test]
    fn encodes_integer_arithmetic() {
        assert_eq!(add_vec(16, 17, 18, VecSize::B16), 0x4e32_8630);
        assert_eq!(add_vec(16, 17, 18, VecSize::H8), 0x4e72_8630);
        assert_eq!(add_vec(16, 17, 18, VecSize::S4), 0x4eb2_8630);
        assert_eq!(add_vec(16, 17, 18, VecSize::D2), 0x4ef2_8630);
        assert_eq!(sub_vec(16, 17, 18, VecSize::B16), 0x6e32_8630);
    }

    #[test]
    fn encodes_bitwise_operations() {
        assert_eq!(and_vec(16, 17, 18), 0x4e32_1e30);
        assert_eq!(orr_vec(16, 17, 18), 0x4eb2_1e30);
        assert_eq!(eor_vec(16, 17, 18), 0x6e32_1e30);
        assert_eq!(bic_vec(16, 17, 18), 0x4e72_1e30);
        assert_eq!(mov_vec(16, 17), 0x4eb1_1e30);
    }

    #[test]
    fn encodes_packed_floating_point() {
        assert_eq!(fadd_vec(16, 17, 18, FpSize::S4), 0x4e32_d630);
        assert_eq!(fadd_vec(16, 17, 18, FpSize::D2), 0x4e72_d630);
        assert_eq!(fsub_vec(16, 17, 18, FpSize::S4), 0x4eb2_d630);
        assert_eq!(fsub_vec(16, 17, 18, FpSize::D2), 0x4ef2_d630);
        assert_eq!(fmul_vec(16, 17, 18, FpSize::S4), 0x6e32_de30);
        assert_eq!(fdiv_vec(16, 17, 18, FpSize::S4), 0x6e32_fe30);
        assert_eq!(fsqrt_vec(16, 17, FpSize::S4), 0x6ea1_fa30);
        assert_eq!(fsqrt_vec(16, 17, FpSize::D2), 0x6ee1_fa30);
    }

    #[test]
    fn encodes_scalar_floating_point() {
        assert_eq!(fadd_scalar(16, 17, 18, false), 0x1e32_2a30);
        assert_eq!(fadd_scalar(16, 17, 18, true), 0x1e72_2a30);
        assert_eq!(fsub_scalar(16, 17, 18, false), 0x1e32_3a30);
        assert_eq!(fsub_scalar(16, 17, 18, true), 0x1e72_3a30);
        assert_eq!(fmul_scalar(16, 17, 18, false), 0x1e32_0a30);
        assert_eq!(fmul_scalar(16, 17, 18, true), 0x1e72_0a30);
        assert_eq!(fdiv_scalar(16, 17, 18, false), 0x1e32_1a30);
        assert_eq!(fdiv_scalar(16, 17, 18, true), 0x1e72_1a30);
        assert_eq!(fsqrt_scalar(16, 17, false), 0x1e21_c230);
        assert_eq!(fsqrt_scalar(16, 17, true), 0x1e61_c230);
    }

    #[test]
    fn encodes_comparisons() {
        assert_eq!(cmeq_vec(16, 17, 18, VecSize::B16), 0x6e32_8e30);
        assert_eq!(cmeq_vec(16, 17, 18, VecSize::H8), 0x6e72_8e30);
        assert_eq!(cmeq_vec(16, 17, 18, VecSize::S4), 0x6eb2_8e30);
        assert_eq!(cmgt_signed_vec(16, 17, 18, VecSize::B16), 0x4e32_3630);
        assert_eq!(cmgt_signed_vec(16, 17, 18, VecSize::H8), 0x4e72_3630);
        assert_eq!(cmgt_signed_vec(16, 17, 18, VecSize::S4), 0x4eb2_3630);
        assert_eq!(cmeq_zero_vec(16, 17, VecSize::B16), 0x4e20_9a30);
        assert_eq!(cmeq_zero_vec(16, 17, VecSize::H8), 0x4e60_9a30);
        assert_eq!(cmeq_zero_vec(16, 17, VecSize::S4), 0x4ea0_9a30);
        assert_eq!(cmlt_zero_vec(16, 17, VecSize::B16), 0x4e20_aa30);
        assert_eq!(cmlt_zero_vec(16, 17, VecSize::H8), 0x4e60_aa30);
        assert_eq!(cmlt_zero_vec(16, 17, VecSize::S4), 0x4ea0_aa30);
        assert_eq!(fcmeq_vec(16, 17, 18, FpSize::S4), 0x4e32_e630);
        assert_eq!(fcmeq_vec(16, 17, 18, FpSize::D2), 0x4e72_e630);
        assert_eq!(fcmgt_vec(16, 17, 18, FpSize::S4), 0x6eb2_e630);
        assert_eq!(fcmgt_vec(16, 17, 18, FpSize::D2), 0x6ef2_e630);
    }

    #[test]
    fn encodes_shuffles_and_extracts() {
        assert_eq!(tbl1_16b(16, 17, 0), 0x4e00_0230);
        assert_eq!(zip1_16b(16, 17, 18), 0x4e12_3a30);
        assert_eq!(zip2_16b(16, 17, 18), 0x4e12_7a30);
        assert_eq!(uzp1_16b(16, 17, 18), 0x4e12_1a30);
        assert_eq!(ext_16b(16, 17, 18, 0), 0x6e12_0230);
        assert_eq!(ext_16b(16, 17, 18, 15), 0x6e12_7a30);
        assert_eq!(umov_b(0, 16, 0), 0x0e01_3e00);
        assert_eq!(umov_b(1, 16, 0), 0x0e01_3e01);
        assert_eq!(umov_b(0, 17, 0), 0x0e01_3e20);
        assert_eq!(umov_b(0, 16, 1), 0x0e03_3e00);
        assert_eq!(umov_b(0, 16, 8), 0x0e11_3e00);
        assert_eq!(umov_b(0, 16, 15), 0x0e1f_3e00);
        assert_eq!(movi_zero_16b(0), 0x4f00_e400);
    }
}
