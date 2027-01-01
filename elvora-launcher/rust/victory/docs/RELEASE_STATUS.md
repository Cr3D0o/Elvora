# Release status — VIctory 4 GB v0.6.1 (Parts 8–10 working tree)

- Semantic version: **0.6.1** (previous tag `v0.6.0`)
- Release title: **Elvora v0.6.1 — Part 8: GPU Synchronisation & Crash Recovery**
- Canonical repository: [`Cr3D0o/Elvora`](https://github.com/Cr3D0o/Elvora), subtree
  `elvora-launcher/rust/victory/` on `main` (latest bundled tree: Part 10). The former [`Cr3D0o/victory-4gb`](https://github.com/Cr3D0o/victory-4gb)
  fork and its `codex/fps20-4gb` branch are historical; commit `6660742` is the
  imported Part 9 source. See [GTA VI on 4 GB cards](../../../../docs/gta6-4gb-runtime.md).
- Historical release tag: `v0.6.1` on the former fork's `codex/fps20-4gb` branch.
  The Part 8 code commit is `2449295ae191a499f942fc7d3858c9ded79137ec`.
- Historical GitHub release on the former fork:
  [`v0.6.1`](https://github.com/Cr3D0o/victory-4gb/releases/tag/v0.6.1)
  - Download:
    [`elvora-v0.6.1-windows-x86_64.zip`](https://github.com/Cr3D0o/victory-4gb/releases/download/v0.6.1/elvora-v0.6.1-windows-x86_64.zip)
  - Contents: `victory.exe`, `README.md` (redesigned landing page),
    `CHANGELOG.md` (Part 8 and redesign notes)
  - Archive SHA-256:
    `559719336bd292f083a8d7bec6dba0c8a5ce6476dbea5acaf8db173ada39d56f`
  - `victory.exe` SHA-256:
    `af93adfc69b399ffec913da178bf4a23858d1e386313ddcfb9042dce9f1860b9`
- Local artifact: `target/elvora-v0.6.1-windows-x86_64.zip` (`target/` is
  ignored by git).
- Upstream publication: **blocked**. The upstream repository
  `Dathinel/victory-4gb` denies push access to `Cr3D0o` (HTTP 403,
  `remote: Permission to Dathinel/victory-4gb.git denied to Cr3D0o.`). The
  runtime now lives in `Cr3D0o/Elvora` at `elvora-launcher/rust/victory/`; the former fork is
  kept as historical evidence.

## Part 10 working tree (bundled; acceptance not met)

Part 10 audits Parts 1–9 and attempts full GTA VI world-load recovery on the
8 GB M3. Its changes are in this bundled runtime on Elvora `main` and ship in
Elvora's `v0.16.0-rc.1` preview; the runtime workspace version stays `0.6.1`.
**Part 10 is not acceptance-complete.** GTA VI still stops in `Prestream`, and
the two remaining failure modes are reproduced below.

### Initial diagnostic report

**Working components (verified in source and tests).** The Part 8 tracker
(`sync.rs`), virtual fences (`fence.rs`), queue wrappers (`queue.rs`), Part 7
submission planner (`submit.rs`), Part 9 ExecuteIndirect waiting and shader
clamps, host relay/late-copy paths, adaptive memory accounting and pools,
shadow range windows, Metal limit reporting and base crash reporting all
build and pass their Wine suites. The Part 9 fixes are present: post-paid
indirect wait budget, explicit indirect rejection reasons, whole-copy pressure
eviction, measured `maxWired`/`currentWired` logging and the
`VICTORY_INPLACE=2` warning. The texture/entry cache spares drop to zero near
the card target, over it or while RAM is short (observed pool 448 MB with 2
spares before the fix, 256 MB with 0 spares in the Part 10 run).

**Failed components and remaining blockers.**

1. **Metal 4 command-queue out of memory (external D3DMetal limit).** The
   final pulse before exit logged `MTL4CommandQueueErrorDomain Code=3
   Insufficient Memory (kIOGPUCommandBufferCallbackErrorOutOfMemory)` with
   `currentWired 5315 MiB` against measured `maxWired 5461 MiB`
   (`5,726,633,984` bytes). The command buffer completion error is generated
   by D3DMetal and bypasses D3D12, so the runtime cannot read it as a D3D12
   failure, reset the device or retry it. The run ended with exit code 5.
2. **Title-generated code access violation `0xc0000005`.** Reproduced at
   `0x2126bd453`, an address not mapped in the Windows address space (outside
   every loaded PE image and `VirtualQuery` mapping). The faulting read was
   `0x7feb6f800000`; registers were `rbx 0x7feb6f71e000`, `rsi 0xe16b8`,
   `r15 0x3ff58`, `r13 0x2126bce04`. `0x7feb6f800000 - (rbx + rsi)` is
   `0x948` (2,376 bytes), so the faulting read landed 2,376 bytes past the end
   of the mapped range ending at `0x7feb6f800000` (the range from
   `rbx=0x7feb6f71e000` to `0x7feb6f800000` is `0xe2000` bytes). The address pattern matches the saved user
   crashes (`0x20e60a45f`, `0x2125f545f`) and is consistent with
   Rosetta/Wine-translated or generated code that Windows memory queries
   cannot resolve. The cause in the title/translation path is **not fixed**.
3. **World-load shader and pipeline gaps.** The run logged 2 `E5017` errors in
   the ambient `GATHER` pass (indexed TGSM store) and 367 D3DMetal
   `Failed to compile a pipeline, marking PSO(...) as no-op` lines (373 unique
   PSO ids appear in the log overall, including 6 that compiled). The final world-load pulse had 1,208 draws,
   1,048 dropped draws without a host pipeline, 862 indirect calls and
   cumulative `skipped_indirect=5175`.
4. **`Unsignaled CrossQueueBarrier` label.** The text does not exist in the
   runtime source. It is emitted by the title's own WER debug block with a
   title hash (`cf82834d` in the earlier audit log; `f8dcd913` in this run).
   No runtime API exposes that title barrier id, so it cannot be mapped to a
   tracker queue. The Part 10 tracker fixes address the real per-value
   producer bookkeeping; the run reported 0 failed fences
   (`82/81/0` signalled/completed/failed, one flight outstanding at the final
   window).

**Reproduction steps.** On Apple M3 8 GB with the CrossOver Wine + D3DMetal
stack, isolated title data copy under `/tmp` (never the real saves):

```sh
cd elvora-launcher/rust/victory
VICTORY_SET=16gb VICTORY_PRECOMPILE=never VICTORY_SKIP_BUILD=1 \
VICTORY_DATA_DIR='Z:\tmp\victory-diag-data' VICTORY_KEYS=26:Enter \
tools/macos/victory.sh run "$HOME/Library/Caches/Elvora/Victory/GTA6-stage/game_scarlett_master.exe" \
  --console series-s --execute
```

The title reaches `Prestream` (`fbk_stry000_FBK_STRY000_INTRO_min`), logs
the access violation, survives through the title WER path, then exits 5
after the Metal OOM. Estimated work: initial audit and the concrete fixes
below took about 1–2 engineering days; validation and documentation about
1 day; removing the external D3DMetal wired-memory ceiling or reducing the
title's world-load working set needs a separate memory-architecture project
and is not estimated as a small fix.

### Implemented in Part 10

- **Part 6 admission/accounting follow-up:** host-texture copies and twins,
  texture and staging pool blocks, tile heaps, render-target host textures,
  ambient and alias compute buffers, and indirect budgets/scratch/batches now
  pass through `mem::reserve` before allocation and count in `render_targets`,
  `compute`, `indirect` (or `host_textures` for filled copies and tile heaps).
  Refusals are recoverable and retryable; tests cover admission, buckets,
  events and release. See `docs/architecture.md` Part 6.
- **Synchronisation bookkeeping (`sync.rs`):** `FenceRecord` now stores the
  producer queue per fence value (`producer_queues`, bounded to 64 entries)
  and `submit_with_fence`/`bind_fence` record the submitter queue.
  `stall_queue` only fails waiters whose expected value is produced by the
  stalled queue (or that wait on it), instead of using the single last
  producer queue. Crash snapshots report `producer_q=` per unresolved fence,
  and timeout reports propagate fences failed through `stall_queue`. Added a
  multi-producer per-value stall test and a 2,000-submission synthetic
  long-duration tracker test. This does not change D3D12 barrier semantics
  and removes no barrier.
- **Crash diagnostics (`victory-loader/src/crash.rs`):** reports add
  `rip`, `rflags` and `mxcsr`; `locate` names executable anonymous mappings
  as dynamic code and prints unmapped addresses as `[unmapped]`;
  `memory_at` reports the region range and searches back up to 1 MiB for
  the previous mapping on a fault just past an allocation; leaf stack
  unwinding only follows executable return addresses. Existing registers,
  stack frames and memory dump hooks stay in place.
- **Unhandled-filter re-entry guard (`victory-hle/src/modules/kernel.rs`):**
  a per-thread guard stops recursive calls into the title's unhandled
  exception filter when its own WER/dbghelp handler faults. In the Part 10
  run this logged the dbghelp `0xc0000005` once instead of a recursion loop.
- **Unified memory admission (`mem.rs`):** on unified memory, both host and
  GPU admissions, including essential/pending work and peer reservations,
  are held to the card target (`maxWired` less the headroom reserve), never
  the raw maxWired budget. Dedicated-GPU admission semantics are unchanged.
  Combined with the existing physical-memory soft/hard limits and RAM-short
  policy, the layer does not treat `maxWired` as free application memory.
- **Part 10 validation suite (`tools/macos/validate-part10.sh`):** builds the
  Wine test binaries and runs 14 unit/bookkeeping checks mapped to the 14
  Part 10 areas (device setup table, queue/fence bookkeeping, resource layout,
  host copies, compute clamp shader compile, ExecuteIndirect units, CPU
  pipeline translation, cross-queue tracker, submission split bookkeeping,
  completion tracker, reclaim, memory pressure, synthetic long-duration
  soak), plus crash diagnostics. A check fails when its filter passes 0
  tests. This is not a live D3D12/D3DMetal/Metal run.
- **Runtime default kept from the Part 9 follow-up:** `VICTORY_POKE` defaults
  to `71b6330:1` for `game_scarlett_master.exe` when unset; an empty value
  disables it.

### Part 10 verification

`tools/macos/validate-part10.sh` (Wine, `--test-threads=1`):
**15 checks passed, 0 failed** — 14 unit/bookkeeping checks mapped to the 14
Part 10 validation areas plus crash diagnostics. Each check now fails if its
filter matches 0 tests; the WARP dispatch test is no longer counted as compute
dispatch (only the compute clamp shader compile is counted). Per-check counts
after the fixes are in the script output: sync 22, crash 20, mem 17/1 ignored,
cardmem 8, shadow memory 19/1 ignored, indirect 27/10 ignored, submit 21/1
ignored, queue 5, fence 3, relay 4, late 4, submit host 7, pipeline 7+3, plus
focused resource, clamp and long-duration tests. **These are deterministic
unit/API/bookkeeping tests, not a live D3D12/D3DMetal or Metal hardware run:**
no check creates a real GPU device or submits a Metal command buffer; check
01 is the static device setup table, check 06 only compiles clamp shaders
(WARP is unavailable in this Wine prefix, so WARP-assisted indirect tests
early-return), and checks 10/11/14 are submission/completion bookkeeping.
The optional `tests/replay.rs` D3D12/D3DMetal integration test still fails
under Wine at its first shader compile (`E5017` unbounded resource arrays),
so it is excluded from the passing suite. `cargo check --release -p victory-hle`
passes; its unit-test target currently fails to compile earlier in the
unrelated audio module (`IMMDevice::OpenPropertyStore`), so the filter guard's
unit test was not executed (the guard compiled in the library and is covered
by the live run above).

### GTA VI Part 10 direct-launch comparison

Conditions as in Reproduction steps (Wine + D3DMetal, Apple M3 8 GB, 16 GB
switch set, isolated data copy). The original 14:24 run is the saved user
crash; the Part 9 column is the 14:24-baseline comparison documented below.

| Metric | Part 9 14:24 baseline | Part 10 run |
| --- | --- | --- |
| First frame | startup screen, 30 fps | 2 host frames at 1.09 s; startup screen 30 fps |
| Title state at report | world-load frame 3415 (`Prestream`) | title WER at 1m37s, frame 1068, `Prestream`, `fbk_stry000_FBK_STRY000_INTRO_min`, `Unsignaled CrossQueueBarrier: f8dcd913` |
| Title access violation | after Metal OOM in saved log | `0xc0000005` at `0x2126bd453` reading `0x7feb6f800000` (unmapped); dbghelp secondary contained once |
| World-load pulse | 0.1 fps, 554 draws, 786 dropped, 539 indirect | 0.076 fps, 13,176.9 ms/frame, 1,208 draws, 1,048 dropped, 862 indirect; cumulative direct_cs 1,597 / indirect_cs 469 / indirect_graphics 6,107 / skipped_indirect 5,175; 25 depth-UAV textures, 25 depth twins |
| Shader diagnostics | 0 E5017, 0 E5005, 0 indirect drops | 2 E5017 (ambient GATHER indexed TGSM store), 0 E5005, 367 PSOs marked no-op (373 PSO ids overall) |
| Metal limits | maxWired 5,726,633,984 B (5461 MiB), descriptorBytes unavailable | maxWired 5461 MiB; currentWired 5315 MiB at exit; descriptorBytes unavailable |
| Host title copies / accounting | shadow live 45,056 KiB, peak 49,152 KiB; host textures up to 1,975 MB | shadow live 3,348,352 KiB ≈ 3,270 MiB (3,963 buffers; peak 3,708,800 KiB ≈ 3,622 MiB; largest allocation 184,320 KiB = 180 MiB); 598,046 KiB served by ranges of 747,716 KiB; 621 windows materialised, 546 active cached (2,984 MB accounted); host textures 857 MB; staging 64 MB; accounted host 4,191 MB (shadow 3,269 MB), GPU 256 MB |
| Card allocations / pools | texture pool 1,472 MB (earlier baseline); card use ~5.3 GB at OOM | texture pool 256 MB with 0 spare; staging 64 MB with 0 spare; RAM short 1,457 MB; admissions 4,072/4,970 (898 policy refusals, 0 card/budget/overflow refusals); evictions 21 (84 MB); reclaimed 768 MB in 8 passes |
| GPU submission failures / fences | 0 E5017/E5005, 0 indirect drops | 0 submission failures (fence 0), 82 requests / 302 parts / 5,381 commands / 17,088 refs; fences signalled/completed/failed 82/81/0; 63 deferred; 14 oversized atomic runs |
| Metal result | Metal 4 `Insufficient Memory` at 02:40:05, killed at 420 s (rc -9) | Metal 4 `Insufficient Memory (kIOGPUCommandBufferCallbackErrorOutOfMemory)` at 06:09:03; process exit 5 |
| CPU / memory utilisation | not directly recorded | not directly recorded; no swap-out metric in this run; RAM short 1,457 MB |

**Outcome:** the Part 10 run restored a much heavier world-load submission
load than the old `frames=27, draws=3, dropped=230, indirect=239` failure and
the title reached the same `Prestream` stage, but it did **not** progress
beyond `Prestream`, did not complete world loading and did not avoid the
Metal OOM. The reproduced title `0xc0000005` and the external D3DMetal
wired-memory error remain the precise blockers.

## Part 9 working tree (unreleased)

Part 9 is included in the imported `elvora-launcher/rust/victory/` subtree in the Elvora
repository (from historical commit `6660742`), but is **not
acceptance-complete** and has no release tag, archive or version bump. The
latest published release remains v0.6.1 (Part 8, above). The workspace version
stays `0.6.1`; the release artifact hashes above still describe Part 8.

### Implemented

- ExecuteIndirect pipelines use a separate frame wait budget
  (`VICTORY_INDIRECT_WAIT_MS`, default 10,000 ms) with post-paid accounting for
  indirect waiters, so one thread no longer reserves the whole budget and
  starves other recording threads. `draw::State::execute_indirect` returns a
  rejection `Reason` and `list` logs throttled drops with that reason.
- Existing indexed-TGSM argument clamp and ambient `GetDimensions` fixes pass
  their Wine compile tests. The final direct-launch run logged 0 E5017 and 0
  E5005.
- `host::MetalLimits` reports measured `maxWired` (DXGI local Budget; equals
  `MTLDevice.recommendedMaxWorkingSetSize` under D3DMetal: 5,726,633,984 bytes
  = 5461 MiB on the test M3), `currentWired` (DXGI local CurrentUsage, system
  card use; 1675/1889/1826 MiB at the five-second summaries in the final 75 s
  launch), `available` and shared budget. `descriptorBytes` is reported as
  `unavailable` because D3DMetal exposes no Metal descriptor-memory query.
- Shadow diagnostics add live, peak and largest single allocation plus range
  window counters. Whole-copy pressure eviction uses real policy thresholds
  (ELEVATED 3000 ms/64 copies, HIGH 1000 ms/128, CRITICAL 200 ms/256) and only
  drops idle, clean, non-carded, single-owner copies; immediate frees count as
  reclaimed bytes and bump `BUFFERS_CHANGED`. No copy qualified during the
  recorded world-load frame.
- `VICTORY_INPLACE=2` disables late wait/relay with a warning because this
  D3DMetal stack refuses placed resources (`Call failed (0x80004005)`).

### Verification (Part 9 Wine suites)

**190 passed, 14 ignored, 0 failed** across the suites run with
`--test-threads=1`: `sync::tests` 20, `fence::tests` 3, `queue::tests` 5,
`queue::behind::tests` 4, `submit::tests` 21/1 ignored,
`host::submit_tests` 7, `host::late_tests` 4, `host::relay_tests` 4,
`host::tests` 14 (descriptor tests filtered out), `mem::tests` 16/1 ignored,
`list::tests` 2, `ambient::tests` 7, `shadow::` 56/2 ignored and
`indirect::tests` 27/10 ignored. The two pre-existing
`descriptor::host::tests` Wine failures remain and were excluded from the
`host::tests` count as in Part 8. New focused tests passed:
`pipeline::make::tests::indirect_wait_budget_parses_ms`,
`host::tests::metal_limits_report_measured_budget_and_unavailable_descriptor_bytes`,
`shadow::shadow_memory_tests::pressure_evicts_idle_whole_copies_and_remakes_them_fresh`,
`mem::tests::adaptive_policies_change_real_decisions_per_state`,
`indirect::tests::the_clamps_compile`, `indirect::tests::argument_clamp_builds`
and `ambient::tests::the_passes_build`.

### GTA VI 14:24 direct-launch comparison

Conditions: Wine + D3DMetal, Apple M3 8 GB, command `wine
.../victory.exe run .../game_scarlett_master.exe --execute` with
`VICTORY_SKIP_CPU_CHECK=1 VICTORY_LATE_WAIT=1 VICTORY_RELAY=1`.

| | Original saved log (Part 7/8) | Part 9 run (post-paid fix) |
| --- | --- | --- |
| Shader compile | E5017 ×2 (`clamp:80:16`, `clamp:102:16`), E5005 ×1 | 0 E5017, 0 E5005 |
| Indirect wait/drop | 4 drops before post-paid fix in first Part 9 run | 0 drops; two waits 1531/1539 ms with `made=true` |
| Memory before world frame | host textures up to 1,975 MB, texture pool 1,472 MB | same accounting at 02:39:56; shadow live 45,056 KiB, peak 49,152 KiB, largest 4,096 KiB; 178,176 KiB served by ranges of 1,062,090 KiB registered |
| Metal limits | not logged | maxWired 5,461 MiB (5,726,633,984 B), currentWired 46/111 MiB at swap-chain creation; descriptorBytes unavailable |
| World-load failure | Metal 4 `Insufficient Memory (kIOGPUCommandBufferCallbackErrorOutOfMemory)` then `0xc0000005`, exit 5 | Cumulative denied host buffer copy counter reached 3,360 at 02:40:04.817; Metal 4 `Insufficient Memory` at 02:40:05 against ~5.3 GB card use; process killed at 420 s timeout (rc -9) |

Additional experiments, not adopted:
`VICTORY_CARD_BUDGET_PERCENT=75` and `VICTORY_WAIT_RESIDENT=0` each stayed on
the loading screen for a 420 s timeout without reaching the world frame;
`VICTORY_INPLACE=2` logged `Call failed (0x80004005)` and still hit Metal OOM.
A final short direct launch of the last build (75 s) checked startup and the
periodic release log: 0 E5017/E5005 and 0 indirect drops, maxWired 5461 MiB,
currentWired 46/111 MiB at swap-chain creation and 1675/1889/1826 MiB at the
following five-second monitor summaries (real DXGI local use), descriptorBytes
unavailable; it did not attempt to wait for world load. A late
600 s run of the previous build stayed on the startup screen with system swap
in use under host memory pressure; it reached neither world load nor OOM.

**Acceptance status:** ExecuteIndirect compilation and ambient compatibility
pass; indirect draws are submitted with reasons rather than silent drops;
host-copy diagnostics and pressure eviction work as tested; cross-queue tests
pass. World-load Metal submissions still exceed the actual wired limit on this
8 GB Mac; GTA VI does **not** progress beyond the world-load failure, and no
new memory corruption or sync regression was observed in the tested paths.
Part 9 is therefore not complete.

## Verification summary

- Relevant Wine suites: **163 passed, 5 ignored, 0 failed** across
  `sync::tests` (20), `fence::tests` (3), `queue::tests` (5),
  `queue::behind::tests` (4), `submit::tests` (21/1 ignored),
  `host::submit_tests` (7), `host::late_tests` (4), `host::relay_tests` (4),
  `host::tests` with descriptor skipped (13), `mem::tests` (16/1 ignored),
  `indirect::tests::host_*` (9/1 pre-existing ignored), `list::tests` (2) and
  `shadow::` (55/2 ignored, run with `--test-threads=1`). `victory-gpu`
  clippy passes with 0 warnings.
- The full parallel library run additionally hit pre-existing Wine/D3DMetal
  failures in `descriptor::host::tests` (2), `pipeline::library`
  rejected-blob, `resource` depth-twin root signature and
  `root::tests::malformed_blobs_are_rejected_by_the_host`, and stalled in
  unrelated virtual-memory/watch tests. Those modules are untouched by Part
  8; the failing cases reproduce individually.
- `sync::tests` is simulated failure testing, not real Metal hardware fault
  injection. The upload-ahead copy-worker path has no hardware fault test.
- Tracking overhead in the Wine debug unit test: 20,000 submissions in
  359.94 ms (18.00 µs each); bookkeeping only, not a frame-time result.
- Final GTA VI direct launch (Wine D3DMetal, Apple M3 8 GB, 180 s,
  `VICTORY_SKIP_CPU_CHECK=1 VICTORY_LATE_WAIT=1 VICTORY_RELAY=1`): stayed on
  the startup screen at 30.0 fps and 13 draws/frame with 0 dropped frames,
  26 cached shaders, 0 compile failures, 0 failed fences (last diagnostic
  window: 124 requests, 152 parts, 0 failures, 124/124/0 fences), pressure
  ELEVATED (3 transitions), accounted host 829 MB (textures 797 MB, shadow
  32 MB) and GPU 512 MB. No Metal error, `Unsignaled CrossQueueBarrier` or
  Elvora device-lost diagnostic appeared before the timeout. It did not reach
  Prestream, a scene change or a playable world. An earlier run before the
  final audit fixes reached a low-draw loading state under CRITICAL pressure,
  hit Metal `MTL4CommandQueueErrorDomain` OutOfMemory at about 143 s and
  exited code 1; that Metal queue error is not returned through D3D12 and is
  not fixed by Part 8. `Unsignaled CrossQueueBarrier` was not found in the
  repository source or saved logs and is not claimed resolved.
- Redesign checks: all relative links and images resolve, `python3
  scripts/build-docs.py` writes 13 SVG files from 11 datasets, `cargo xtask
  policy` passes (334 files), and `cargo test -p xtask` passes (6 tests).

## Known limits in this release

- Faces can still render black, some materials arrive late and interior
  lighting is incomplete. The 4 GB profile omits rays that cannot be resolved
  on this path. Dathi v17 translates the previously failing decal relocation
  program on the tested Wave32 path; this does not establish complete
  compatibility with every title shader. Loading and scene changes can cause
  long stalls. Some distant shoreline reflections have rectangular edges.
  Character clothing and tattoos can show the wrong material during a scene
  change.
- A single closed host command list is atomic at submission time, so a
  closed host list above the device limit can still produce
  `IOGPUCommandDescriptor::prepare required > max`. Oversized title command
  lists are now split at recording time into ordered host segments with
  state replay, each counted and submitted as its own run in the same
  submission and fence. Resource refs count entries, not bytes of large
  copies/uploads.
- Peak Metal wired memory is not measurable through D3D12/D3DMetal; estimated
  payload is clearly labelled and never reported as measured wired memory.
  Policy thresholds come from Part 5 baseline sizes and benchmarked
  commit/wait overhead, not measured descriptor memory. Under CRITICAL,
  one-run calls and late-flight drains add commit/wait overhead.
- D3D12/D3DMetal does not expose Metal command-buffer status/NSError fields
  directly; `MetalErrorInfo` fields exist and are recorded only when a
  diagnostic layer supplies them. Real Metal OOM errors can bypass D3D12 and
  therefore bypass Elvora's sync recovery.
- No Metal device reset or re-creation is implemented. Level 3 marks the
  device unavailable; Level 4 uses the existing fatal crash reporter with a
  bounded 4 KiB sync snapshot.
- Memory-manager eviction/allocation still uses the Parts 4–7 policy. Part 8
  tracks host-list resources, marks them `Abandoned`/`SafeToReclaim` and
  refuses unsafe `reclaim_resource` calls; it is not a replacement allocator.
- A live device with a genuinely hung (but not removed) fence keeps waiting
  with warnings after the hard threshold; queue fence waiters do hard-timeout
  and stall their queue when the wait loops evaluate timeouts. The tracker
  adds about 18.00 µs per submission in a Wine debug build (bookkeeping only,
  not a frame-time result).
- Part 7 and Part 8 long GTA VI runs stayed on the startup screen and did not
  reach a playable world. Part 9 working-tree changes fix the ExecuteIndirect
  shader errors and indirect drops and add measured wired-limit and host-copy
  diagnostics, but the GTA VI world-load frame still fails with Metal 4
  `Insufficient Memory` on the 8 GB M3; Part 9 acceptance is not met. The
  The full unified diagnostics dashboard is not part of this tree.
