# Dynamic JIT (Parts 4–7)

Status: the Part 4 JIT core, the Part 5 persistent cache, the Part 6 CPU optimiser, the Part 7
parallel compilation and page-lease layer, the Part 12 interpreter fallback and the Part 13
adaptive profile-guided layer are implemented in `arcane-cpu` and tested on Apple silicon. They are
**opt-in library layers**. They are not wired into `Engine::run`, `arcane-hle`, the launcher or a
game process. The interpreter remains the default execution path and the fallback. The cache is documented in [jit-cache.md](jit-cache.md), the optimiser in
[part6-optimisation.md](part6-optimisation.md), and the scheduler and leases in
[part7-concurrency.md](part7-concurrency.md). `JitConfig` selects `OptimizationLevel::Basic` by
default; `None` preserves the Part 3 fixed code shape for differential measurements.

The engine does not claim full x86-64 compatibility, a game frame-rate result, or a signed-app JIT
entitlement. It claims the tested integer/control subset on an M3, with anonymous RX code pages in
a `cargo test` process.

## Pipeline

```text
guest x86-64 bytes
  -> optional JitEngine::compile_blocks: plan on owner -> TranslationPool -> stage/validate -> publish
  -> live block map hit? (source fingerprint) -> hot page
  -> no live hit, optional persistent lookup:
       identity + source SHA-256 + code SHA-256 + RX envelope
       hit -> ExecutablePage -> hot page
  -> miss: Part 2 decode_at -> Vec<Instruction> (basic block)
  -> cold executions: existing Interpreter
  -> hot threshold: Part 6 analyze_block + translate_with_options
  -> TranslatedBlock { Vec<u32>, BlockEnd }
  -> ExecutablePage: PROT_NONE -> RW copy -> RX + sys_icache_invalidate
  -> after successful page publication: atomic .arcjit store (Part 5)
  -> extern "C" fn(*mut GuestContext)
  -> dispatcher: Next / Jump / Call / Return
```

The implementation is split into:

| File | Responsibility |
| --- | --- |
| `jit/engine.rs` | block planning, hotness, lookup/insertion, dispatch, budgets, statistics, parallel batch publication, adaptive maintenance and staged replacement |
| `jit/adaptive.rs` | opt-in block/branch profile, Levels 0–3, adaptive policy, budgets and outcomes |
| `jit/scheduler.rs` | fixed reusable translation pool, bounded chunk queue, batch results |
| `jit/memory.rs` | one-page RX publication, direct word copy, code-shape validation, i-cache synchronisation, page leases |
| `jit/cache/` | persistent identity, header format, integrity checks, atomic storage, eviction |
| `jit/error.rs` | explicit decode, translation, cache, memory, dispatch and cold-path failures |
| `jit/tests.rs` | real execution against a committed `GuestArena`, including cache restart tests |
| `jit/cache/tests.rs` | cache format, corruption, versioning, eviction and concurrency tests |

## Basic-block planning

`JitEngine::plan_block` decodes from the current guest RIP with `decode_at`. A block ends at the
first control-flow instruction (`ends_block`), at `max_block_instructions`, or at
`max_block_bytes`. A direct `JMP`/`Jcc`/`CALL`/`RET` supplies the static `BlockEnd` used by the cold
path and diagnostics.

Decode is fail-closed. A truncated instruction is an error. A clean end of committed source bytes
after at least one complete instruction is accepted as a fallthrough. Indirect jumps, indirect
calls, `hlt` and traps are rejected before execution because the Part 3 dispatcher does not support
their exit shape.

The block fingerprint is FNV-1a over the source bytes in the block plus up to one maximum-length
instruction of readable lookahead. The lookahead catches a changed fallthrough boundary even when
the old block bytes are unchanged; the readable length is compared too. The fingerprint is checked
before a cached plan or page is reused. A changed fingerprint drops the old executable page and
replans the block; the new block starts cold again.

## Hotness threshold

`JitConfig::hot_threshold` defaults to 2. The first two encounters with a block execute in the
interpreter. The next encounter translates and publishes code, then executes it. A block that runs
once pays no Part 3 translation cost and receives no executable memory. `JitConfig::optimization`
defaults to `OptimizationLevel::Basic`; `None` is the legacy differential path. The level is part of
the persistent-cache identity, so a namespace cannot mix the two code shapes.

The base counter remains deliberately simple. Part 13 adds an opt-in adaptive layer with bounded
block/branch profiles, Levels 0–3, a cooldown, a maintenance budget and staged page replacement.
It is disabled by default; see [part13-adaptive.md](part13-adaptive.md). The live block map is
bounded by `max_cached_blocks`; the engine returns `JitError::CacheFull` rather than evicting a
live page. The optional Part 5 layer stores a verified
entry on disk after the page is published and restores it before decode/translation on a later run.
Persistent entries have their own `CacheLimits` and LRU eviction; evicting a file never invalidates a
live page. See [jit-cache.md](jit-cache.md).

## Dispatch and calls

`JitEngine::run` owns a call-depth counter, not the generated code:

- `Next` and `Jump` dispatch to `context.exit_target`.
- `Call` increments the depth and dispatches to the target.
- `Return` decrements a non-zero depth, or stops the run at depth zero.
- A top-level `Return` produces `JitStop::Return`.

The guest stack is updated by Part 3 for `PUSH`/`POP`/`CALL`/`RET`. There is no separate host
stack switch, no indirect call support, and no function-signature recovery. A run is bounded by
`max_blocks_per_run` and `max_instructions_per_run`, so a guest loop cannot block the host forever.

Cold blocks use a fresh `Interpreter` limited to that block's instruction count. A hot block that
the ARM64 backend rejects uses the same interpreter fallback by default (`interpreter_fallback`),
with fallback counters and no generated page or persistent-cache entry. The caller has no HLE host
table in these temporary interpreters yet; a host-token call is therefore outside this Part 4
interface. The translated hot path never calls host code.

## Generated-code ABI and state

Part 3 defines the ABI. A block is `extern "C" fn(*mut GuestContext)` with AAPCS64 prologue and
epilogue. The context contains the 16 guest GPRs, packed x86 flags, the host memory base, and the
runtime exit kind/target. The legacy path saves and restores the fixed callee-saved set. The
optimised path builds its prologue after the body and saves only the callee-saved scratch registers
it used, plus x19 (the page-envelope word), x25 when flags are used, x26 when memory is used, and
x27 before replacing it with the context pointer. It saves x30 only if a complex lowering allocates
it as scratch; otherwise x30 remains the caller's link register. It uses only the documented
x16/x17 exit registers.

The JIT copies GPRs, flags, RIP, XMM/YMM and MXCSR between `GuestState` and `GuestContext`. It does
not copy GS or FS bases into generated code; segment-addressed instructions are rejected by the
translator and use the interpreter fallback. The cold path installs the caller's GS/FS bases into
its temporary interpreter so those fields are not reset. See the Part 12 fallback rules in
[part12-compatibility.md](part12-compatibility.md).

Generated memory operands use `memory_base + guest_address` directly. `memory_base` must be the
committed host mapping for guest address zero; a null base is rejected. The JIT does not own or
remap guest memory.

## Executable memory

`ExecutablePage::new`:

1. Reserves one anonymous page as `PROT_NONE`.
2. Commits it writable (`PROT_READ | PROT_WRITE`).
3. Validates a non-empty Part 3 block shape: the prologue that saves `x19` before replacing `x27`,
   a final `ret`, a word count that fits one host page, and a complete word byte length.
4. Copies little-endian words.
5. Changes the whole page to `PROT_READ | PROT_EXEC`.
6. Calls `sys_icache_invalidate` on macOS.
7. Returns the page only after all steps succeed.

There is no permanently writable-and-executable page and no RWX mapping. A failure at any step drops
the reservation; no page enters the cache. `GuestArena`'s owner performs `munmap` when a block is
invalidated or the engine is dropped. The engine holds one page per compiled block in this MVP; a
16 KiB page on M3 is mostly reservation, not resident code.

The process does not disable SIP, hardened runtime, or any macOS protection. A hardened/signed
launcher without a JIT entitlement may refuse the RX transition. `JitEngine::run` returns
`JitError::ExecutableMemory` in that case; the caller must keep the interpreter path.

## Validation and safety boundaries

Implemented:

- Source bounds: a block cannot exceed configured decode/byte limits.
- Code bounds: generated bytes must fit the one-page reservation.
- Block-shape validation before publication.
- Lazy translation and page publication; a partially compiled block is never published.
- Fingerprint invalidation for replaced source.
- Page drop on invalidation/cache replacement.
- Dispatch budgets and explicit invalid-exit handling.
- Null memory-base rejection.
- A cold path that never executes a partially translated page.

Not implemented, and therefore explicit limitations:

- **Guest memory bounds or host fault recovery.** Generated loads/stores are direct. A guest
  address outside the committed mapping can fault the host process. There is no guard page,
  exception table, signal recovery, or guest-protection check. A production caller must map or
  guard all code/data it dispatches, or use the interpreter for untrusted pages.
- **Deep AArch64 validation.** The page validates the Part 3 function shape and bounds, not every
  ARM64 instruction. The translator is the trust boundary. A future accepted-code verifier should
  decode the words or use a signed translation contract before accepting code from an untrusted
  source.
- **Self-modifying code during a block.** Source changes between blocks are detected. A store to
  the currently executing block cannot change that block until the next dispatch; there is no
  mid-block trap or code invalidation signal.
- **Thread safety.** `JitEngine` is single-threaded. The cache and invalidation API require
  external serialisation. Pages are immutable while published, but concurrent invalidation and
  execution are not supported.
- **Host calls / HLE.** The JIT has no host-call ABI yet. Calls are guest direct calls only.
- **Indirect control flow, SIMD, x87, atomics, string operations.** Outside the Part 3 subset; an
  unsupported block is rejected, not guessed.
