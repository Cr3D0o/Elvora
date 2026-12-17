# Part 8 — SIMD and vector translation

Status: implemented as an opt-in extension of `arcane-cpu::arm64` and `arcane-cpu::jit` and tested on
the development Apple M3. The interpreter remains the default and fallback path. The JIT is not
wired into a signed game process, so no FPS or frame-time result is claimed.

Estimate announced before implementation: **18–28 engineer-days / 12–18 agent-hours**. After the
audit, the exact-core estimate was refined to **15–22 engineer-days / 10–15 agent-hours**. Full
SSE3/SSE4/AVX2 parity is estimated at **35–60 engineer-days** and is not claimed here. This part
implements a truthful, tested subset and rejects every form that has no exact lowering.

## What is implemented

### Legacy SSE/SSE2

| Group | Translated forms |
| --- | --- |
| Moves | `MOVUPS`, `MOVUPD`, `MOVAPS`, `MOVAPD`, `MOVDQA`, `MOVDQU` in register and unaligned-memory forms. Aligned memory forms are rejected. |
| Packed FP | `ADDPS/PD`, `SUBPS/PD`, `MULPS/PD`, `DIVPS/PD`, `SQRTPS/PD`. |
| Scalar FP | `ADDSS/SD`, `SUBSS/SD`, `MULSS/SD`, `DIVSS/SD`, `SQRTSS/SD` with register sources. Scalar memory sources are rejected until a precise lane-load contract exists. |
| Floating logical | `ANDPS/PD`, `ANDNPS/PD`, `ORPS/PD`, `XORPS/PD`. |
| Integer logical | `PAND`, `PANDN`, `POR`, `PXOR`. |
| Integer arithmetic | `PADDB/W/D/Q`, `PSUBB/W/D/Q`. |
| Integer compare | `PCMPEQB/W/D`, `PCMPGTB/W/D` with signed lane order. |
| Shuffle/mask | `PSHUFB` with x86 high-bit index zeroing, `PMOVMSKB` (128-bit). |

### AVX (VEX)

| Group | Translated forms |
| --- | --- |
| Moves | `VMOVUPS`, `VMOVUPD`, `VMOVAPS`, `VMOVAPD`, `VMOVDQA`, `VMOVDQU` in 128-bit and 256-bit register and unaligned-memory forms. Aligned memory forms are rejected. |
| Packed FP | `VADDPS/PD`, `VSUBPS/PD`, `VMULPS/PD`, `VDIVPS/PD`, `VSQRTPS/PD` in 128- and 256-bit forms. |
| Floating logical | `VANDPS/PD`, `VANDNPS/PD`, `VORPS/PD`, `VXORPS/PD`. |
| Integer logical | `VPAND`, `VPANDN`, `VPOR`, `VPXOR`. |
| Integer arithmetic | `VPADDB/W/D/Q`, `VPSUBB/W/D/Q`. |
| Integer compare | `VPCMPEQB/W/D`, `VPCMPGTB/W/D`. |
| Shuffle/mask | `VPSHUFB`, `VPMOVMSKB` in 128- and 256-bit forms. |
| State | `VZEROUPPER` writes zero to the high 128 bits of all sixteen guest YMM registers. |

VEX.128 lowers the low 128 bits and clears the destination's high 128 bits. VEX.256 lowers both
halves explicitly. Legacy 128-bit instructions leave the high 128 bits unchanged, as x86 requires.

### AVX-512

AVX-512 is not implemented. The Part 2 decoder rejects EVEX, and the development M3 is an ARM64
host: it has no x86 AVX-512 hardware, no EVEX execution and no AVX-512 fault model. The backend does
not guess a 512-bit lowering. A 512-bit guest path would need a new decoder, a 32-register mask
model and a software decomposition into multiple 128/256-bit operations.

## ARM64 register mapping

