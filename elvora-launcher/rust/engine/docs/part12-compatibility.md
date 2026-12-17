# Part 12 — x86-64 compatibility expansion

Status: Part 12 adds native `BSWAP` lowering, a tested interpreter fallback for hot JIT blocks, exact
unsupported-instruction context, and a generated family-level coverage report. The available tree
has no game dump, real application executable or instruction-frequency trace, so real-application
compatibility and FPS results remain unavailable.

Estimate announced before implementation: **15–25 engineer-days / 8–16 agent-hours** for a verified
expansion against the available decoder, JIT and test data. Full x86-64 compatibility, AVX-512 and
real-game validation remain **60–120+ engineer-days**.

## What changed

### BSWAP native lowering

`BSWAP r32/r64` now translates to ARM64 `REV W/X` instead of stopping at the translator.
The 32-bit form zero-extends into the 64-bit guest register; the 64-bit form reverses all eight
bytes. Flags are unchanged. A translation and execution test covers both widths and flag
preservation.

### Hot-JIT interpreter fallback

`JitConfig::interpreter_fallback` is now **on by default**. When a block reaches its hotness
threshold and the ARM64 backend rejects its translation, the JIT runs that block through the
existing interpreter instead of returning `JitError::Translation`.

- The fallback executes the same decoded block with the existing interpreter and the same guest
  state. It changes performance, not instruction semantics.
- It records `fallback_blocks` and `fallback_instructions` per run and in cumulative `JitStats`.
- `JitBlockInfo` marks the block with `fallback: true`, keeps `compiled: false`, and records the
  backend reason. No generated page and no persistent-cache entry are created.
- Decode errors and unsupported control flow remain hard errors. The planner cannot produce a safe
  fallback block for indirect `JMP`/`CALL` or `HLT`.
- `interpreter_fallback: false` restores the previous fail-fast behavior.
- Translated and already-compiled blocks do not take the fallback path. The normal hot path has no
  new clock read and no per-instruction work.

This makes the interpreter-tested scalar families usable after a hot block would otherwise abort:
`ADC`/`SBB`, shifts and rotates, `MUL`/`IMUL`/`DIV`/`IDIV`, bit test/scan/count, selected BMI1/BMI2,
`LOCK`/`XCHG`/`CMPXCHG`/`XADD`, fences, `CPUID`/`RDTSC`, string operations and GS/FS addressing.

### Unsupported-instruction context

`Interpreter::last_unsupported()` returns an `UnsupportedDiagnostic` with:

- the exact instruction address and opcode;
- up to 15 readable source bytes;
- a copy of the guest state at the failing instruction, with RIP reset to its start;
- the number of instructions retired before the failure.

The capture happens only on the error path. The normal execution path does not copy registers or
fetch bytes. Existing `CpuError::Unsupported` values and their text are unchanged.

### Coverage report

`arcane cpu-coverage [--json]` prints the reviewed family matrix. It is a family-level manifest,
not an opcode census or a frequency trace. The current result is:

| Measure | Count |
|---|---:|
| Families | 22 |
| Decoder full support | 14 |
| Decoder partial support | 6 |
| Decoder explicit unsupported | 2 |
| Translator full support | 4 |
| Hot-JIT families using interpreter fallback | 10 |

The matrix separates decoder, interpreter, ARM64 translator and hot-JIT behavior. A partial family
is not a claim that every form in the family works. AVX-512/EVEX and x87/MMX are explicitly
unsupported.

## Verification

- `cargo test -p arcane-cpu --lib`: **296 passed, 14 ignored**.
- `cargo test -p arcane --bins`: **35 passed**.
- New tests cover BSWAP for both widths and flag preservation, fallback state and counters,
  disabled fallback, locked atomic state, GS base preservation, no persistent cache entry,
  unsupported bytes/registers/instruction count, and all coverage-manifest rows.
- `cargo test --workspace -- --test-threads=1`, workspace Clippy and `cargo fmt --all --check` pass.
- A parallel workspace run hit one existing real-Metal queue test
  (`a_real_queue_signal_advances_the_fence_after_metal_completes`); the focused rerun passed. The
  serialized workspace run passed. It is unrelated to the CPU changes.
- `arcane cpu-coverage --json` produces 22 rows.
- `arcane profile jit --iterations 5000 --json` still runs the translated synthetic block and reports
  `interpreter_fallback: true`.
- Existing instruction, flag, SIMD, atomic, TLS, cache and JIT tests remain green.

## Performance

The translated block path is unchanged. The only added hot-path state is a boolean configuration
field and fallback counters; the unsupported-context capture is error-only.

The Part 11 synthetic JIT run measured 96–118 ns per hot execution before this change. After the
change, repeated 5,000-run samples measured **157 ns** in one loaded run; translation and execution
are not comparable across load conditions. No speed claim is made. A retained collected range is
**96–157 ns**, which is noise around the same generated block, not evidence of a regression or
improvement.

A release benchmark of 20,000 blocks, with a median of five samples, measured **199 ns/block** for
a translated `BSWAP` block and **251 ns/block** for an interpreter-fallback `ADC` block. Both
numbers include the JIT run dispatch; they compare different instructions and are not a
like-for-like speed ratio. The fallback is interpreter speed, not native speed. No frame-time or
FPS claim is possible because no presented game frame exists.

## Available application evidence

No real game dump, packaged application or instruction-frequency trace is present in this workspace.
Recorded real-title evidence in `docs/xbox-support-dlls.md` and `docs/gta6-runtime-status.md` reports 150M–290M
instruction runs that stopped at an instruction or frame budget, not at an unsupported CPU opcode.
That evidence does not identify a missing instruction family, so this part does not invent a
frequency priority.

The real GTA VI path is external and cannot be verified from this tree. No game file was read or
modified.

## Remaining limitations

- AVX-512/EVEX, x87 and MMX are not implemented.
- Only `BSWAP` gains native lowering here; the other families still use the interpreter or
  fallback.
- The scheduler thread path does not install a per-thread GS/FS/TEB base. The loader and dispatch
  paths do; the scheduler path remains a Part 13 state task.
- Indirect `JMP`/`CALL` and `HLT` still stop the JIT because no bounded interpreter block API exists.
- LOCK operations remain serialised by one process-wide interpreter lock; there is no generated
  atomic lowering.
- MXCSR rounding, FTZ/DAZ and alignment-fault contracts remain incomplete.
- The coverage matrix is family-level. It does not count every opcode or measure real frequency.
- No Rosetta comparison is possible without an equivalent workload and environment.

## Part 13 handoff

1. Supply a lawful game dump or VORTEX trace and run an opcode histogram before choosing more
   instruction families.
2. Add a bounded interpreter block API for indirect control and `HLT` fallback.
3. Fix the scheduler TEB/GS/FS installation and test a guest thread reading its TEB.
4. Add translator lowering for the highest-frequency fallback families with independent flag tests.
5. Add MXCSR rounding/FTZ and precise alignment/fault behavior before claiming SSE FP compatibility.
6. Run the same title, scene and settings on the interpreter, JIT and Rosetta only where an
   equivalent environment exists. Measure FPS and frame time only then.