- **`hlt` and traps.** Rejected during block planning.
- **Page pooling, relocation, block linking, cross-block optimisation.** Page pooling, relocation
  and block linking are deferred beyond Part 7; Part 7 adds parallel batch publication and page
  leases. The Part 5 persistent cache is implemented; its crash-durability, cross-process and
  deep-code-verification limits are in [jit-cache.md](jit-cache.md). Part 6 safe local peepholes are
  implemented and documented in [part6-optimisation.md](part6-optimisation.md).

## Verification

Commands:

```sh
cd elvora-launcher/rust
cargo test -p arcane-cpu --lib jit
cargo test -p arcane-cpu --lib
cargo clippy -p arcane-cpu --all-targets -- -D warnings
```

The JIT tests cover:

- arithmetic and flag-visible results;
- GPR, flags, XMM/YMM, MXCSR, GS/FS preservation;
- memory loads/stores;
- taken and not-taken conditional branches;
- unconditional jump;
- direct call/return and function boundaries;
- multiple blocks and a counted loop;
- threshold deferral of translation and executable memory;
- translation failure, unsupported control, invalid decode;
- source replacement and stale-page removal;
- page invalidation/cleanup, cache bound, block and instruction budgets;
- null memory-base rejection;
- RX protection and block-shape validation;
- adaptive profile counts, level transitions, superblock replacement, lease survival,
  failed-promotion recovery, cache-entry preservation and bounded profile memory;
- persistent cache creation, lookup and restart restoration;
- source changes, version/config mismatches, corrupt files, eviction and cleanup;
- concurrent cache access, failed translation and invalid cached code shape;
- cached-versus-fresh equivalence.

All expected values are independently stated x86-64 results, not values read back from the JIT.

## Measurements

Release build, M3, 2026-12-09, one 3-instruction block (`mov rax, 5; add rax, 3; ret`). The Part 6
default (`OptimizationLevel::Basic`) produces 244 bytes / 61 words, translates in 8.8–12.0 µs and
runs at 97–103 ns per JIT execution in three runs. The table below is the Part 4 baseline with
`OptimizationLevel::None`; the full before/after table is in
[part6-optimisation.md](part6-optimisation.md#benchmarks).

### Part 4 baseline (`OptimizationLevel::None`)

| Measurement | Result |
| --- | --- |
| Decode + translation (`measure_translation`) | 77.083 µs |
| Cold interpreter execution | 33.083 µs |
| Page publish + first hot call | 12.916 µs |
| Hot execution, median of five 10,000-run batches | 1.506125 ms |
| Mean hot execution | 150 ns |
| Fastest hot batch mean | 135 ns |
| Generated code | 408 bytes / 102 ARM64 words |
| Executable pages | 1 |
| Resident generated bytes | 408 |
| Virtual page reservation | one host page (16 KiB on M3) |

The hot figure includes the Rust `run` entry, context construction, one generated call, exit decode
and state copy. For this 3-instruction block the median is about 6.7 million tiny-run dispatches per
second, or about 20 million guest instructions per second. It is not a general throughput claim, a
game benchmark, an FPS claim, or a comparison with the interpreter on a commercial title. The
translation figure includes Part 2 decode and Part 3 lowering. Timings vary between runs and with
host load; treat these as one release-build observation, not a stable hardware specification.

Reproduce with:

```sh
cargo test -p arcane-cpu --release --lib jit::tests::benchmark_jit_latency_and_size \
  -- --ignored --nocapture
```

The Part 5 cache has its own benchmark and measurements:

```sh
cargo test -p arcane-cpu --release --lib jit::tests::benchmark_persistent \
  -- --ignored --nocapture
```

See [jit-cache.md](jit-cache.md#measurements) for startup, lookup, hit/miss, disk and memory numbers.

## Part 7 implementation and Part 8 handoff

Part 7 adds `TranslationPool`, `JitEngine::compile_blocks` and `JitPageLease` without changing the
normal `JitEngine::run` semantics. Planning stays on the owner thread because `Memory` is not
`Send`/`Sync`; independent decoded blocks are translated in a reusable bounded pool. Page leases
keep code mapped after invalidation, while the normal hot path still uses its exclusive `&mut self`
borrow without an `Arc` clone per block. Implementation, invariants, tests, memory results and
limits are in [part7-concurrency.md](part7-concurrency.md).

Part 13 adds adaptive profiling, Level 1/2 promotion, Level 3 straight-line superblock replacement,
safe leases, failure retention and cache-identity separation in
[part13-adaptive.md](part13-adaptive.md). It does not claim branch layout, register allocation,
SIMD selection, game FPS or a real application result.

Part 14 should add the missing integration work: a shared engine/cache service, a signed-app RX
probe, a committed guest-memory contract, an HLE host-call bridge, frame-deadline maintenance,
safe page pooling after quiescence, block linking, broader guest coverage, and a reproducible game
benchmark. Keep the Part 6 `None` differential path and the current fallback paths. Do not inherit
an FPS claim from the synthetic parallel-translation benchmark.