| Guest state | ARM64 registers | Rule |
| --- | --- | --- |
| XMM/YMM 0..15 | `q8`..`q23` | Low 128 bits live in `q8+index`; high YMM bits live in `GuestContext.ymm_high[index]`. |
| High YMM | memory at `YMM_HIGH_OFFSET + index*16` | Loaded or stored only by 256-bit operations and `VZEROUPPER`. |
| Vector scratch | `q24`..`q31` | Caller-saved; no spill. |
| Guest GPRs | `x0`..`x15` | Separate register file from V0..V31; SIMD never spills them. |
| Context | `x27` | `*mut GuestContext`. |

AAPCS64 requires the low 64 bits of `q8`..`q15` to survive a call. A block that uses vectors saves
the eight full registers once in the prologue and restores them once in the epilogue. `q16`..`q23`
and `q24`..`q31` are caller-saved. The frame remains **224 bytes**: the first 96 bytes hold the
callee-saved GPR slots and bytes 96..224 hold the eight saved vector registers.

The legacy prologue still emits `sub sp, sp, #224`, then `str x19, [sp]`. The executable-page
validator in `jit::memory` checks these two words and the final `ret`.

## Lowering rules

- Packed FP operations use `fadd`, `fsub`, `fmul`, `fdiv` and `fsqrt` with `2s`/`4s` lane sizes.
  The generated code uses the host FPCR and does not yet apply guest MXCSR. Tests therefore cover
  the default round-to-nearest mode only; MXCSR rounding modes, FTZ/DAZ, exception flags and
  signalling-NaN handling are not modelled. This is a known correctness gap for non-default FP
  control, not a claim of full SSE floating-point compatibility.
- Packed integer add/sub use wrapping `add`/`sub` on `8b`/`16b`/`4s`/`2d` lanes. x86 wrapping
  arithmetic has the same lane-wise semantics.
- Equality and signed greater-than use `cmeq` and `cmgt` into all-ones lane masks.
- `PSHUFB` uses `tbl` with the low four bits of each index, followed by a signed-zero compare and
  `bic` to zero lanes whose index has bit 7 set. This matches the x86 zeroing rule.
- `PMOVMSKB` sign-compares each byte and materialises the 16- or 32-bit mask with `umov`, `ubfx` and
  shifted ORs. The result is written as a 32-bit general-purpose value.
- `ANDN` uses `bic`, which has the same `~(source1) & source2` operand order after the emitter
  swaps the two sources.
- Vector memory operands use the existing scalar address calculation and an unaligned `ldr q` or
  `str q`. No alignment fault is invented.
- A 128-bit VEX write clears the high YMM half with a zeroed `q31` followed by `str q31`; the
  `stp` immediate cannot reach the upper context offsets. A 256-bit write stores both halves. A
  legacy write does not touch the high half.

## Optimisation path

The Part 6 `OptimizationLevel::Basic` path now includes:

1. **Native ARM64 instruction selection.** No generic software fallback is used for the supported
   arithmetic, logical, compare, shuffle and mask groups.
2. **Lazy vector register cache.** The first read of a guest XMM register loads it into `q8+index`.
   Later reads reuse it. Writes update the cached register and mark it dirty. The epilogue flushes
   dirty low halves once. The first correctness version loaded and stored the context around every
   vector instruction; the cache removes those transfers.
3. **No guest-GPR spill.** V0..V31 are a separate register file from X0..X30. The earlier design
   saved `x0`..`x15` around each vector instruction; that was unnecessary and is gone.
4. **Redundant legacy vector self-move removal.** `MOVAPS/MOVUPS/MOVDQA/MOVDQU` with identical
   register source and destination is removed in Basic. VEX.128 self-moves are kept because they
   clear the upper YMM state.
5. **Callee-save amortisation.** The eight ABI-relevant vector registers are saved once per vector
   block, not once per instruction.

No constant vector propagation, cross-block vector dataflow, instruction fusion or vector
scheduling is implemented. Those need a vector IR with explicit def/use and liveness; the current
`Instruction` operands are enough for local lowering but not for a general vector optimiser.

