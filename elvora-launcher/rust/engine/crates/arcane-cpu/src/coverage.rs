//! Family-level x86-64 coverage matrix.
//!
//! This is a reviewed manifest, not an opcode census. It separates the four execution surfaces
//! because they do not have the same coverage: the public decoder, the interpreter, the ARM64
//! translator, and a hot JIT block that may use interpreter fallback. A family is never marked
//! translated unless the translator has a tested lowering. `ViaFallback` means the hot path keeps
//! guest semantics by running the block in the interpreter, not by generating native code.
//!
//! Real instruction frequency is not available in this workspace. The rows record supported
//! families and their tests, not a priority claim from a game trace.

/// Support level for one execution surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverageLevel {
    /// The documented forms are implemented and tested.
    Yes,
    /// Some documented forms are implemented; the rest return an explicit error.
    Partial,
    /// No documented form is implemented.
    No,
    /// The hot JIT runs the block through the existing interpreter after translation is rejected.
    ViaFallback,
}

impl CoverageLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::Partial => "partial",
            Self::No => "no",
            Self::ViaFallback => "via-interpreter-fallback",
        }
    }
}

/// One reviewed instruction family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoverageRow {
    pub family: &'static str,
    pub decoder: CoverageLevel,
    pub interpreter: CoverageLevel,
    pub translator: CoverageLevel,
    pub hot_jit: CoverageLevel,
    pub tests: &'static str,
    pub notes: &'static str,
}

/// Family-level matrix. Keep this list conservative: an untested form is not `Yes`.
pub const ROWS: &[CoverageRow] = &[
    CoverageRow {
        family: "integer moves, LEA and scalar ALU",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::Yes,
        hot_jit: CoverageLevel::Yes,
        tests: "x86::tests; arm64::tests::execution",
        notes: "MOV/MOVZX/MOVSX/LEA/ADD/SUB/AND/OR/XOR/CMP/TEST",
    },
    CoverageRow {
        family: "BSWAP",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::Yes,
        hot_jit: CoverageLevel::Yes,
        tests: "arm64::tests::execution::executes_bswap_for_dword_and_qword",
        notes: "32-bit form zero-extends; 64-bit form reverses all eight bytes; flags unchanged",
    },
    CoverageRow {
        family: "INC, DEC, NEG and NOT",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::Yes,
        hot_jit: CoverageLevel::Yes,
        tests: "arm64::tests::execution",
        notes: "Carry-preserving INC/DEC semantics are tested",
    },
    CoverageRow {
        family: "stack PUSH and POP",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::Partial,
        hot_jit: CoverageLevel::Partial,
        tests: "arm64::tests::execution",
        notes: "16/64-bit forms translate; 32-bit stack widths use interpreter fallback",
    },
    CoverageRow {
        family: "direct JMP, Jcc, CALL, RET, CMOV and SETcc",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::Yes,
        hot_jit: CoverageLevel::Yes,
        tests: "arm64::tests::execution",
        notes: "Direct control only; indirect control is a separate row",
    },
    CoverageRow {
        family: "indirect JMP and CALL",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::No,
        tests: "jit::tests::unsupported_control_is_rejected_before_execution",
        notes: "The JIT rejects the block before execution; it does not fall back for control",
    },
    CoverageRow {
        family: "scalar shifts and rotates",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "lib::tests; jit fallback tests",
        notes: "SHL/SHR/SAR/ROL/ROR and double-shift forms stay in the interpreter",
    },
    CoverageRow {
        family: "MUL, IMUL, DIV and IDIV",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "lib::tests",
        notes: "Divide faults remain interpreter faults; no guessed native lowering",
    },
    CoverageRow {
        family: "ADC and SBB",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "jit::tests::translation_failure_uses_interpreter_fallback_without_a_page",
        notes: "The existing interpreter is the fallback; flags stay architectural",
    },
    CoverageRow {
        family: "bit test, scan and count",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "lib::tests",
        notes: "BT/BTS/BTR/BTC, BSF/BSR, POPCNT/LZCNT/TZCNT",
    },
    CoverageRow {
        family: "BMI1 and BMI2",
        decoder: CoverageLevel::Partial,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "x86::tests; lib::tests",
        notes: "Selected ANDN/BEXTR/BLSI/BLSMSK/BLSR/BZHI/MULX/RORX/SHLX/SARX/SHRX forms",
    },
    CoverageRow {
        family: "XCHG, CMPXCHG, XADD and LOCK",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "lib::tests; jit fallback tests",
        notes: "One process-wide lock serialises interpreted atomic forms; no generated atomics",
    },
    CoverageRow {
        family: "memory fences",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "lib::tests",
        notes: "No host fence is emitted; interpreter ordering is the current boundary",
    },
    CoverageRow {
        family: "CPUID, RDTSC and FSGSBASE",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "lib::tests",
        notes: "CPUID currently advertises only the tested baseline",
    },
    CoverageRow {
        family: "REP string operations",
        decoder: CoverageLevel::Yes,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "lib::tests",
        notes: "REP/REPE/REPNE with DF; no generated string loop",
    },
    CoverageRow {
        family: "GS/FS segment and TLS addressing",
        decoder: CoverageLevel::Partial,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::ViaFallback,
        tests: "lib::tests::gs_segment_reads_the_supplied_teb_base; lib::tests::fs_segment_reads_the_supplied_base; jit::tests::interpreter_fallback_preserves_guest_segment_base",
        notes: "Generated code has no segment base; fallback keeps guest bytes exact",
    },
    CoverageRow {
        family: "SSE and SSE2",
        decoder: CoverageLevel::Partial,
        interpreter: CoverageLevel::Yes,
        translator: CoverageLevel::Partial,
        hot_jit: CoverageLevel::Partial,
        tests: "arm64::tests::simd_execution; lib::tests",
        notes: "Selected 128-bit moves and packed/scalar operations; not all forms",
    },
    CoverageRow {
        family: "SSE3 and SSSE3",
        decoder: CoverageLevel::Partial,
        interpreter: CoverageLevel::Partial,
        translator: CoverageLevel::Partial,
        hot_jit: CoverageLevel::Partial,
        tests: "lib::tests; arm64 SIMD tests",
        notes: "Only reviewed forms; no family-wide claim",
    },
    CoverageRow {
        family: "SSE4.1 and SSE4.2",
        decoder: CoverageLevel::Partial,
        interpreter: CoverageLevel::Partial,
        translator: CoverageLevel::Partial,
        hot_jit: CoverageLevel::Partial,
        tests: "lib::tests; x86::tests",
        notes: "Selected forms only; do not advertise the full family in CPUID",
    },
    CoverageRow {
        family: "AVX and AVX2",
        decoder: CoverageLevel::Partial,
        interpreter: CoverageLevel::Partial,
        translator: CoverageLevel::Partial,
        hot_jit: CoverageLevel::Partial,
        tests: "arm64::tests::simd_execution; lib::tests",
        notes: "128/256-bit selected forms; gather, scatter and mask forms are not claimed",
    },
    CoverageRow {
        family: "AVX-512 and EVEX",
        decoder: CoverageLevel::No,
        interpreter: CoverageLevel::No,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::No,
        tests: "x86::tests::reports_precise_prefix_and_unsupported_errors",
        notes: "Hard rejection; no mask registers, 512-bit state or fault model",
    },
    CoverageRow {
        family: "x87 and MMX",
        decoder: CoverageLevel::No,
        interpreter: CoverageLevel::No,
        translator: CoverageLevel::No,
        hot_jit: CoverageLevel::No,
        tests: "lib::tests",
        notes: "No x87 tag word, stack or MMX state; explicit unsupported stop",
    },
];

