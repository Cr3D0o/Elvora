// SPDX-License-Identifier: GPL-3.0-or-later
//! Wave32 path for CS_DefragHeap_ComputeRelocations (VICTORY_DEFRAG_SCAN=1).
//!
//! The two guest waves walk different lists for different numbers of rounds.
//! Thread 0 lists free blocks forwards and thread 64 lists used blocks backwards.
//! Each reads each tag once. They share no list entries until the original
//! barrier at 0x5e4. Keep the rounds of 64 so the translated loop limits hold.
//! The following compare-and-store and atomic add still arbitrate all moves.
//!
//! Replacement walk and native fingerprint by the Larp contributors (GPL-3.0-or-later).
//! Adapted for VIctory's pre-IR host form, with opt-in, cache and layout checks.
//! https://github.com/larpcity/larp/blob/4ec3d53cbb2ec47d6d3f2355ddca75974d89bc05/crates/larp-shader/src/emit/by_hash/code.rs
//! https://github.com/larpcity/larp/blob/4ec3d53cbb2ec47d6d3f2355ddca75974d89bc05/crates/larp-shader/src/emit/by_hash/defrag_scan.rs

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, StageIo};

// Only the build logged as 02384a60fda6f2d0. The other Larp variant is unverified here.
const CODE: u64 = 0xbb0a_7864_d480_5479;
const BYTES: usize = 2880;
const START: usize = 0xcc;
const END: usize = 0x5dc;
const NOP: u32 = 0xbf80_0000;

pub(super) fn supported(wave: u32, sync: u8, limit: u32) -> bool {
    wave == 32 && sync == 2 && limit == super::DEFAULT_LOOP_LIMIT
}

/// Cheap outer filter shared with the disk cache. The compressed DXIL
/// part alone never authorizes a rewrite.
pub(super) fn candidate(c: &Container<'_>) -> bool {
    c.part(FourCC::DXIL).is_some_and(|p| p.offset == 364 && p.data.len() == 2580)
}

