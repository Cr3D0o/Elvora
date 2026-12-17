# Part 6 — CPU optimisation and instruction fusion

Status: implemented in `arcane-cpu::arm64::optimize` and the optimised lowering path in
`arcane-cpu::arm64::translate`, with JIT selection in `arcane-cpu::jit::JitConfig`. Part 8 extends
the same path with SIMD lowering and a lazy vector-register cache; its frame is 224 bytes. The Part
6 numbers below describe the scalar-only state before that extension. Part 6 stops at the library
boundary. It does not wire a backend into `Engine::run`, change game files, replace the
JIT or the persistent cache, or claim a game FPS result.

The unoptimised `translate` / `translate_block` entry points remain the reference path.
`OptimizationLevel::Basic` is opt-in through `translate_with_options`; `JitConfig::default()`
selects it for the existing JIT. `OptimizationLevel::None` reproduces the Part 3 fixed shape and is
the differential baseline.

## Safety invariants

- Original decoded instruction positions, `instruction_count` and `guest_bytes` are preserved even
  when an instruction is skipped or folded.
- x86 flags remain an explicit packed word. AArch64 NZCV is used only for local comparisons, never
  as the guest flag state.
- A memory read is not removed. A guest load can fault or target device memory, so dead compare
  elimination is restricted to register/immediate operands.
- A partial-width write keeps its untouched upper bits. Byte/word writes and high-byte writes mark
  the old destination value as read.
- The fixed Part 5 page envelope still holds: word 0 is `sub sp, sp, #96`, word 1 is the x19 save,
  and the final word is `ret`.
- No speculative execution, no ARM64-only M3 instruction, no macOS security bypass, and no removal
  of interpreter or unsupported-instruction fallbacks.

## Pipeline

```text
decoded x86-64 basic block
  -> analyze_block(level)                         arm64::optimize
       read/written GPR masks, flag masks, memory use
       skip/replacement plan, per-instruction materialize_flags
  -> translate_with_options(block, level)          arm64::translate
       liveness prologue       direct guest-register forms
       safe peepholes          fused condition and exit setup
       epilogue                usage-driven callee-saved saves
  -> TranslatedBlock { Vec<u32>, BlockEnd }
```

`translate` and `translate_block` call the same implementation with `OptimizationLevel::None`, so the
legacy output is still available for differential tests. `JitConfig` now carries
`optimization: OptimizationLevel`.

## Implemented optimisations

| Area | Implementation |
| --- | --- |
| Liveness | Only guest GPRs read or written by the block are loaded; only written GPRs are stored. Flags load when read or written; the memory base loads only when the block uses guest memory. |
| Register allocation | Guest registers stay in x0..x15. Qword/dword MOV, ALU, INC/DEC, NEG, NOT, MOVZX, MOVSX, LEA and CMOV write the guest register directly instead of copying to a scratch and back. |
| Callee-saved set | The optimised prologue is built after the body, so it saves only x19 (required by the page validator), x27, used scratch registers (including x30 when allocated), and x25/x26 when used. If x30 is not allocated, it remains the caller's link register. |
| Redundant transfers | Qword self-MOV is skipped. Dword self-MOV is retained because it clears the upper 32 bits. Adjacent identical idempotent MOV/MOVZX/MOVSX/LEA/AND/OR instructions are skipped when no high-byte operand, self-referential or RIP-relative LEA, or segment/lock prefix makes the repeat unsafe. |
| Constant propagation/folding | An adjacent full-qword `MOV imm` followed by `ADD/SUB/AND/OR/XOR imm` folds to one `MOV` when the second instruction's flags are dead. |
| Dead code | A register/immediate `CMP` or `TEST` with dead flags is removed. A memory compare stays because its load can fault. |
| Common subexpression reduction | Adjacent idempotent duplicates (MOV, MOVZX, MOVSX, LEA, AND, OR) are single-instruction CSE, excluding high-byte operands, self-referential or RIP-relative LEA, and segment/lock prefixes. XOR, ADD and SUB are excluded because repeating them changes the result. |
| Redundant flags | Existing block-level flag liveness is retained and drives `materialize_flags`. Skipped/dead flag writers do not emit flag materialisation. |
| Branch/basic block | The optimised path removes the always-taken branch over a zero-word body. Conditions read x25 directly instead of copying the flags word. |
| Address calculation | Qword LEA computes into the destination guest register with no temporary and no store-back. |
| Conditional operations | Qword/dword CMOV writes the destination directly; source and old value stay in guest registers. |
| Prologue/epilogue | The fixed Part 3 save/load of all sixteen GPRs and the twelve-word `x19`..`x30` save set is removed from the optimised path. |

