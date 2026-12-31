//! Narrow water corrections for the two tiled passes and the patch culler.
//! See larpcity/larp 9a428715, 5abfcb0c and crbns/victory-tapin 56871bcd
//! (Darner's first-thread setup and the empty-EXEC loop from foxhound).
//! Use the exact native programs here, not a heuristic on arbitrary shaders.

use crate::native::{HwStage, NativeProgram, StageIo};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Water {
    Cull,
    Tiled,
    Lights,
}

const CULL: [u8; 16] = [
    0xdf, 0x7e, 0x0b, 0x51, 0xb5, 0xaf, 0xbd, 0x45, 0x66, 0xb5, 0x33, 0xb8, 0x72, 0x09, 0x69, 0x0f,
];
const TILED: [u8; 16] = [
    0x24, 0x12, 0x6c, 0x14, 0xdc, 0x76, 0x19, 0xb0, 0x82, 0xef, 0x57, 0x12, 0x96, 0x03, 0x88, 0x90,
];
const LIGHTS: [u8; 16] = [
    0x70, 0x99, 0xa5, 0x7f, 0xde, 0xd1, 0x42, 0x61, 0x3b, 0x44, 0xf4, 0x10, 0x46, 0x3d, 0x6b, 0xe6,
];

pub(super) fn candidate(digest: [u8; 16]) -> Option<Water> {
    match digest {
        CULL => Some(Water::Cull),     // cbf9b65f2249ba96
        TILED => Some(Water::Tiled),   // 5dc3b25986622949
        LIGHTS => Some(Water::Lights), // 6f225b641c5b0708
        _ => None,
    }
}

impl Water {
    fn matches(self, threads: [u32; 3], lds: u32, bytes: usize, fnv: u64) -> bool {
        let expected = match self {
            Self::Cull => ([64, 1, 1], 512, 6208, 0x014a_1c44_04f4_a85d),
            Self::Tiled => ([8, 8, 1], 512, 14528, 0xdd96_a4a9_16a1_62b7),
            Self::Lights => ([8, 8, 1], 512, 22592, 0x8ea4_3934_218a_8a8f),
        };
        (threads, lds, bytes, fnv) == expected
    }

    /// A two-word write to LDS[0..2] under the test (x | y) == 0.
    pub(super) fn init(self, pc: usize, name: &str, elements: &[(u32, u32)]) -> bool {
        let expected = match self {
            Self::Cull => return false,
            Self::Tiled => 0x230,
            Self::Lights => 0x244,
        };
        pc == expected && name == "ds_write2_b32" && elements == [(0, 1), (4, 1)]
    }

    /// The outer s_cbranch_execz jumps over a loop whose SCC exit is
    /// itself behind a skip. Walking it with no live lanes can exhaust
    /// the loop limit before this tile's final stores.
    pub(super) fn keep(self) -> Option<usize> {
        match self {
            Self::Cull => None,
            Self::Tiled => Some(0x2da8),
            Self::Lights => Some(0x4d24),
        }
    }
}

pub(super) fn identify(digest: [u8; 16], native: &NativeProgram) -> Option<Water> {
    let water = candidate(digest)?;
    let StageIo::Cs(cs) = &native.io else { return None };
    if native.stage != HwStage::Cs || !native.wave64 {
        return None;
    }
    let hash = native.code.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    water.matches(cs.threads, cs.lds_bytes(), native.code.len(), hash).then_some(water)
}

// All retries of this single translation, including widened forms, must
// see the same LDS policy. Never leak it to another translation or thread.
thread_local! {
    static ACTIVE: std::cell::Cell<Option<Water>> = const { std::cell::Cell::new(None) };
}

pub(super) fn active() -> Option<Water> {
    ACTIVE.get()
}

pub(super) fn scoped<T>(water: Water, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Water>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.set(self.0);
        }
    }
    let _restore = Restore(ACTIVE.replace(Some(water)));
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn water_init_rejects_other_versions_and_the_tile_allocator() {
        assert_eq!(candidate(super::super::water_tile_slots::CONTAINER), None);
        assert_eq!(candidate([0; 16]), None);
        for (digest, tag, threads, bytes, fnv) in [
            (CULL, Water::Cull, [64, 1, 1], 6208, 0x014a_1c44_04f4_a85d),
            (TILED, Water::Tiled, [8, 8, 1], 14528, 0xdd96_a4a9_16a1_62b7),
            (LIGHTS, Water::Lights, [8, 8, 1], 22592, 0x8ea4_3934_218a_8a8f),
        ] {
            assert_eq!(candidate(digest), Some(tag));
            assert!(tag.matches(threads, 512, bytes, fnv));
            assert!(!tag.matches([32, 2, 1], 512, bytes, fnv));
            assert!(!tag.matches(threads, 0, bytes, fnv));
            assert!(!tag.matches(threads, 512, bytes - 4, fnv));
            assert!(!tag.matches(threads, 512, bytes, fnv ^ 1));
        }
    }

    #[test]
    fn water_init_lowers_a_synthetic_lds_pair_without_a_device() {
        use crate::native::ComputeIo;
        use super::super::lower;
        // A deliberately different pair of constants. Only a test can
        // inject the policy: this tiny program fails the native code gate.
        let mut words = vec![0xbf80_0000u32; 0x230 / 4 - 2];
        words.extend_from_slice(&[
            0x7e04_0280, // v_mov_b32 v2, 0
            0x7e06_0281, // v_mov_b32 v3, 1
            0x36 << 26 | 28 << 17 | 1 << 8, // ds_write2_b32, offsets 0 and 1
            2 | 2 << 8 | 3 << 16, // address v2, values v2 and v3
            0xbf81_0000, // s_endpgm
        ]);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 4,
            layout: vec![],
            used: vec![],
            io: StageIo::Cs(ComputeIo { rsrc2: 1 << 15 | 1 << 11, threads: [8, 8, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        assert_eq!(identify(TILED, &native), None);
        let p = crate::ir::build(&native.code, true, 4).unwrap();
        let st = crate::structure::structure(&p).unwrap();
        let io = crate::io::raise(&p, &native).unwrap();
        let res = crate::resource::track(&p, &[], native.stage, Some(&st)).unwrap();
        let parts = lower::Parts {
            native: &native, p: &p, st: &st, io: &io, res: &res,
            inputs: vec![], outputs: vec![], prims: vec![], mesh_stride: 0,
        };
        let emit = || lower::lower(&parts).unwrap().dxil;
        let baseline = emit();
        let fixed = scoped(Water::Tiled, emit);
        assert_ne!(fixed, baseline);
        assert_eq!(active(), None);
    }

    #[test]
    fn water_init_is_scoped_and_only_replaces_the_exact_pair() {
        assert_eq!(active(), None);
        let pair = &[(0, 1), (4, 1)];
        for (tag, pc, branch) in [(Water::Tiled, 0x230, 0x2da8), (Water::Lights, 0x244, 0x4d24)] {
            scoped(tag, || {
                assert_eq!(active().and_then(Water::keep), Some(branch));
                assert!(tag.init(pc, "ds_write2_b32", pair));
                assert!(!tag.init(pc + 4, "ds_write2_b32", pair));
                assert!(!tag.init(pc, "ds_write_b64", pair));
                assert!(!tag.init(pc, "ds_write2_b32", &[(4, 1), (0, 1)]));
                scoped(Water::Cull, || {
                    assert_eq!(active().and_then(Water::keep), None);
                    assert!(!Water::Cull.init(pc, "ds_write2_b32", pair));
                });
                assert_eq!(active(), Some(tag));
            });
            assert_eq!(active(), None);
        }
    }
}
