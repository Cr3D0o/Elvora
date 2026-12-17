# Part 13 — Adaptive and profile-guided JIT optimisation

Status: implemented as an **opt-in** layer in `arcane-cpu::jit`. It is not wired into
`Engine::run`, HLE, the launcher or a game process. There is no game dump, VORTEX trace or
presented frame in this workspace. Synthetic JIT results are reported below; game FPS, frame-time
variance, CPU utilisation and application compatibility remain unverified.

## Compilation levels

| Level | Name | Code shape |
|---:|---|---|
| 0 | Interpreter | The existing cold/fallback interpreter. No RX page. |
| 1 | Direct | The Part 3 translator with `OptimizationLevel::None`. |
| 2 | Optimized | The existing Part 6 liveness/peephole pass with `Basic`. |
| 3 | Profile-guided | A profile-selected straight-line superblock using the `Basic` lowering. |

Level 3 does not invent a new emitter or x86 semantics. It re-plans a hot fallthrough block with a
larger instruction source bound, so the existing translator can cover the next straight-line
instructions. A normal block with a return, call or conditional jump cannot become a Level 3
candidate until profile evidence shows a fallthrough edge.

## Hot-path profile

`AdaptiveConfig` is disabled by default. When enabled, the engine records, per block:

- dispatch count and weighted guest instruction count;
- `Next`, `Jump`, `Call` and `Return` exit counts;
- the last fallthrough successor and the last measured successor for any exit kind;
- the current compilation level and last promotion attempt;
- failure text and recompile count for diagnostics.

No generated-code counters are inserted. The profile is updated after a block completes, so the
translated hot path has no extra instruction. The map is bounded by `max_profile_blocks` and evicts
the coldest profile. Profiles are not persisted.

`JitEngine::profile_snapshot()` returns a sorted copy. `JitEngine::adaptive_stats()` returns
promotion, recompile, failure, cooldown and Level 3 counters. `JitBlockInfo` also carries the level,
dispatch count, taken branches and fallthrough count.

## Promotion and safe replacement

A block is promoted only when:

- it has a live native page and no fallback;
- it was active in the current run epoch;
- its profile reached `level2_after` or `level3_after`;
- it is outside its cooldown;
- the pass and Level 3 page budgets allow it.

`JitEngine::maintain(memory, budget)` performs a bounded pass. `auto_maintain` can run one pass at
the end of a `run` call. This is a safe run boundary, not an autonomous worker thread. The caller
can also call `maintain` explicitly. Translation and publication happen on the engine owner thread
because the guest `Memory` and `JitEngine` are not `Send + Sync`.

`JitEngine::recompile_block(memory, address, target)` follows one staged sequence:

1. Plan and translate at the target level.
2. Re-check the instruction count and guest byte count.
3. Re-check the source fingerprint and lookahead window.
4. Publish a new RX page with the existing shape validation.
5. Swap the page and plan only after all checks pass.
6. Keep the old page alive through existing `JitPageLease` owners.
7. Keep the old page and record the failure if planning, translation, validation or publication
   fails.
8. Invalidate the old page if the source changed.

The old page is never unmapped while a lease holder can execute it. No unvalidated words are
published.

## Cache and versioning

Adaptive mode adds its code-shape settings to `cache_identity`: initial level, Level 3 minimum and
maximum instruction bounds and Level 3 source-byte bound. Standard mode keeps the Part 12 identity
unchanged. A runtime Level 3 promotion is intentionally **not** written to the persistent cache.
The cache has one entry per source address, and a failed or profile-guided replacement must never
overwrite a working lower-level entry. A restart loads the original deterministic entry and may
promote again from fresh profile evidence.

`CACHE_FORMAT_VERSION`, `JIT_TRANSLATION_VERSION` and `JIT_ABI_VERSION` are unchanged because the
cache file layout and generated ABI are unchanged. A Level 3 page is not a persisted code shape.

## Resource policy

- Adaptive compilation is disabled by default.
- `max_profile_blocks` bounds the profile map.
- `max_level3_blocks` bounds live Level 3 pages.
- `max_recompiles_per_pass` and `MaintenanceBudget` bound one pass.
- `cooldown_runs` prevents retry loops after a failed or successful attempt.
- `max_level3_instructions` and `max_level3_bytes` bound the superblock source.
- `JitEngine::metadata_bytes`, `executable_bytes` and `reserved_bytes` remain the memory
  diagnostics. No active page is evicted to make room for a promotion.