### Instruction fusion coverage

- **Arithmetic/comparison**: direct guest-register inputs/outputs remove the load/copy/store sequence
  around arithmetic and comparison work.
- **Compare-and-branch**: the condition is read from the packed flags and the block-end branch
  placeholder is removed. Full CMP-to-branch fusion is *not* retained because the block-end flag
  state is still part of `GuestContext`.
- **Address calculations**: direct LEA lowering.
- **Consecutive register operations**: direct forms and adjacent idempotent CSE.
- **Load-and-operation**: direct destination forms remove copies, but the load itself remains
  separate. No load is removed.
- **Repeated bitwise operations**: adjacent `AND`/`OR` duplicates and self `AND`/`OR` with dead flags
  are removed.

## Not retained

| Candidate | Reason |
| --- | --- |
| General memory load/store elimination or forwarding | The backend uses direct unguarded `memory_base + address`. A load can fault or hit device memory; removing or merging it changes observable x86 behaviour. |
| Scheduling / instruction reordering | x86 has strong ordering and precise fault/flag dependencies. AArch64 out-of-order cores already hide much of the latency, and no safe measurable gain was demonstrated. |
| Full compare-and-branch fusion | The flags after the branch can be observed by the next block. Changing that contract would also change the cache ABI and needs a cross-block lazy-flag design. |
| NZCV as guest flags | Cannot represent PF/AF and subtraction CF without extra work; the explicit packed model remains the reference. |
| Multi-block optimisation | The Part 4 JIT still dispatches one basic block at a time. Part 7 adds parallel batch publication and page leases, but not page pooling or block linking. |
| M3-only instructions | Not used. The emitted instructions are generic AArch64. The M3 is only the measurement host. |

## Apple Silicon M3 investigation

The generated code uses generic `ADD/SUB/AND/ORR/EOR`, `CSEL/CSET`, `UBFX/SBFX/BFI`, `MOVZ/MOVK`,
scalar loads/stores and `RET`. No M3-only SVE, SME, AMX, pointer-authentication or cryptographic
instruction is required. The optimisations are based on measured costs on the development M3:
register transfers, the fixed 96-byte frame and the twelve-register save set were the dominant costs
for small blocks. The same code is valid on other Apple Silicon generations.

## Correctness tests

`cargo test -p arcane-cpu --lib`:

```text
260 passed; 0 failed; 12 ignored
```

The 12 ignored tests are release-only measurement probes, including the Part 7 parallel
compilation benchmark. Coverage added for Part 6:

- Optimised versus legacy execution for mixed arithmetic, comparisons, branches, `CMOV`, `SETcc`,
  `LEA`, `MOVZX`, `MOVSX`, partial-width writes, signed/unsigned arithmetic, overflow/underflow and
  memory load/store.
- Differential checks compare all guest GPRs, the full flags word, exit kind and exit target, block
  length/bytes and memory contents.
- 40 deterministic pseudo-random sequences built from the supported scalar subset. They mix MOV,
  ADD, SUB, AND, OR, XOR, CMP, TEST, INC, DEC, NEG, NOT, LEA, MOVZX, MOVSX, CMOV and SETcc.
- Optimiser tests cover liveness masks, partial-width destination reads, dead flags, compare/test
  destination reads, memory-safe dead-compare restrictions, self moves, self bitwise operations,
  repeated idempotent instructions and constant folding.
- A regression found during this work: `CMP`/`TEST` destinations were initially not marked as reads,
  so a block starting with a compare skipped loading the tested register. The analysis now marks
  both destination and source as reads, and a dedicated differential test covers it.
- Independent review found and the tests now cover: x30 scratch save/restore, self-referential and
  RIP-relative LEA CSE, high-byte MOVX CSE, and segment-prefixed skip rejection.
- The final audit found a dword `LEA` regression in the direct path: the 64-bit address was stored
  without clearing the upper 32 bits. The optimised path now emits a W-register self move, covered
  by high-base and RIP-relative dword differential tests.

The tests execute real generated ARM64 in an RX `GuestArena` on the development M3. They do not run
game code, modify game binaries, or claim that every x86-64 instruction is supported.

