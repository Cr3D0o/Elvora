# Release status — VIctory 4 GB v0.6.1 (Part 8)

- Semantic version: **0.6.1** (previous tag `v0.6.0`)
- Release title: **Elvora v0.6.1 — Part 8: GPU Synchronisation & Crash Recovery**
- Canonical repository: [`Cr3D0o/Elvora`](https://github.com/Cr3D0o/Elvora), subtree
  `victory-4gb/` on `main`. The former [`Cr3D0o/victory-4gb`](https://github.com/Cr3D0o/victory-4gb)
  fork and its `codex/fps20-4gb` branch are historical; commit `6660742` is the
  imported Part 9 source. See [GTA VI on 4 GB cards](../../docs/gta6-4gb-runtime.md).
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
  runtime now lives in `Cr3D0o/Elvora` at `victory-4gb/`; the former fork is
  kept as historical evidence.

## Part 9 working tree (unreleased)

Part 9 is included in the imported `victory-4gb/` subtree in the Elvora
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
- A single closed command list is atomic at submission time, so a list above
  the device limit can still produce `IOGPUCommandDescriptor::prepare required
  > max`; recording-time splitting is not implemented. Resource refs count
  entries, not bytes of large copies/uploads.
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
  Part 10 dashboard is not implemented.