## Correctness and regression tests

The new execution tests use independent x86-64 expected values:

- `PXOR` low result and upper-YMM preservation.
- `ADDPS` register and memory sources; `PADDD`; `PCMPEQD`; signed `PCMPGTD`.
- `PSHUFB` reversed indices and high-bit zeroing.
- `PMOVMSKB` with negative and positive byte lanes.
- `MOVUPS` load and store.
- VEX.128 `VADDPS` clears the upper YMM half.
- VEX.256 `VADDPS` updates both halves, register and memory sources.
- NaN, positive infinity and negative infinity through `ADDPS`.
- Optimised and unoptimised `ADDPS` parity.
- A deterministic 32-instruction random sequence of supported SIMD instructions compares the
  optimised and unoptimised architectural vector state.
- JIT execution of `PXOR` preserves unrelated XMM registers and all high YMM state across cold and
  hot blocks.
- A legacy vector self-move is removed by Basic; a VEX.128 self-move is retained.

Current library result:

```text
cargo test -p arcane-cpu --lib
286 passed; 0 failed; 13 ignored
```

The 13 ignored tests are release-only measurement probes. The JIT, cache, page-shape, decoder and
Part 6 differential tests all still pass. The Part 7 parallel-translation tests are unchanged.

## Measurements

Development host: Apple M3, 8 logical CPUs, 128-byte cache line, 16 KiB host pages, macOS arm64.
These are synthetic block measurements in the test binary, not game measurements.

Release, direct generated-function calls, 64 operations per block:

| Workload | Level | Generated words | ns/call | ns/guest-op |
| --- | --- | ---: | ---: | ---: |
| 64 × `PXOR` (128-bit) | None | 151 | 48.15 | 0.752 |
| 64 × `PXOR` (128-bit) | Basic | 95 | 34.39 | 0.537 |
| 64 × `ADDPS` (128-bit FP) | None | 151 | 47.03 | 0.735 |
| 64 × `ADDPS` (128-bit FP) | Basic | 95 | 45.08 | 0.704 |
| 64 × scalar `ADD` (64-bit) | None | 350 | 32.85 | 0.513 |
| 64 × scalar `ADD` (64-bit) | Basic | 114 | 17.47 | 0.273 |

SIMD translation of the same 64-operation block, release:

| Level | ns/guest-op | Words/block |
| --- | ---: | ---: |
| None | 65.5 | 151 |
| Basic | 72.9 | 95 |

The initial correctness-first lowering (before the lazy vector cache and no-GPR-spill change)
measured 340 words / 3.423 ns per `PXOR` and 284 words / 3.024 ns in Basic in the **debug test
profile**. The final debug-profile measurement was 151 words / 0.574 ns in None and 95 words /
0.553 ns in Basic. That before/after pair uses the same profile; the release table above is a
separate measurement and is not directly comparable to the debug pair. The comparison is internal,
not against the interpreter or a game. A 128-bit SIMD operation does the work of four 32-bit scalar
lanes; the table reports instruction latency, not lane-normalised throughput.

No FPS, frame-time, audio or physics result is claimed. No signed game process or game benchmark is
available in this workspace. The frame is 224 bytes per vector block; a JIT block still reserves
one 16 KiB host page. Sixteen guest vector registers use `q8`..`q23`; eight scratch registers use
`q24`..`q31`. Memory overhead beyond the frame is one context load per guest register on first use
and one context store per dirty register at block exit.

## Unsupported forms and explicit errors

The translator returns `TranslationErrorKind::UnsupportedOperation` or `UnsupportedOperand`; it does
not approximate, ignore a prefix or execute a partial instruction.

- `MOVSS`, `MOVSD`, `MOVD`, `MOVQ`, `PSHUFD`, `UCOMISS`, `UCOMISD`, `COMISS`, `COMISD`.
- VEX scalar moves and arithmetic: `VMOVSS/SD`, `VADDSS/SD`, `VSUBSS/SD`, `VMULSS/SD`,
  `VDIVSS/SD`, `VSQRTSS/SD`, `VPSHUFD`.