## Benchmarks

Host: Apple M3, macOS arm64, December 2026, `--release`. Run-to-run variance is expected on a
laptop. These are synthetic blocks, not game frame times.

### Generated code size

| Case | Part 3 (`None`) | Part 6 (`Basic`) | Change |
| --- | ---: | ---: | ---: |
| One `MOV r64, imm32` | 70 words / 280 B | 15 words / 60 B | -78.6% |
| 64 distinct `MOV r64, imm32` | 196 words / 784 B | 78 words / 312 B | -60.2% |
| 64 repeated identical `MOV` (CSE) | 196 words / 784 B | 46 words / 184 B | -76.5% |
| Marginal distinct MOV | 2 words / 8 B | 1 word / 4 B | -50% |

Representative full-block totals (prologue + operation + epilogue):

| Operation | `None` words | `Basic` words |
| --- | ---: | ---: |
| `MOV r64,r64` | 70 | 16 |
| `ADD r64,r64` | 98 | 51 |
| `AND`/`OR`/`XOR` | 86 | 35 |
| `CMP r64,r64` | 97 | 49 |
| `TEST r64,r64` | 85 | 33 |
| `INC r64` | 100 | 57 |
| `NEG r64` | 96 | 51 |
| `NOT r64` | 71 | 15 |
| `LEA r64,[rbx+16]` | 72 | 18 |
| `CMOVNE r64,r64` | 77 | 23 |
| `MOV r64,[rbx]` | 73 | 23 |
| `MOV [rbx],r64` | 73 | 22 |
| `ADD [rbx],r64` | 101 | 63 |
| `RET` | 70 | 19 |

The ALU rows are still dominated by explicit x86 flags. A single-operation block materialises the
final flags because a block exit is treated as a flag observer.

### Translation throughput

Corpora: 256 distinct `MOV r64, imm32` instructions, and 256 cycles of MOV/ADD/TEST/INC/SUB
(1,280 guest instructions).

| Corpus | `None` | `Basic` |
| --- | ---: | ---: |
| Simple | 63.0 ns/instr, 15.87M instr/s, 580 words | 65.5 ns/instr, 15.26M instr/s, 270 words |
| Mixed | 65.3 ns/instr, 15.30M instr/s, 4,446 words | 59.4 ns/instr, 16.83M instr/s, 1,077 words |

The mixed corpus improved about 9% in translation time and 76% in generated words. The simple corpus
is effectively unchanged; the analysis pass is visible when almost every instruction is a direct
MOV.

### JIT translation and hot execution

Three release runs of the three-instruction block `mov rax, 5; add rax, 3; ret`:

| Measurement | `None` | `Basic` |
| --- | ---: | ---: |
| Decode + translate | 14.7–17.1 µs | 8.8–12.0 µs |
| Cold interpreter | 8.2–24.4 µs | 4.3–5.0 µs |
| Page publish + first hot call | 9.0–12.4 µs | 10.8–14.1 µs |
| Hot run, per execution | 102.4–107.3 ns | 97.1–103.3 ns |
| Guest instructions/s through JIT | 28.0–29.3M | 29.0–30.9M |
| Generated code | 408 B / 102 words | 244 B / 61 words |
| Executable bytes | 408 | 244 |
| Reserved page | 16 KiB | 16 KiB |

The hot JIT run is only about 4% faster because the Rust dispatch, context construction and state
copy dominate a tiny block. Translation is about 41% faster by median, but compile-and-first-hot is
not consistently faster. The reservation remains one page per block.

### Direct generated-code execution

A direct host loop calls the generated function 5,000,000 times, with no JIT engine per-iteration
overhead. Block: `mov rax, 5; add rax, 3` (fallthrough; no RET, to avoid consuming the guest stack).

| Level | Code | Time per call | Guest instructions/s |
| --- | ---: | ---: | ---: |
| `None` | 100 words / 400 B | 4.83–7.09 ns | 282–415M |
| `Basic` | 54 words / 216 B | 2.10–2.43 ns | 824–951M |

This is the clearest CPU-time result: about 2.1–2.4× faster for a small block. It is a synthetic call
loop, not a game frame measurement.

### Memory and frame time

- Guest GPR context and generated ARM64 frame are unchanged for the scalar-only Part 6 build:
  96-byte frame. Part 8 uses a 224-byte frame for the vector save area.