fn layout(native: &NativeProgram) -> bool {
    native.stage == HwStage::Cs
        && native.wave64
        && native.vgprs == 26
        && native.code.len() == BYTES
        && matches!(native.io, StageIo::Cs(cs)
            if cs.threads == [128, 1, 1] && cs.lds_bytes() == 16_896)
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Recognize the inserted walk for the exact-only retry policy.
pub(super) fn installed(native: &NativeProgram) -> bool {
    layout(native)
        && native.code[START..END].chunks_exact(4).zip(SCAN).all(|(b, w)| b == w.to_le_bytes())
}

pub(super) fn rewrite(native: &mut NativeProgram) -> bool {
    rewrite_known(native, CODE)
}

fn rewrite_known(native: &mut NativeProgram, expected: u64) -> bool {
    if !layout(native) || fnv(&native.code) != expected {
        return false;
    }
    replace(&mut native.code);
    true
}

fn replace(code: &mut [u8]) {
    // Preserve all original PCs outside the walk. The last branch jumps over the padding.
    const _: () = assert!(START + 4 * SCAN.len() <= END);
    let words = SCAN.iter().copied().chain(std::iter::repeat(NOP));
    for (dst, word) in code[START..END].chunks_exact_mut(4).zip(words) {
        dst.copy_from_slice(&word.to_le_bytes());
    }
}

const SCAN: &[u32] = &[
    // v24 = capacity, v25 = tag size, v4 = unit shift (read at 0xbc-0xc4)
    0xBF8C_C07F, // 0cc s_waitcnt 0xc07f
    0x7D84_0080, // 0d0 v_cmp_eq_u32 vcc, 0, v0
    0xBE82_246A, // 0d4 s_and_saveexec_b64 s2, vcc
    0xBF88_002B, // 0d8 s_cbranch_execz FEND
    0x7E16_0280, // 0dc v_mov_b32 v11, 0
    0xD8D8_0014, // 0e0 ds_read_b32 v5, [v11 + 20]
    0x0500_000B,
    0xD8D8_0010, // 0e8 ds_read_b32 v10, [v11 + 16]
    0x0A00_000B,
    0xD8D8_0004, // 0f0 ds_read_b32 v8, [v11 + 4]
    0x0800_000B,
    0xBF8C_C07F, // 0f8 s_waitcnt 0xc07f
    0x7D84_0AC1, // 0fc v_cmp_eq_u32 vcc, -1, v5
    0xBF87_0021, // 100 s_cbranch_vccnz FEND
    0x7E12_0280, // 104 FOUTER: v_mov_b32 v9, 0
    0xE030_1000, // 108 FINNER: buffer_load_dword v6, [s8.. + v5]
    0x8002_0605,
    0xBF8C_3F70, // 110 s_waitcnt 0x3f70
    0x3618_0CFF, // 114 v_and_b32 v12, lit(0xffffff), v6
    0x00FF_FFFF,
    0x3418_1904, // 11c v_lshlrev_b32 v12, v4, v12
    0xD76D_0007, // 120 v_add3_u32 v7, v5, v25, v12
    0x0432_3305,
    0x3618_0CFF, // 128 v_and_b32 v12, lit(0xfffffe), v6
    0x00FF_FFFE,
    0x7D02_0CC1, // 130 v_cmp_lt_i32 vcc, -1, v6
    0xBF86_000A, // 134 s_cbranch_vccz FNEXT
    0x7D82_1881, // 138 v_cmp_lt_u32 vcc, 1, v12
    0xBF86_0008, // 13c s_cbranch_vccz FNEXT
    0x7D82_3108, // 140 v_cmp_lt_u32 vcc, v8, v24
    0xBF86_0005, // 144 s_cbranch_vccz FFULL
    0x3418_1082, // 148 v_lshlrev_b32 v12, 2, v8
    0x4A18_18FF, // 14c v_add_nc_u32 v12, lit(0x2024), v12
    0x0000_2024,
    0xD83C_1000, // 154 ds_write2st64_b32 [v12 + 0*256], v6, [v12 + 16*256], v7
    0x0007_060C,
    0x4A10_1081, // 15c FFULL: v_add_nc_u32 v8, 1, v8
    0x4A0A_3307, // 160 FNEXT: v_add_nc_u32 v5, v7, v25
    0x7D88_1505, // 164 v_cmp_gt_u32 vcc, v5, v10
    0xBF87_0005, // 168 s_cbranch_vccnz FDONE
    0x4A12_1281, // 16c v_add_nc_u32 v9, 1, v9
    0x7D88_12C0, // 170 v_cmp_gt_u32 vcc, 64, v9
    0xBF87_FFE4, // 174 s_cbranch_vccnz FINNER
    0x7D82_3108, // 178 v_cmp_lt_u32 vcc, v8, v24
    0xBF87_FFE1, // 17c s_cbranch_vccnz FOUTER
    0xD834_0004, // 180 FDONE: ds_write_b32 [v11 + 4], v8
    0x0000_080B,
    0xBEFE_0402, // 188 FEND: s_mov_b64 exec, s2
    0x7D84_00C0, // 18c v_cmp_eq_u32 vcc, 64, v0
    0xBE82_246A, // 190 s_and_saveexec_b64 s2, vcc
    0xBF88_0026, // 194 s_cbranch_execz BEND
    0x7E16_0280, // 198 v_mov_b32 v11, 0
    0xD8D8_0010, // 19c ds_read_b32 v5, [v11 + 16]
    0x0500_000B,
    0xD8D8_0014, // 1a4 ds_read_b32 v10, [v11 + 20]
    0x0A00_000B,
    0xD8D8_0000, // 1ac ds_read_b32 v8, [v11 + 0]
    0x0800_000B,
    0xBF8C_C07F, // 1b4 s_waitcnt 0xc07f
    0x7D84_0AC1, // 1b8 v_cmp_eq_u32 vcc, -1, v5
    0xBF87_001C, // 1bc s_cbranch_vccnz BEND
    0x7E12_0280, // 1c0 BOUTER: v_mov_b32 v9, 0
    0xE030_1000, // 1c4 BINNER: buffer_load_dword v6, [s8.. + v5]
    0x8002_0605,
    0xBF8C_3F70, // 1cc s_waitcnt 0x3f70
    0x3618_0CFF, // 1d0 v_and_b32 v12, lit(0xffffff), v6
    0x00FF_FFFF,
    0x3418_1904, // 1d8 v_lshlrev_b32 v12, v4, v12
    0x4C0E_3305, // 1dc v_sub_nc_u32 v7, v5, v25
    0x4C0E_1907, // 1e0 v_sub_nc_u32 v7, v7, v12
    0x7D08_0C80, // 1e4 v_cmp_gt_i32 vcc, 0, v6
    0xBF86_0007, // 1e8 s_cbranch_vccz BNEXT
    0x7D82_3108, // 1ec v_cmp_lt_u32 vcc, v8, v24
    0xBF86_0004, // 1f0 s_cbranch_vccz BFULL
    0x3418_1082, // 1f4 v_lshlrev_b32 v12, 2, v8
    0x4A18_18A4, // 1f8 v_add_nc_u32 v12, 36, v12
    0xD83C_1000, // 1fc ds_write2st64_b32 [v12 + 0*256], v6, [v12 + 16*256], v7
    0x0007_060C,
    0x4A10_1081, // 204 BFULL: v_add_nc_u32 v8, 1, v8
    0x4C0A_3307, // 208 BNEXT: v_sub_nc_u32 v5, v7, v25
    0x7D02_1505, // 20c v_cmp_lt_i32 vcc, v5, v10
    0xBF87_0005, // 210 s_cbranch_vccnz BDONE
    0x4A12_1281, // 214 v_add_nc_u32 v9, 1, v9
    0x7D88_12C0, // 218 v_cmp_gt_u32 vcc, 64, v9
    0xBF87_FFE9, // 21c s_cbranch_vccnz BINNER
    0x7D82_3108, // 220 v_cmp_lt_u32 vcc, v8, v24
    0xBF87_FFE6, // 224 s_cbranch_vccnz BOUTER
    0xD834_0000, // 228 BDONE: ds_write_b32 [v11 + 0], v8
    0x0000_080B,
    0xBEFE_0402, // 230 BEND: s_mov_b64 exec, s2
    0xBF82_00E9, // 234 s_branch AFTER
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::ComputeIo;

    fn synthetic() -> NativeProgram {
        // Only NOPs, one group barrier and an end marker. No title bytes.
        let mut code = NOP.to_le_bytes().repeat(BYTES / 4);
        code[END + 8..END + 12].copy_from_slice(&0xbf8a_0000u32.to_le_bytes());
        code[END + 12..END + 16].copy_from_slice(&0xbf81_0000u32.to_le_bytes());
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 26,
            layout: vec![],
            used: vec![],
            io: StageIo::Cs(ComputeIo { threads: [128, 1, 1], rsrc2: 33 << 15 }),
            code,
        }
    }

    #[test]
    fn requires_wave32_full_barriers_and_the_normal_loop_limit() {
        let limit = super::super::DEFAULT_LOOP_LIMIT;
        assert!(supported(32, 2, limit));
        assert!(!supported(64, 2, limit));
        assert!(!supported(32, 0, limit));
        assert!(!supported(32, 1, limit));
        assert!(!supported(32, 2, 32));
    }

    #[test]
    fn the_cache_filter_rejects_other_container_shapes() {
        let matches = |kind, offset, len| {
            let data = vec![0; len];
            candidate(&Container {
                digest: [0; 16],
                version: (1, 0),
                parts: vec![crate::dxbc::Part { fourcc: kind, offset, data: &data }],
            })
        };
        assert!(matches(FourCC::DXIL, 364, 2580));
        assert!(!matches(FourCC::DXIL, 360, 2580));
        assert!(!matches(FourCC::DXIL, 364, 2576));
        assert!(!matches(FourCC::ACCC, 364, 2580));
    }

    #[test]
    fn same_size_is_not_a_match_and_near_misses_are_unchanged() {
        let mut program = synthetic();
        let expected = fnv(&program.code);
        assert_eq!(fnv(b"hello"), 0xa430_d846_80aa_bd0b);
        let before = program.clone();
        assert!(!rewrite(&mut program));
        assert_eq!(program, before);
        let reject = |mut p: NativeProgram| {
            let old = p.clone();
            assert!(!rewrite_known(&mut p, expected));
            assert_eq!(p, old);
        };
        reject(NativeProgram { stage: HwStage::Ps, ..program.clone() });
        reject(NativeProgram { wave64: false, ..program.clone() });
        reject(NativeProgram { vgprs: 25, ..program.clone() });
        for (threads, rsrc2) in [([64, 2, 1], 33 << 15), ([128, 1, 1], 32 << 15)] {
            reject(NativeProgram { io: StageIo::Cs(ComputeIo { threads, rsrc2 }), ..program.clone() });
        }
        program.code[0] ^= 1;
        reject(program.clone());
        program.code.truncate(START);
        reject(program);
    }

    #[test]
    fn the_replacement_decodes_without_a_barrier_in_either_walk() {
        let mut program = synthetic();
        let expected = fnv(&program.code);
        assert!(!installed(&program));
        assert!(rewrite_known(&mut program, expected));
        assert!(installed(&program));
        assert!(!rewrite_known(&mut program, expected));
        let decoded = crate::gfx10::decode(&program.code).expect("decode both walks");
        let after = START + SCAN.len() * 4;
        assert!(!decoded.iter().any(|i| (after..END).contains(&i.offset)));
        let barriers: Vec<_> = decoded.iter().filter(|i| i.name() == Some("s_barrier")).map(|i| i.offset).collect();
        assert_eq!(barriers, vec![END + 8]);
        crate::ir::build(&program.code, program.wave64, program.vgprs).expect("rebuild the CFG");
    }

    #[test]
    fn scan_preserves_the_tail_and_jumps_to_its_first_word() {
        let mut code = [0x55; BYTES];
        replace(&mut code);
        let after = START + 4 * SCAN.len();
        let branch = u32::from_le_bytes(code[after - 4..after].try_into().unwrap());
        assert_eq!(branch >> 16, 0xbf82);
        assert_eq!(after + (branch as usize & 0xffff) * 4, END);
        assert!(code[after..END].chunks_exact(4).all(|word| word == NOP.to_le_bytes()));
        assert!(code[..START].iter().chain(&code[END..]).all(|&byte| byte == 0x55));
    }
}