/// Returns the reviewed family-level matrix.
pub const fn rows() -> &'static [CoverageRow] {
    ROWS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn coverage_rows_are_unique_and_documented() {
        let mut names = HashSet::new();
        for row in rows() {
            assert!(names.insert(row.family), "duplicate row {}", row.family);
            assert!(!row.tests.is_empty(), "{} has no test evidence", row.family);
            assert!(!row.notes.is_empty(), "{} has no boundary note", row.family);
        }
        assert!(rows().len() >= 20);
    }

    #[test]
    fn fallback_rows_are_not_claimed_as_translated() {
        for row in rows() {
            if row.hot_jit == CoverageLevel::ViaFallback {
                assert_eq!(
                    row.translator,
                    CoverageLevel::No,
                    "{} claims translation and fallback",
                    row.family
                );
                assert_ne!(
                    row.interpreter,
                    CoverageLevel::No,
                    "{} has no interpreter fallback",
                    row.family
                );
            }
        }
    }

    #[test]
    fn unsupported_families_are_explicit() {
        let avx512 = rows()
            .iter()
            .find(|row| row.family.contains("AVX-512"))
            .expect("AVX-512 row");
        assert_eq!(avx512.decoder, CoverageLevel::No);
        assert_eq!(avx512.hot_jit, CoverageLevel::No);
        let x87 = rows()
            .iter()
            .find(|row| row.family.contains("x87"))
            .expect("x87 row");
        assert_eq!(x87.interpreter, CoverageLevel::No);
    }
}