- Generated code bytes fall as shown above. The JIT still reserves one host page (16 KiB on M3) per
  compiled block, so virtual reservation does not fall.
- Process RSS and heap high-water marks were not measured; the memory figures here are generated
  code bytes, the 96-byte scalar frame (Part 8 vector blocks use 224 bytes) and the 16 KiB page
  reservation.
- No existing Elvora game benchmark exercises this JIT backend in this workspace. The separate
  Performance Lab/VORTEX benchmark does not run this translator. Frame time and FPS for this
  pipeline were **not measured** and are not claimed.

## Remaining CPU bottlenecks

1. **Explicit x86 flags.** An ADD/SUB/compare with live flags is still roughly 30 ARM64 words. The
   next useful step is lazy flags or native NZCV for local conditions, but it changes the
   cross-block `GuestContext` flags contract.
2. **Block-boundary flags.** The final flag writer is materialised because the next block may read
   flags. Full compare-and-branch fusion needs a cross-block flag representation.
3. **JIT dispatch overhead.** A tiny block costs about 100 ns through `JitEngine::run`, while the
   generated call itself costs about 2 ns. Page pooling, block linking and a lighter dispatch loop
   are larger wins than more local peepholes.
4. **Byte/word and memory forms.** Partial-width writes, POP/PUSH and memory destinations still use
   scratch copies and flag helpers.
5. **One page per block.** The 16 KiB reservation per compiled block is unchanged.
6. **No general load elimination.** Direct unguarded memory and precise-fault semantics block
   forwarding/removal until the guest-memory contract has guard/fault recovery.
7. **No game measurement.** The CPU-bound game and FPS claim remains unproven.

## Part 8 integration report

Part 7 is complete at the library boundary. Part 8 should not assume the CPU backend is wired into
the product. The safe next steps are:

0. **Select the level explicitly.** Keep `JitConfig::optimization` visible in diagnostics. Use
   `OptimizationLevel::None` for differential runs and `Basic` for normal JIT. Keep the interpreter
   fallback.
1. **Wire the opt-in JIT/cache.** Pass the image SHA-256, choose an application-support namespace,
   probe RX/JIT entitlement, attach the cache, and expose `JitStats`/cache statistics. Do not clear
   unrelated caches. Cache identity now includes the optimisation level and
   `JIT_TRANSLATION_VERSION = 5` / `JIT_ABI_VERSION = 3`; older entries are rejected.
2. **Make guest memory safe.** Add the committed/guarded memory view before enabling more blocks.
   The current direct `memory_base + address` path can host-fault. Do not add memory elimination
   before fault recovery and alias rules exist.
3. **Add HLE and remaining page work.** Define the host-call ABI, then add page pooling, block
   linking and a shared cross-thread engine service. Part 7 already adds page leases and parallel
   batch publication; those are not a substitute for page reuse.
4. **Take the next CPU step only with a new contract.** Lazy flags/native NZCV, full compare+branch
   fusion and cross-block flag caching must preserve x86 flags at every block boundary and pass the
   same differential suite. Bump the translation version and cache namespace again.
5. **Measure a real title.** Use a reproducible scene, identical input, interpreter versus JIT, and
   report frame time only from that measurement. No FPS number is inherited from the synthetic
   benchmarks above.
6. **Keep the reference path.** `translate`/`translate_block` and `OptimizationLevel::None` must stay
   available as the correctness oracle.

## Reproduction

```sh
cd elvora-launcher/rust

cargo test -p arcane-cpu --lib
cargo clippy -p arcane-cpu --all-targets -- -D warnings
cargo fmt -p arcane-cpu --check

cargo test -p arcane-cpu --release --lib arm64::tests::measure_generated_code_size -- --ignored --nocapture
cargo test -p arcane-cpu --release --lib arm64::tests::measure_per_operation_code_size -- --ignored --nocapture
cargo test -p arcane-cpu --release --lib arm64::tests::benchmark_translation_throughput -- --ignored --nocapture
cargo test -p arcane-cpu --release --lib arm64::tests::benchmark_mixed_translation_throughput -- --ignored --nocapture
cargo test -p arcane-cpu --release --lib arm64::tests::execution::benchmark_hot_generated_code_before_after -- --ignored --nocapture
cargo test -p arcane-cpu --release --lib jit::tests::benchmark_optimization_before_after -- --ignored --nocapture
```