- `auto_maintain` runs at the end of a run, not during a generated block.

The current translator has no general register allocator, branch-layout IR, instruction fusion,
SIMD selection policy or function model. Those optimisations are not claimed. Level 3 is only
straight-line block fusion.

## Diagnostics

`arcane profile jit --adaptive --json` adds an `adaptive` object with:

- enabled state and configuration counters;
- profile snapshot (block address, executions, exits, level, failures);
- promotion and recompile totals;
- the bounded maintenance result and outcomes.

The report keeps `presented_frame: false`, `claimable: false` and `fps: null`. It is a synthetic
JIT diagnostic, not a game performance claim.

## Verification

Run from `elvora-launcher/rust`:

```text
cargo test -p arcane-cpu --lib
cargo test -p arcane --bins
cargo test --workspace -- --test-threads=1
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

The focused suite passes **308 passed / 15 ignored** in `arcane-cpu --lib`; the full workspace
serialized suite passes. Tests cover profile counts and branch outcomes, cold `Interpreter`
labelling, disabled-path identity, Level 1→2→3 transition, Level 1/2/3 observable-state
equivalence, superblock execution, old-page leases, failed promotion recovery (including a
post-planning failure), cooldown and pass-budget skips, source-change profile reset, Level 3
cache-entry preservation, automatic maintenance, bounded profile memory and Level 3 page limits,
cache identity separation and the CLI parser/report.

The focused CPU result before the final workspace run is recorded there. A parallel workspace run
can still hit the existing real-Metal queue test; a focused rerun and the serialized workspace run
are the accepted check.

## Synthetic measurements

Reproduce with:

```text
cargo test -p arcane-cpu --release --lib jit::tests::benchmark_adaptive_levels_and_profiling \
  -- --ignored --nocapture
```

Release benchmark, Apple M3, `--release`, 20,000 runs per sample, median of five samples:

| Workload | Time per JIT run |
|---|---:|
| Forced Level 1, six-add block | 425 ns |
| Forced Level 2, six-add block | 324 ns |
| Level 3 profile-guided superblock | 160 ns |
| Profiling off, one-instruction block | 130 ns |
| Profiling on, one-instruction block | 153 ns |

Each number is the median of five 20,000-run samples and includes whole JIT run dispatch. The
six-add workload demonstrates that replacing two dispatches with one superblock can reduce synthetic
dispatch cost. The one-instruction comparison shows about 23 ns of profile bookkeeping overhead on
a tiny block in this run. The two promotions in this workload took 28.3 µs (Level 2) and 12.0 µs
(Level 3) on the owner thread; those are construction and publication costs, not steady-state
frame costs. The Level 3 page had 260 generated bytes, the engine retained 676 executable bytes and
two 16 KiB page reservations. These are not game benchmarks and do not establish a universal
speedup. No FPS, 1% low or frame-time claim is made. Different hardware, toolchain versions and
background load will change the numbers.

## Remaining limitations

- Level 3 is straight-line superblock fusion only. There is no profile-directed branch layout,
  register allocation, SIMD selection or code placement.
- Indirect `JMP`/`CALL`, `HLT` and traps still stop the JIT.
- The JIT is not wired into the runtime or a game; adaptive promotion cannot improve gameplay until
  that integration exists.
- Persistent cache entries remain deterministic lower-level translations. Level 3 is not restored
  across launches.
- The scheduler uses the owner thread at a run boundary. There is no independent compilation
  thread or frame-deadline scheduler.
- No real application or game workload was available, so compatibility and frame-time effects are
  unmeasured.

## Part 14 handoff

1. Wire the adaptive engine into the runtime's actual dispatch loop and measure a real title.
2. Add a frame-deadline-aware maintenance scheduler with a bounded background translation queue.
3. Persist profile-guided translations only with an explicit profile identity and cache schema
   version.
4. Add profile-directed branch layout and a real register allocator before claiming those
   optimisations.
5. Test long-running gameplay, memory pressure and recompilation stability on identical hardware
   against the interpreter, standard JIT and Rosetta where an equivalent environment exists.