- Aligned memory forms of `MOVAPS/MOVAPD/MOVDQA` and their VEX equivalents. The backend has no
  precise alignment-fault contract, so it rejects them instead of silently using an unaligned load.
- Scalar FP memory sources for `ADDSS/SD` and `SQRTSS/SD`; scalar memory needs a lane-precise load
  and exception contract.
- Guest MXCSR control and status fields. Packed FP lowering uses the host FPCR in its default mode;
  it does not apply guest rounding modes, FTZ/DAZ, exception masks/flags or signalling-NaN rules.
- SSE3 `ADDSUBPS/PD`, `HADDPS/PD`, `HSUBPS/PD`, `MOVSLDUP`, `MOVSHDUP`, `LDDQU`.
- SSSE3 operations other than `PSHUFB`: horizontal add/sub, `PMADDUBSW`, `PMULHRSW`, `PABSB/W/D`,
  `PALIGNR`, `PSIGN`.
- SSE4.1 min/max, blend, `PTEST`, `ROUND*`, conversions, `PEXTR*`, `PINSR*`, `PMOVSX/ZX`,
  `MPSADBW`, `DPPS/DPPD` and the rest of SSE4.1.
- SSE4.2 string compare and CRC32.
- AVX2 gather, permute, broadcast, variable shift, 256-bit horizontal and integer multiply forms;
  only the 256-bit arithmetic/logical/compare/shuffle subset listed above is translated.
- AVX-512 / EVEX (see above), x87, MMX, FMA, AES, SHA and atomics.
- Indirect control flow, segment overrides and locked vector memory operations (the shared scalar
  front-end already rejects these).

The public decoder still decodes some rejected operations (for example `MOVSS` and `PSHUFD`), so the
translator can give a precise error instead of reporting a decoder failure.

## Remaining bottlenecks

1. **Context traffic for the high YMM half.** Every 256-bit operation loads and stores the high half
   through `GuestContext`. A high-half cache would remove those transfers.
2. **No vector liveness or allocation across blocks.** The lazy cache is per basic block. A later
   block reloads a register that the previous block left in a `q` register.
3. **Scalar FP and conversion gaps, and MXCSR.** `MOVSS/MOVSD`, scalar memory operands,
   `UCOMISS/COMIS*` and conversion families are rejected. The current packed FP lowering uses the
   host FPCR and does not apply guest MXCSR rounding, FTZ/DAZ or exception flags. A precise lane and
   MXCSR exception contract is needed before claiming full SSE FP compatibility.
4. **No alignment fault model.** Aligned memory forms are rejected rather than translated.
5. **No shuffle constants.** `PSHUFD`, `SHUFPS` and `BLEND*` need immediate masks and efficient
   constant materialisation.
6. **No SIMD optimisation beyond local selection.** No fusion, constant propagation, cross-block
   scheduling or vector register allocator.
7. **No game measurement.** The JIT is not wired into a signed launcher or game. FPS and frame-time
   consistency are unmeasured.

## Part 9 handoff

1. Preserve the `GuestContext` vector layout and the q8..q23 mapping unless the ABI and cache
   versions are bumped together.
2. Keep the interpreter as the fallback and keep the `OptimizationLevel::None` differential path.
3. Add a precise memory-fault/alignment contract before enabling aligned SIMD memory forms.
4. Extend the decoder and vector IR with explicit lane widths, masks and MXCSR effects before
   adding SSE3/SSE4/AVX2 families. Do not add a lowering that silently rounds or approximates.
5. Add a high-half vector cache and a vector liveness pass before claiming throughput gains on
   256-bit game code.
6. Keep cache invalidation correct: `JIT_TRANSLATION_VERSION` and `JIT_ABI_VERSION` are now 5 and 3.
7. Run a signed game benchmark before making any FPS, frame-time or audio-latency claim.
