# Changelog

Notable changes to this tree. Versions follow semantic versioning; the
workspace version is the version of `victory.exe`. Each milestone produces a
semantic-versioned GitHub release with build artifacts.

## [Unreleased] — Part 10: World-Load Recovery & System Stabilisation

Part 10 audits Parts 1–9 and adds targeted fixes without rewriting working
components. It is bundled on `main` and carried by Elvora's `v0.16.0-rc.1`
pre-release, but it is **not acceptance-complete**: GTA VI still stops in
`Prestream` with a title `0xc0000005` and D3DMetal Metal 4 `Insufficient
Memory` on the 8 GB M3. No v0.7.0 runtime release is claimed.

### Fixed

- `sync.rs`: fence producer queues are tracked per value
  (`producer_queues`, 64-entry bound) and recorded by
  `submit_with_fence`/`bind_fence`; a stalled queue fails only waiters whose
  expected value it produces (or that wait on that queue), not every waiter
  on the shared fence via the last producer. Crash snapshots print the
  per-value `producer_q=` mapping; timeout reports propagate fences failed by
  `stall_queue`. D3D12 barrier semantics are unchanged; no barrier is
  removed.
- `crash.rs`: crash reports add `rip`, `rflags`, `mxcsr`; `locate` names
  executable anonymous/dynamic mappings and `[unmapped]` addresses;
  `memory_at` reports the containing region and searches back up to 1 MiB
  for the previous mapping after an overrun; leaf unwinding only follows
  executable return addresses. Existing registers, stack frames and
  minidump-save hooks stay in place.
- `victory-hle/kernel.rs`: re-entry guard around the title's unhandled
  exception filter prevents recursion when its WER/dbghelp handler faults;
  the live run logged the dbghelp secondary fault once and continued to the
  exit path.
- `mem.rs`: on unified memory, host and GPU admission (including
  essential/pending work and peer reservations) are held to the card target,
  never the raw `maxWired` budget; dedicated-GPU behaviour is unchanged.
- `cardmem.rs` / `pool.rs` (Part 9 follow-up): empty texture-pool spares drop
  to 0 near/over the card target or while RAM is short (observed 448 MB/2
  spares reduced to 256 MB/0 spares in the Part 10 run).
- `run.rs`: `VICTORY_POKE` defaults to `71b6330:1` for
  `game_scarlett_master.exe` when unset; an empty value disables it.

### Added

- Part 6 admission/accounting follow-up (`mem.rs`, `resource.rs`, `pool.rs`,
  `tiles.rs`, `ambient.rs`, `texture.rs`, `host.rs`): host-texture and twin
  copies, texture and staging pool blocks, tile heaps, render-target host
  textures, ambient and alias compute buffers, and indirect budgets, scratch
  and batch buffers now reserve through `mem::reserve` before allocation and
  count in disjoint buckets (`render_targets`, `compute`, `indirect`; direct
  title-filled host textures and tile heaps stay in `host_textures`, pooled
  copies stay in `texture_pool`). Refusals are recoverable (`Result<_,
  Refusal>` or `None`) and retryable, including ambient compute buffers and
  depth twins. Focused tests cover refusal/retry, buckets, events and release
  on drop, reset and reclamation. `docs/architecture.md`, `docs/PERFORMANCE.md` and
  `docs/RELEASE_STATUS.md` describe the extended part.
- `tools/macos/validate-part10.sh`: reproducible 14-check Wine
  unit/bookkeeping validation suite covering the Part 10 areas (device setup
  table, queue/fence bookkeeping, resources, copying, compute clamp shader
  compile, ExecuteIndirect units, CPU pipelines, cross-queue tracker,
  submission splitting, completion tracker, reclaim, memory pressure,
  synthetic long-duration soak) plus crash diagnostic tests. A filter that
  passes 0 tests now fails the check.
- Focused tests for per-value producer stalls, timeout-report fence
  propagation, unified host/GPU target admission, anonymous mapping and
  dynamic-code crash locations, leaf unwinding and the 2,000-submission
  tracker soak.

### Verified and observed

- `validate-part10.sh`: **15/15 Wine unit/bookkeeping checks passed, 0
  failed** (sync 22, crash 20, mem 17/1 ignored, cardmem 8, shadow memory
  19/1 ignored, indirect 27/10 ignored, submit 21/1 ignored, plus queue,
  fence, relay, late, host submit, pipeline, resource, clamp and
  long-duration tests). This is not a live D3D12/D3DMetal/Metal run: no check
  creates a real GPU device or submits a Metal command buffer, and WARP is
  unavailable so WARP-assisted indirect tests early-return. The optional
  `tests/replay.rs` integration test still fails under Wine at an `E5017`
  shader compile before its scene runs.
- GTA VI direct launch on the 8 GB M3 reached `Prestream`
  (`fbk_stry000_FBK_STRY000_INTRO_min`). The title WER at 1m37s reported
  frame 1068, `0xc0000005` at `0x2126bd453` reading `0x7feb6f800000`
  (unmapped), and `Unsignaled CrossQueueBarrier: f8dcd913` (title-generated
  text, not runtime source). The final world-load pulse had 0.076 fps,
  1,208 draws, 1,048 dropped, 862 indirect, 3,348,352 KiB (~3,270 MiB) live
  shadow buffers (peak 3,708,800 KiB ≈ 3,622 MiB) and
  1,457 MB RAM short. Metal 4 `Insufficient Memory` followed at 06:09:03
  with `currentWired 5315 MiB` against `maxWired 5461 MiB`; exit code 5.
  The title did not progress beyond `Prestream`; the external D3DMetal limit
  and the title/translation access violation remain blockers.

## [Unreleased] — Part 9: World-Load GPU Recovery & Wired-Memory Optimisation

Part 9 is an unreleased working-tree milestone. ExecuteIndirect compilation,
indirect submission, ambient compatibility, range-window shadowing and
measured Metal wired-limit diagnostics are implemented and tested. The GTA VI
world-load frame still fails inside D3DMetal with Metal 4 `Insufficient
Memory` on the 8 GB M3 test machine, so Part 9 is **not** acceptance-complete
and no v0.7.0 release is claimed. Parts 1–8 behaviour is preserved.

### Fixed

- `pipeline::make` and `pipeline::host_pipeline_indirect`: ExecuteIndirect
  pipelines get their own frame wait budget (`VICTORY_INDIRECT_WAIT_MS`,
  default 10,000 ms; valid `0` disables extra waiting). Kind 2 accounting is
  post-paid, so one waiter no longer reserves the whole budget and starves
  other recording threads. The wait log prints the real `budget_ms` and
  `made` state instead of claiming a drop.
- `draw::State::execute_indirect` returns `Result<(), Reason>` and propagates
  every rejection reason through `list`; drops are throttled per signature and
  reason (including `reason="pipeline"`). Indirect draws are never silently
  dropped without a recorded reason.
- Existing indexed-TGSM argument clamps and ambient `GetDimensions` fixes are
  covered by the Part 9 Wine suites: no E5017 or E5005 in the final GTA VI
  run. Batch indirect execution keeps its existing paths.
- `late_stage`: `VICTORY_INPLACE=2` now turns late wait/relay off with an
  explicit warning instead of allowing title-memory writes to race an unrun
  flight on a stack whose placed-resource path is refused.

### Added

- `host::MetalLimits`: measured `maxWired` (DXGI local Budget; equals
  `MTLDevice.recommendedMaxWorkingSetSize` under D3DMetal: 5,726,633,984 B =
  5461 MiB on the test M3), `currentWired` (DXGI local CurrentUsage, system
  card use), `available` and `shared_budget`; `descriptorBytes` is `None` and
  logged as `unavailable` because D3DMetal does not expose it. Logged at
  swap-chain creation and every five-second monitor summary in release builds.
- Shadow diagnostics: `peak_allocated` and `largest_allocated` in `Stats`
  and the shadow memory line, alongside live copies, windows and range stats.
- Whole-copy pressure eviction: `mem::Policy` gains `whole_evict_idle_ms` and
  `whole_evict_most` (NORMAL none; ELEVATED 3000 ms/64; HIGH 1000 ms/128;
  CRITICAL 200 ms/256). `shadow::evict_whole_pressure` drops only idle,
  un-invalidated, clean, non-carded whole copies with `Arc` strong count 1
  and one host resource reference, bumps `BUFFERS_CHANGED`, releases the
  allocation immediately when possible and reports that released byte count
  so refused admissions can retry and reclaim counters include it; the memory
  line reports `whole-copy evictions`. In the observed GTA VI world frame no
  copy met the single-owner test while the frame was being recorded.
- `submit` diagnostics state `Metal descriptorBytes unavailable in D3DMetal`
  beside the existing estimated-payload label.

### Observed

- Wine suites: **190 passed, 14 ignored, 0 failed** (see
  `docs/RELEASE_STATUS.md`); no new failures in tested modules. Two
  pre-existing `descriptor::host::tests` failures remain untouched.
- GTA VI 14:24 direct-launch reproduction (Wine D3DMetal, Apple M3 8 GB):
  the post-paid fix run reached world-load frame 3415 at 02:39:58, had 0
  E5017/E5005 and 0 indirect drops, waited 1531/1539 ms with `made=true` for
  two indirect pipelines; the cumulative denied host buffer copy counter
  reached 3,360 at 02:40:04.817 and Metal 4 `Insufficient Memory
  (kIOGPUCommandBufferCallbackErrorOutOfMemory)` appeared at 02:40:05; the
  process was killed at the 420 s timeout (rc -9). The earlier saved log had
  the same Metal OOM followed by an access violation and exit code 5.
- Experimental env checks were not accepted as defaults:
  `VICTORY_CARD_BUDGET_PERCENT=75` and `VICTORY_WAIT_RESIDENT=0` both stayed
  on the loading screen for the full 420 s timeout without reaching world
  load; `VICTORY_INPLACE=2` failed with `Call failed (0x80004005)` and still
  OOM'd. These are recorded as failed experiments, not fixes.

## [0.6.1] — 2026-12-31 — Part 8: GPU Synchronisation & Crash Recovery

Previous tag is `v0.6.0`; the version moves to 0.6.1 (patch). Part 8 adds a
bounded synchronisation tracker, cross-queue fence/dependency tracking,
explicit fence failure handling, controlled timeout detection, recovery
levels L1–L4, crash snapshots and copy-worker failure gating. No existing
behaviour, environment variable or partition of Part 7 split submission
changes. Parts 9–10 are not included.

### Added

- `crates/victory-gpu/src/sync.rs` (pure std, declared in `lib.rs`): unique
  submission ids, queue registration/kinds, submission states
  `CREATED/RECORDED/QUEUED/SUBMITTED/EXECUTING/COMPLETED/FAILED/CANCELLED/TIMED_OUT`,
  validated transitions, dependency graph with producer/consumer ids,
  missing-producer and cycle detection, cross-queue fence producers/waiters,
  resource states `Allocated/Recorded/Queued/WaitingDependency/Executing/SafeToReclaim/Abandoned/Reclaimed`,
  failure/cancel/stall/device-loss/shutdown propagation, timeout evaluation,
  recovery history, throttled events, `diagnose` findings and a 4,096-byte
  crash snapshot with bounded clipping. Soft timeout default 10,000 ms
  (`VICTORY_SYNC_TIMEOUT_MS`), hard timeout default 60,000 ms
  (`VICTORY_SYNC_HARD_TIMEOUT_MS`), hard clamped above soft. Only work
  waiting on submissions, fences or queue state is hard-failed; long live GPU
  execution gets soft warnings only.
- `fence.rs`: each virtual fence gets a unique tracker key at creation (never
  an object address); monotonic signal values (duplicate idempotent, stale
  ignored, failed fences rejected with `E_FAIL`), explicit separate failure
  state that never advances completion, `fail_all` waking all live event
  waiters, pre- and post-wait failure checks, and bounded null-event waits
  that check fence failure and device removal instead of spinning. Test
  bound is 250 ms; production bound returns `E_FAIL`.
- `queue.rs` and `queue/behind.rs`: queues register their kind; `execute`
  refuses stalled/device-lost queues; `signal` records the producer queue and
  rejects failed fences; `wait` records the consumer wait and rejects failed
  fences/stalled queues; async-lane waits treat failed fences as met but skip
  unusable queues, and drop held/joined work and signals for failed/stalled
  queues.
- `host.rs`: host direct queue and host internal fence are tracked with their
  own ids; `Sent`/`Flight` carry the submission id; submission lifecycle is
  recorded through `QUEUED`/`SUBMITTED` and completed on the synchronous path
  or when a flight lands (`relay_land`/`settle`); host-list identities are
  tracked as resources and released at completion. `wait_host_event` replaces
  infinite host waits, checks fence failure/device removal in 1–50 ms slices,
  logs slow waits and evaluates timeouts once a second without aborting on a
  timeout alone. `Host::fail` captures the sync snapshot before
  `device_lost`, marks the device lost, calls `fence::fail_all`, appends the
  summary/snapshot to the existing reporter text and keeps the existing fatal
  path.
- `texture/ahead.rs`: upload-ahead copy batches are tracked on the copy queue
  with their own fence key; a failed copy/commit/signal/wait marks the tracker
  failed and the fence failed, does not call `finish` and does not mark the
  texture `DONE`: it sets `ahead` back to `LISTED`, removes `ON_THEIR_WAY`,
  releases bytes, wakes `LANDED` and lets the ordinary upload path run. Copy
  event waits are bounded and check device removal.
- `docs/GPU_SYNCHRONISATION.md`: architecture, state/fence/dependency design,
  timeout rules, L1–L4 recovery, resource guarantees, Metal error limits,
  crash diagnostics, deterministic tests, measured tracking overhead, GTA VI
  status and known limits.

### Audit follow-up fixes

- `fail_fence` now creates a fence record if the fence had not yet been waited
  on or signalled, so device/copy failures that happen first are observed by
  later waits and signals instead of being dropped.
- Event registration (`SetEventOnCompletion`) rechecks fence failure after
  taking the fence waiter lock, closing the race where a failure cleared
  waiters and a new waiter registered afterwards and never woke.
- Host, copy-worker and blocking fence waits now call `sync::tick()` before
  `evaluate_timeouts`; fence waiters without their own submission are checked
  at the hard threshold and fail the fence/stall their queue without
  advancing completion. New test:
  `fence_waiter_hard_timeout_stalls_queue_without_completing_fence`.
- `Queue::Signal` rejects an already-failed fence with `E_FAIL` before
  deferring to held/behind/late paths. New fence test:
  `failed_fence_rejects_events_and_signals_without_advancing`.
- `fence::LIVE` is held across release/free and `fail_all`, so a concurrent
  fence release cannot free an address while `fail_all` dereferences it.
  Released fence records are forgotten; finished resource and fence records
  are pruned at bounded caps (4,096 resources, 8,192 fences).
- Upload-ahead copy failures distinguish pre-submit errors (return jobs to
  the list upload path) from post-submit errors where GPU ownership may still
  exist. In the unknown-ownership case the worker does not reset its
  allocator, free staging or reuse its list; it fails the submission/fence
  and uses the Level 4 host failure path to flush diagnostics and terminate.

### Tests

- New `sync::tests` suite: 20 deterministic tests covering normal and multiple
  queues, cross-queue dependencies, fence signal/wait and duplicate/stale
  values, failed submission propagation, unsignaled fence detection, cycles
  and missing producers, soft/hard queue timeout, resource lifetime,
  split-submission ordering, device-failure simulation, runtime shutdown,
  execution-only slow work, diagnostic throttling, bounded snapshot,
  invalid transitions, progress timestamps and a 20,000-submission overhead
  check. Under Wine debug the overhead test measured 359.94 ms total
  (18.00 µs/submission); this is bookkeeping cost, not a frame-rate result.
- Rerun under Wine: `sync::tests` 20, `fence::tests` 3, `queue::tests` 5,
  `queue::behind::tests` 4, `submit::tests` 21 passed/1 ignored,
  `host::submit_tests` 7, `host::late_tests` 4, `host::relay_tests` 4,
  `host::tests` (descriptor skipped) 13, `mem::tests` 16 passed/1 ignored,
  `indirect::tests::host_*` 9 passed/1 pre-existing ignored, `list::tests` 2,
  `shadow::` 55 passed/2 ignored with `--test-threads=1` (its global memory
  counters flake in parallel). Listed suites total **163 passed, 5 ignored, 0
  failed**. A full parallel library run additionally hit pre-existing
  Wine/D3DMetal failures (2 `descriptor::host::tests`, `pipeline::library`
  rejected-blob, `resource` depth-twin root signature,
  `root::tests::malformed_blobs_are_rejected_by_the_host`) and stalled in
  unrelated virtual-memory/watch tests; those modules are untouched by Part
  8 and the failing cases reproduce individually with D3DMetal/Wine errors.
- No injected real Metal command-buffer failure test exists; simulated
  tracker tests do not prove hardware recovery.

### Known limitations

- D3D12/D3DMetal does not expose Metal command-buffer status/NSError fields
  directly; `MetalErrorInfo` fields exist and are recorded only when supplied
  by a diagnostic layer, otherwise the available HRESULT/device-removed
  reason and an explicit `none` are recorded.
- No speculative Metal device reset or creation is implemented; Level 3
  marks the device unavailable and Level 4 uses the existing crash reporter.
- Host waits on a live, removed-device-free fence keep polling with warnings
  after the hard threshold rather than aborting legitimately long GPU work.
- The existing Part 7 atomic closed-command-list limit remains. The earlier
  GTA VI `Unsignaled CrossQueueBarrier` label was not found in the repository
  or saved logs, and Part 8 does not claim to resolve the old crash; the
  earlier saved crash was Metal queue OutOfMemory followed by `0xc0000005`.
- GTA VI direct launch of the final build (Wine D3DMetal, 180 s): stayed on
  the startup screen at 30.0 fps, 13 draws/frame, 0 dropped frames, 0
  failed fences (last window 124 requests, 152 parts, 0 failures,
  124/124/0 fences), 26 cached shaders, 0 compile failures, ELEVATED
  pressure, host 829 MB, GPU 512 MB, no Metal errors before timeout; no
  Prestream, scene change or playable world. An earlier run before the final
  audit fixes reached a low-draw loading state under CRITICAL
  pressure, hit Metal `MTL4CommandQueueErrorDomain` OutOfMemory at about
  143 s and exited code 1; no `Unsignaled CrossQueueBarrier` or Elvora
  device-lost diagnostic was logged. That Metal OOM is not delivered through
  D3D12 and remains unfixed.

### Documentation

- Redesigned the GitHub landing page: centered banner and badge row, current
  status table, feature map, performance snapshot, short quick start and a
  documentation table. Long benchmark history, build details and credits moved
  without loss into `docs/PERFORMANCE.md`, `docs/BUILDING.md` and
  `docs/CREDITS.md`; added `docs/README.md` as the documentation hub and a
  source-only badge. Regenerated the SVG banner and statistics charts
  (`python3 scripts/build-docs.py`); docs pages 14, SVG images 13.

## [0.6.0] — 2026-12-30 — Part 7: Metal Command Submission Optimisation

Version 0.5.0 is the previous tag; this tree has no v0.6.x tag or release, so
the next version is 0.6.0. The change is backward compatible: existing
`VICTORY_SUBMIT_LISTS`/`VICTORY_SUBMIT_COMMANDS` overrides still apply,
`VICTORY_SUBMIT_ADAPTIVE=0` restores the static Part 5 limits, and the minor
component increases for pressure-aware sizing and diagnostics.

### Changed

- New `victory-gpu/src/submit.rs`: submission sizing, planner, diagnostics and
  tests. `mem.rs` `Policy` gains `submission` limits per pressure state,
  given as runs/lists/commands/resource references/estimated payload bytes:
  NORMAL `0/16/4096/1024/256 KiB`, ELEVATED `0/8/2048/512/128 KiB`, HIGH
  `0/4/1024/256/64 KiB`, CRITICAL `1/2/512/128/32 KiB`. Estimated payload is
  `commands × 64 B + refs × 16 B` and is always labelled an estimate; it is
  never represented as measured Metal wired memory. Limits step one pressure
  state more conservative while two or more earlier submissions are
  outstanding or a Part 6 allocation reservation is outstanding, and two
  states at four or more outstanding. Environment overrides (0 = no limit):
  `VICTORY_SUBMIT_RUNS`, `VICTORY_SUBMIT_LISTS`, `VICTORY_SUBMIT_COMMANDS`,
  `VICTORY_SUBMIT_REFS`, `VICTORY_SUBMIT_PAYLOAD_KB`;
  `VICTORY_SUBMIT_ADAPTIVE=0` restores the static policy (16 lists, 4096
  commands, no run/ref/payload cap).
- `host.rs` `Host::submit` now sizes each run from its recorded commands and
  `HostList::resource_refs()` (deferred copies, uploads, plane uploads, kept
  host objects, textures, writes, read-backs, texture back ranges, texture
  states, twins and a made prelude). Cuts occur only at run boundaries: the
  title's own `parts`, or before a run whose addition would exceed any limit.
  When a two-list run (prelude and own list) alone exceeds a limit, it is cut
  between its prelude and its own list so the prelude's transitions still run
  before the list in a commit of their own. A single closed host command list
  (or any other run) larger than a limit remains an atomic part of its own at
  submission time and is counted/logged as an oversized atomic run; it is
  never split inside there. Recording-time splitting was added later and
  divides oversized title lists into ordered host segments before submission. One
  fence `Signal` still follows all parts, so ordering, barriers, queue
  semantics, list ownership and the existing `Detached`/`Flight` resource
  lifetime are unchanged. Empty parts issue no `ExecuteCommandLists` call
  (empty submissions still signal and wait the fence). `queue.rs::submit_split`
  and `execute_parts` are kept; parts detached at waits and late submissions
  inherit the same adaptive sizing.
- Under CRITICAL pressure a late submission with flights in the air drains
  them through the existing `settle(WHY_MOST)` before preparation and counts
  one deferred submission. Title command submissions are essential to
  rendering and are never rejected; only the existing Part 6 allocation
  admission refuses nonessential allocations.
- Failure handling: the synchronous and timed-diagnostics paths treat
  `Signal`, `SetEventOnCompletion` and `WaitForSingleObject` failures as fatal
  (`host::fail`) with meaningful messages and increment submission/fence
  failure counters instead of warning and continuing; `settle` also fails
  instead of proceeding to copy-back and bury when the event cannot be
  registered or the wait fails. `ExecuteCommandLists` has no error return in
  D3D12; device removal after a wait is still reported through the existing
  `fail` path. Fence counters report signalled, completed and failed values.
- Diagnostics: `submit::line`, called once a second from the frame meter only
  when counters changed, reports requests (empty), original lists/commands/
  refs/estimated payload, maximum original request, parts, split requests,
  extra parts, maximum and mean per-part sizes (estimated payload labelled),
  oversized atomic runs, empty parts, preparation mean/max, measured
  `ExecuteCommandLists` commit mean/max (includes the Metal commit on
  D3DMetal), GPU wait mean/max, failures (fence), deferred, outstanding,
  fence signalled/completed/failed, pressure, current limits and requests by
  pressure. The existing `a submission of …` log keeps its prefix and adds
  runs, resource references, estimated payload KiB, pressure and oversized
  count, throttled as before (first 16, every 256th, and new command maxima).
- `Cargo.toml`/`Cargo.lock` workspace version 0.6.0; `README.md` and
  `docs/architecture.md` document the Part 7 policy, environment controls,
  synchronisation guarantees, measurements and limitations.

### Tests and measurements

- `submit::tests`: 20 planner/policy unit tests pass (empty, single small and
  prelude run, list/command/reference/estimated-payload/run limits, default
  payload cap binding before command/ref caps, atomic oversized runs, prelude
  split with and without an oversized own list, title cuts, leading lists,
  pressure table, outstanding/reservation escalation, environment/legacy
  overrides, CRITICAL one-run sizing). One device test passes under Wine: with
  limits forced to one list per call, three runs become three planner parts
  and three actual `ExecuteCommandLists` calls (counted at the call), the
  empty submission makes no call, overlapping copies keep later-list order,
  the fence completes and a list is reused after completion; with real
  CRITICAL pressure (no forced limits) two runs make two actual calls. One
  ignored benchmark is included.
- Existing tests pass under Wine: `host::submit_tests` (7), `mem::tests::`
  (8 passed, 1 ignored, cardmem path skipped by name), `queue::tests::` (5),
  `fence::tests::` (2), `indirect::tests::host_*` (9 passed, 1 pre-existing
  ignored), indirect stats test (1), `host::late_tests::` (4),
  `host::relay_tests::` (4), `shadow::` (55 passed, 2 ignored),
  `list::tests::` (2), `host::tests::` excluding unrelated descriptor tests
  (13). Clippy for the library target reports 0 warnings; `submit.rs` is
  rustfmt-clean with the repo settings. Two `descriptor::host::tests` cases
  fail on Wine with an untouched view-cache assertion (`left: None, right:
  None`); they are unrelated to this part.
- Ignored benchmark `submit::tests::measure_submission_splitting` (Wine,
  32 host lists, each one real 4-byte copy and 100 counted commands added
  only to exercise policy sizing, warm-up run before measurements; the
  original static policy is run through the current code path with legacy
  limits forced, not a separate old build): original static 16 lists/4096
  commands gives 2 parts, max 16 lists, 1600 counted commands and 100.0 KiB
  estimated payload per part; adaptive NORMAL gives 2/16/1600/100.0;
  ELEVATED 4/8/800/50.0; HIGH 8/4/400/25.0; CRITICAL 32/1/100/6.2. Total
  measured `ExecuteCommandLists` commit time was 5.9, 6.4, 6.0, 13.1 and
  32.6 µs; total GPU wait 456.7, 449.5, 469.6, 627.1 and 3095.8 µs; wall
  time 510, 483, 499, 695 and 3223 µs respectively (tiny-work measurements
  vary run to run; CRITICAL's 32 calls cost about 2.7 ms extra wall here).
  Planning cost 263 ns per 32-run request; creating 32 host lists took about
  29 µs each. Peak process/Metal wired memory is not measurable through
  D3D12/D3DMetal, so peak wired usage is not claimed; estimated payload per
  part is the only sizing figure. A synthetic title-shaped plan using the
  six observed Part 5 baseline submission sizes (estimated 64 refs each, an
  estimate): parts NORMAL 8, ELEVATED 9, HIGH 9, CRITICAL 9; maximum part
  commands stayed 22,656 with 3/4/6/6 oversized atomic runs because a
  single closed command list could not be split at submission time (this
  historical shape predates recording-time splitting, which was added later).

### GTA VI integration and limits

- GTA VI direct-launch integration (240 s Wine runs on the Apple M3/8 GB
target): the final full run timed out on the startup screen at 30.0 fps,
  13 draws/frame and 0 dropped frames; it did not reach Prestream, a scene
  change or a playable world. It had 17 pressure transitions (9 rises and 8
  falls between ELEVATED and CRITICAL; final ELEVATED), accounted host
  829 MB, GPU 448 MB, system card in use 1,802 MB, reclaimed 1,152 MB in 11
  passes, 8/8 admissions and 0 evictions/refusals. Submission totals:
  26,836 requests, 53,269 lists, 148,156 commands, 412,093 refs, 39,337
  parts, 6,667 split requests, 8 oversized atomic runs, 9,236 deferred late
  submissions, 26,835 completed fences (one last flight in the air at
  timeout) and 0 failures. Maxima: request 5 lists/757 commands/669 refs/
  56.2 KiB estimated, part 5 lists/756 commands/666 refs/56.1 KiB estimated,
  prep 31.6 ms, `ExecuteCommandLists` commit 3.6 ms, GPU wait 119.2 ms. By
  pressure: NORMAL 4, ELEVATED 14,506, HIGH 0, CRITICAL 12,326 requests.
- An earlier run of the same submission behaviour reached 2,855 frames,
  2.0 fps and 267 host pipelines, then Metal 4 queue completion reported
  `Insufficient Memory (kIOGPUCommandBufferCallbackErrorOutOfMemory)` (20
  `ExecuteCL MTL4 completion error` lines) and the title crashed with
  unhandled 0xc0000005 after about 3 minutes. At that point accounted host
  was 2,025 MB (host textures 1,913 MB, shadow 48 MB, staging 64 MB), the
  GPU texture pool was 1,472 MB, RAM short was 738 MB and card use was 57 %
  of budget. Its plan recorded 117 oversized atomic runs; the largest
  forced atomic part had 23,397 commands, 19,306 refs and 1,764.0 KiB
  estimated payload, far above the CRITICAL 32 KiB limit, because a single
  closed command list was atomic at submission time (the run predates
  recording-time splitting). Neither run logged `IOGPUCommandDescriptor` or
  `required > max`. Splitting reduced multi-run groups but did not prevent
  the Metal queue OutOfMemory or load the world; recording-time splitting of
  a closed command list was added later, and memory exhaustion from host
  textures plus the texture pool remains open.
- Limits: a single closed host D3D12 command list is atomic at submission
  time, so a closed host list whose own command payload exceeds the device's
  Metal preparation limit can still fail with `IOGPUCommandDescriptor::prepare
  required > max`. Oversized title command lists are now split earlier at
  recording time into ordered host segments with state replay and counted in
  the submission limits. Resource references are counted as entries; large
  copy/upload byte sizes are not part of the estimated payload. Peak wired memory is not measurable and is
  reported only as an explicit estimate; the benchmark compares the legacy
  limits on the current code path, not a separately built old binary. The
  policy thresholds were chosen from the Part 5 baseline submission sizes
  and benchmarked for commit/wait overhead, not calibrated against measured
  Metal descriptor memory (not exposed by D3DMetal). Failed-submission
  recovery beyond fatal propagation and the existing device-removal report
  is left to Parts 8–9.

## [0.5.0] — 2026-12-30 — Part 6: Adaptive Memory Management

Version 0.4.0 is the previous tag. This tree has no v0.6.x tag or release (the
task suggested continuing a v0.6.x line), so the next version after 0.4.0 is
0.5.0. The change is backward compatible: the card-memory budget is not
lowered, the existing window cache and defaults stay, and adaptive accounting,
pressure states, admission and cache policies are added over them, so the
minor component increases.

### Changed

- `victory-gpu/src/shadow.rs`: every new allocation asks `mem::reserve` first
  (never on a cache hit or a slot-pool reuse) and reports its event: whole
  host copies (`decide`, Essential host), window host buffers (`loose_in`,
  Essential host unless taken from the slot pool), view copies (`exact`,
  Cached host), by-address copies (`by_address`, Optional host, twice the
  length: the CPU side plus the visible buffer) and the opt-in card sides
  (Optional: GPU for card copies, mapped and card windows; host for two-sided
  windows). Admission covers these shadow/card allocations only; host-texture
  copies, texture/staging pool blocks and other resource allocations keep
  their existing budgets and gauges and do not call `reserve`. A refused reservation returns the existing
  recoverable `None`/failure path. The optional card-side reservations are
  taken before their gauges are incremented, so a refusal leaves the gauge
  untouched.
- `copies_whole` uses the pressure state's `whole_copy_least` (16/8/4/4 MiB)
  instead of the fixed 16 MiB. `cardmem`'s budget and target are not changed.
- Slot pool: `slot_pool_cap` follows the state's cap (8/4/2/0, absolute
  ceiling 8); the new `slot_pool_trim(most)` releases buffers over a cap at
  once (locked, buffers dropped outside the lock); `slot_pool_stats` and
  `cached_windows` read the pool and table for the diagnostics.
- `let_go_idle` (the existing `VICTORY_SWEEP` idle sweep) now refuses dirty
  windows (`dirty_without_writeback`: pending write-back or a before-snapshot)
  as well as held ones, and retires through `retire_window`.
- `shadow::drop`, `by_address`, `decide` and the card-window paths add the
  CPU-side ("shared") buffer bytes of carded copies and windows to the new
  `CARD_STAGING` gauge; `shadow::drop` subtracts card gauges saturating (test
  fixtures build `Card` directly without these gauges). `retire_window` and
  the RAII `RetiredWindow` keep a retired buffer's capacity in
  `PENDING_RETIRED` until `host::retire` drops it after the submission
  watermark (no global GPU synchronisation).
- `host::sweep` calls `mem::tick` once a second (after `residency::refresh`);
  `host::Meter::frame` calls `mem::line` after `shadow::memory_line`.
  `resource::unified` is `pub(crate)`; `lib.rs` declares `mod mem`.

### Added

- `victory-gpu/src/mem.rs`: unified accounting in disjoint buckets
  (`Accounted`: `host_shadow`, `card_copies`, `card_twins`, `card_staging`,
  `host_textures`, `staging_pool`, `slot_pool`, `texture_pool`).
  `pending_retired` is the part of the live shadow buckets retired and
  awaiting GPU completion, reported apart and not added again in `committed()`
  or the unified percent. A carded shadow's visible buffer is counted once
  under the GPU (`ALLOCATED` less the visible card sides is `host_shadow`);
  totals use checked adds and report overflow instead of wrapping. A 64-entry
  event ring records alloc, free, reuse, evict, reclaim and refuse events with
  their owner category, written only on real allocations/frees/evictions/
  reclaims/refusals (shadow, card, pool and admission events; host-texture
  copies have no event hook). GPU render targets, compute and indirect
  resources, pipelines and GPU textures have no bucket here; they enter
  pressure and limits only through the system's card count (`cardmem::Figures`).
- Pressure (`Pressure::Normal`, `Elevated`, `High`, `Critical`) from several
  signals: card budget use by the system's count, accounted unified total
  against physical memory (where `resource::unified`), `residency::pressured`,
  RAM shortfall (`resource::ram_excess_now`) and `residency::critical_commit`.
  Percent signals use hysteresis (`Marks`); a fall also needs five consecutive
  lower one-second observations (`settle`, four seconds of de-bounce), so a
  flickering floor cannot flap the state; a rise is taken at once. Environment thresholds:
  `VICTORY_MEM_ELEVATED_PCT` (65), `VICTORY_MEM_HIGH_PCT` (78),
  `VICTORY_MEM_CRITICAL_PCT` (88), `VICTORY_MEM_HYSTERESIS` (5) points,
  `VICTORY_MEM_RAM_CRITICAL_MB` (256), and `VICTORY_MEM_RESERVE_MB` (default
  physical total/8, clamped 256 MiB–2 GiB; 0–8192). Marks are clamped and
  ordered; non-default marks are logged once. Transitions log both directions
  with the signals.
- Policies (`Policy`, one per state, all used by real code): whole-copy least
  16/8/4/4 MiB; slot-pool cap 8/4/2/0; pressure eviction none / 8 s / 1.5 s /
  any age, up to 8/16/32 windows per sweep; empty texture and staging pools
  trimmed each sweep only in Critical; admission class gates: Elevated
  refuses Optional over 64 MiB; High refuses Optional, Cached over 16 MiB and
  Temporary over 8 MiB; Critical refuses Cached, Optional and Temporary
  (Essential, Pending and Frequent pass).
- `mem::reserve(space, need, bytes, what)` / `Ticket` / `Book`: admission and
  outstanding reservations under one mutex against accounted memory plus
  reservations and the pressure policy. The host limit is physical memory
  (`GlobalMemoryStatusEx`) less the reserve for ordinary work; Essential and
  Pending may use the reserve up to physical memory (no deadlock for a
  machine already over target). GPU-space requests also pass the card target
  (budget for Essential/Pending) using the system's `Figures`. Requests over
  `i64::MAX` are refused as Overflow. Only a Budget or CardBudget refusal
  tries one bounded reclamation pass (retried once only when bytes were
  released at once); Policy and Overflow refusals do not reclaim. A refusal is
  a recoverable `Refusal`; the first 16 and every 64th log the exact resource,
  size, need class, space, reason, pressure state and card figures.
- `shadow::evict_pressure(max_idle_ms, any_age, most)`: LRU eviction of cached
  windows held only by the table (`Arc` count 1, one host reference), not
  invalidated, not in place, not dirty/pending; chosen under one write lock,
  marked invalidated, counted, and retired through the submission watermark
  so holders and GPU work keep their bytes and no invalidated window is
  handed out. `busy`/pinned windows and dirty data are preserved. The table's
  lock is tried (`try_write`), not waited for: a refusal raised inside
  `loose_in` already holds it, and blocking there would deadlock; when the
  table is busy the pass evicts nothing.
- `mem::line()`: once-a-second `adaptive memory:` line (only when its key
  changed; the key includes state, percent, committed and separate host/GPU
  reservations, transitions, admissions, rejections, evictions and bytes,
  reclaimed bytes, failed reclamations, cached windows and bytes, pooled
  buffers): pressure state, thresholds, transitions, accounted host and GPU
  buckets, of which retired, reservations, window cache and slot pool,
  evictions, reclaimed bytes/passes/failed attempts, admissions/attempts/
  rejections by reason/deferred, admission latency and host shadow buffer
  allocation latency (shared-buffer alloc+map), events, and the system card
  budget/target/in-use count named "system count, not a wired-memory
  measurement". `shadow memory:` is unchanged.
- Tests in `mem::tests`: disjoint buckets and no double count; threshold
  table and hysteresis and settle; multiple signals, floors and configured
  marks; policies changing real decisions per state; GPU admission against
  card target and reservations; concurrent reservations preventing
  overcommit and releasing on drop; refusals counted by reason; Critical
  reclaim releasing caches and counting failed attempts; ignored
  `measure_adaptive_memory`. New device tests in `shadow::shadow_memory_tests`
  cover pressure changing whole-copy limits, LRU/reference/dirty-aware
  eviction (including that pending retired is not double-counted in
  `committed`), a 64-window stress holding dirty and in-use windows valid, and
  a limited budget refusing a window recoverably and recovering, also under
  Elevated pressure inside `find` (which holds the window table lock) without
  a deadlock. 8 `mem` tests
  pass (1 ignored by default), 55 `shadow::` tests pass (2 ignored),
  `residency::` 3, `cardmem::tests` 8, `pool::tests` 7; `cargo clippy` reports
  0 warnings. `cargo fmt --check` on the new `mem.rs` passes; the rest of the
  tree has pre-existing formatting differences and was not reformatted.

### Measurements (D3DMetal device under Wine)

- `measure_adaptive_memory` (ignored by default, final run): accounting
  snapshot 21 ns/call (20,000 calls); admission core (`Book`, no lock/system
  query) 7 ns per reserve+release; real `reserve`+release of 64 KiB 2.48 µs
  per call (256/256 admitted). 16 fresh 4 MiB windows: 743.3 µs each under
  Wine (range 709–1,311 µs across runs), a reused window hit 0.036 µs (2,000
  hits); 64 MiB materialised. The final accounting print: host 69,632 KiB
  (57,344 KiB of it pending retired, reported apart and not added again),
  committed 69,632 KiB. NORMAL and HIGH evicted 0 (fresh windows kept);
  CRITICAL evicted 14 windows (57,344 KiB), keeping 2 held windows; one
  evicted window rematerialised later (4 MiB churn, 3 cached after); after
  the submission watermark 8 buffers (32,768 KiB) were pooled and a CRITICAL
  reclaim pass released them at once; evictions totalled 15 (61,440 KiB),
  reclaimed 32,768 KiB in 1 pass, 0 failed reclamation attempts.
- Final Wine title run, 240 s, final build after all Part 6 fixes (D3DMetal,
  direct launch): stayed on the startup screen at 30.0 fps (13 draws a frame)
  for the run. Pressure: NORMAL -> ELEVATED once (22:39:40, 15 % card use,
  host pressured, RAM short 0 MB, 2,159 MB available), then ELEVATED for the
  rest; no CRITICAL this run. 8 admissions of 8 attempts, 0 refusals,
  0 evictions, 0 invalidated windows, 8 windows cached (32 MiB), 0 allocation
  failures, 0 reclamation passes (no CRITICAL). Last adaptive line: accounted
  host 987 MB (32 MB shadow, 891 MB host textures, 64 MB staging pool),
  GPU 640 MB (texture pool), of which 0 MB retired, 0 MB reserved; system
  card count in use up to 2,021 MB of the 5,461 MB budget (target 5,120 MB);
  admission mean 51.12 µs (max 350 µs), shadow allocation mean 1,197.1 µs
  (max 3,705 µs); 8 events recorded. Registered title buffers 1,049,661 KiB;
  live shadow buffers peaked at 8 (32,768 KiB); 178,176 KiB logical served by
  ranges of the one large buffer; 0 mesh shader errors. The run did not reach
  the scene change or a playable world.
- Earlier Wine title runs: a 240 s run of the same policy before the
  accounting/deadlock fixes reached CRITICAL at RAM short 411 MB and returned
  to ELEVATED 9 s later (3 transitions; the five-tick fall de-bounce held it
  through a short dip), 8/8 admissions, 8 windows (32 MiB), reclaimed 448 MB
  in 3 passes from empty pools, accounted host 829 MB (32 MB shadow, 797 MB
  host textures), GPU 512 MB (texture pool), system card count up to
  1,876 MB, admission mean 57.62 µs, shadow allocation mean 1,095.1 µs. A
  240 s run before `settle` stayed at 30 fps with 5 transitions (CRITICAL at
  RAM short 663 MB, and again at 591 MB with critical commit), 8/8 admissions,
  8 windows (32 MiB), reclaimed 384 MB in 3 passes, system card count up to
  2,132 MB, admission mean 74.12 µs. A 420 s run before `settle` showed 15
  transitions, several 1 s apart (RAM shortfall / critical commit flickering),
  9 admissions of 9, 9 windows (40 MiB), reclaimed 256 MB in 2 passes. A
  300 s run with the two-tick `settle` still had 37 transitions because 1–3 s
  RAM-shortfall gaps (0 <-> ~416 MB) fell and rose again; the five-tick
  de-bounce was adopted after it. None reached the scene change.
- Part 5 baseline (240 s, previous tag v0.4.0): live shadow peaked at
  179,433 KiB with 32 windows cached, 36 windows materialised, 3 spans,
  0 allocation failures, 114,336 window requests; it reached a scene change
  only in its final seconds (1.05 GiB registered) and ended at 0.3–1.4 fps
  with 11 mesh shader compile failures, before a playable world. The Part 6
  runs stayed on the startup screen (1,049,661 KiB registered, up to 9
  windows / 40,960 KiB live) and did not reach that scene change, so the
  before/after scene peaks are not comparable.

### Limits

These limits describe v0.5.0 as shipped; the Part 10 working tree extends
admission and accounting as noted in [Unreleased](#unreleased--part-10-world-load-recovery--system-stabilisation).

- Accounted bytes are Elvora's own counters (allocated capacity, disjoint
  buckets for shadow memory, host texture copies, the staging/slot/texture
  pools and retired shadows reported apart), not measured resident or wired
  memory. Render targets, compute/indirect resources, pipelines and GPU
  textures are not bucketed; they enter pressure and limits only through the
  system's card count. `mem::reserve` is called by the shadow and card-side
  allocations above, not by host-texture copies, pool blocks or those other
  resources. No Metal wired-memory measurement is available through D3DMetal;
  `recommendedMaxWorkingSetSize` and the system card count are named as the
  system's figures, not the kernel's `maxWired`. The 4.5 GB host copy, 6.2 GB card, 713 MB host
  texture, 384 MB pool, 1.4 GB RAM shortfall and `required > max` baselines
  were not reproduced in-game: the Wine runs never reached the playable world
  or the Prestream stage, and no `required > max` error was observed in them.
- The memory-pressure state only takes effect through the allocation and
  cache paths above. `Need::Frequent` and `Need::Temporary` are admission
  classes exercised by tests and ready for callers; the existing allocators
  pass Essential, Cached and Optional. Card-side copies (`VICTORY_CARD_BUFFERS=0`
  turns them off; they are also skipped while `cardmem` denies copies) and
  the opt-in card windows/bars (`VICTORY_CARD_WINDOWS_MB`,
  `VICTORY_WINDOWS_BAR_MB`) held 0 MB in the title runs; their admission
  reservation is in place and a refusal leaves their gauges untouched.
- Event-ring entries name the owner category and bytes, not per-allocation
  addresses. The event ring, diagnostics line and snapshot are bounded;
  `reserve` calls `GlobalMemoryStatusEx` and the pool/table try-locks on a
  cache miss, not on a hit or per draw.
- The percent signals use hysteresis and every fall waits five consecutive
  one-second ticks (`settle`, four seconds), but the RAM-shortfall and
  critical-commit floors are still measured once a second: a floor that
  stays high for one tick raises the state at once (a 1-tick spike raises
  CRITICAL for at least four seconds); a floor that stays lower for five
  ticks lowers it. The de-bounce was tuned from the Wine runs (5, 15 and 37
  transitions before it; 3 in the final run).
- No command-list splitting (Part 7), cross-queue crash recovery (Part 8) or
  unified GPU diagnostics beyond memory instrumentation (Part 9) is added.

## [0.4.0] — 2026-12-30 — Part 5: 4 MiB Windowed Shadow Memory

Version 0.3.0 is the previous tag; this tree has no v0.6.x line. Large title
buffers are now served by demand-driven 4 MiB cell windows with bounded root
views, covering reuse and a slot pool, a backward compatible change with an
opt-out switch, so the minor component increases.

### Changed

- `victory-gpu/src/shadow.rs`: the window is a fixed 4 MiB cell of the grid
  (`WINDOW`; `VICTORY_WINDOW_KB` cuts sized asks to 64 KiB–4 MiB). An ask
  inside one cell takes that cell's window; an ask that crosses a cell line
  takes one contiguous span over the cells it touches (`len > grid`), or a
  cached window that already holds it. Unaligned and partial asks reuse the
  cell window that holds them (`covering`: the smallest cached window that
  holds the whole ask, up to 256 keys behind the ask; a root view takes its
  cell window when cached, else a cached window that holds its cell).
- Root views (asks without a length, `len <= 1`) stay inside their 4 MiB
  cell or an existing window over it: a range-served buffer is never
  promoted to a whole copy for them.
  The promotion path (`decide(..., whole)`, `stats::unrange_buffer`) is gone;
  `decide` takes `(key, entry)` and `Entry.windows` stays true for the
  buffer's life. `VICTORY_WINDOW_TAILS=1` still allows a tail inside a cell.
- A new window supersedes the cached windows it wholly contains (`admit`):
  they leave the table, are marked invalidated and are `host::retire`d
  (holders keep their bytes until the submission watermark passes). A
  cached window the new one only partly overlaps stays cached (two spans
  sharing a cell, or a finer-grid window inside a span), so alternating
  asks reuse their windows instead of evicting and rematerialising them;
  partly overlapping windows duplicate their shared bytes while both live.
- Every window names its parent title buffer (`Shadow.parent`: resource,
  buffer start). `unregister` calls `forget_windows(resource, start, end)`,
  which removes that buffer's windows and any window made outside a buffer
  that overlaps the range; a new buffer at the same address never gets a
  freed buffer's window.
- `Shadow::Drop` no longer releases a cell window's host buffer when nothing
  holds it if the slot pool has room: it is pooled instead and the live
  allocated gauge drops while `stats::released` is not counted until the pool
  drops it (`slot_pool_clear` in tests).

### Added

- Slot pool (`SLOT_POOL`, `SLOT_POOL_BYTES`, at most `SLOT_POOL_MOST = 8`
  buffers): a pooled host buffer of the same size is reused for a new window
  before `host.shared_buffer` is called (`slot_pool_take`), counted as
  `slots_reused`/`slot_bytes`. `Shadow::new` adds the pooled capacity back to
  the live allocated gauge.
- Window metadata and test accessors: `Shadow.parent`, `Shadow.capacity`,
  `Shadow.id`, `asked` valid/asked range, `used` last use, the existing
  GPU-state and lifetime fields (`pending`, `flights`, `before`, card side,
  `Arc` count, `host::references`) and `invalidated`.
- `shadow::stats` Part 5 counters: `window_asks`, `asked_bytes`,
  `cross_window`, `spans`, `span_bytes`, `cell_hits`, `cell_misses`,
  `copied_bytes` (bytes copied from title memory on refresh) and
  `slots_reused`, `slot_bytes`, `pooled`, `pooled_bytes`, and the live gauge
  `active_windows` (windows cached in the table now; `take()` also reads the
  pool once for `pooled`/`pooled_bytes`). The once-a-second `shadow memory:`
  line appends: requests asked (KiB), cross-window requests (spans, KiB
  contiguous), cell hits, cell misses, KiB copied from title memory, active
  windows cached in the table, slot buffers reused (KiB), pooled KiB and
  buffers. `Stats::any` includes the new counters. `copied_bytes` counts
  copies through `Shadow::copy` (the host refresh path); the opt-in
  card-window fetch paths are not counted.
- Tests (`shadow::shadow_memory_tests`): `root_views_stay_in_their_cell_and_never_copy_the_buffer_whole` (replaces the promotion test),
  `unaligned_and_partial_window_requests_reuse_the_cell_window`,
  `cross_window_requests_use_each_cell_and_reuse_their_span`,
  `writes_across_a_window_line_reach_title_memory_and_reads_see_them`,
  `windows_belong_to_their_buffer_and_destroy_with_it`,
  `released_cell_windows_are_reused_from_the_slot_pool`,
  `root_views_and_spans_reuse_each_other_instead_of_evicting`; updated the
  whole-copy view expectations and `measure_shadow_memory` output. The 51
  non-ignored `shadow::` tests pass under Wine on D3DMetal (2 ignored).
  `peek` uses the 4 MiB grid for root asks and falls back to covering, so it
  finds the window `find` would reuse.

### Measurements (D3DMetal device under Wine)

- `host.shared_buffer` allocation + map, mean of five: 64 KiB 464 µs, 1 MiB
339 µs, 4 MiB 1,224 µs, 16 MiB 908 µs, 64 MiB 2,464 µs.
- Representative 4.25 GiB set (20 buffers, 4,456,448 KiB logical), one 64 KiB
range asked in each and a second in four: 24 cell windows materialised
(98,304 KiB allocated, 2.2% of logical), 0 whole copies, all 24 first asks in
19.6 ms, a reused window ask 0.058 µs; 2,024 range asks and 2,000 reused
window asks counted; after unregister 0 windows in the table, 24 invalidated
(98,304 KiB); after drop and `retire_all`: 0 KiB live, 65,536 KiB released,
32,768 KiB pooled in 8 slot buffers; 0 KiB copied from title memory (the asks
copy nothing until a refresh).
- Wine under D3DMetal, title run of 240 s: 1,098,997 KiB (1.05 GiB) of title buffers registered at the end; the one large buffer (174 MiB) was served by ranges (178,176 KiB), with 0 whole copies of it and 45 small-buffer whole copies in all (24,768 KiB). 36 windows were materialised in all (159,744 KiB: 33 cell windows and 3 spans of 8 MiB), 114,300 window hits were reused, 3 cross-window requests made 3 spans (24,576 KiB) with 2 cell hits and 4 cell misses, 4 windows were invalidated (16,384 KiB), 2 slot buffers were reused (8,192 KiB), 0 KiB pooled at the end and 0 allocation failures. Live shadow buffers peaked at 81 (179,433 KiB allocated, not resident), with 32 windows cached at the end; 0 KiB was released. 114,336 window requests asked 62,178,598 KiB (about 59 GiB) and 8,045,538 KiB (about 7.7 GiB) were copied from title memory on refresh. The title stayed at 30.0-30.6 fps with 13 draws a frame on the startup screen, then moved past it into a scene change (6-12 draws a frame, 15.4-31.5 fps, compute shaders compiled) where the spans appeared; at the end it slowed to 0.3 fps (3,932.8 ms) at 5 draws and 1.4 fps (729.1 ms) at 3 draws while 11 mesh shader pipelines failed to compile under Wine/D3DMetal and were marked no-op, and the 240 s timeout ended the run before a playable world. The window was not viewed: the startup screen and the world-load stages (Prestream) are not confirmed, and the 4.5 GB host-copy baseline is not comparable because the world was not reached.

### Limits

- The 4.25 GiB set is synthetic (its addresses are not backed by title memory
and it does not refresh), and the GTA VI world scene was not reached in the
Wine run: the world-load baselines (host copies 306 MB → 4,469 MB, card
memory 1,752 MB → 6,201 MB, the Metal `required > max` warning, the Prestream
stage) were not re-measured in-game.
- A span duplicates the touched cells' bytes while it is alive (wholly
contained cell windows leave the table; holders keep theirs until retired),
and two partly overlapping windows (two spans sharing a cell) duplicate their
shared cell while both are cached. Covering reuse scans at most 256 keys
behind the ask. The slot pool keeps at most 8 buffers (32 MiB for 4 MiB
cells). A root view's descriptor ends at its window's end (the 4 MiB cell
boundary, or an existing spanning window); a title shader that read or wrote
past that boundary through one root view would now read zero or lose writes.
The startup screen reached under Wine did not exercise this, nor cross-window
asks or invalidation (0 of each in the run), so it is unverified in gameplay.
- One small range allocates a 4 MiB cell window; only the pages read are
copied. Per-view `exact` copies are unchanged; card-side copies of windows
stay opt-in (`VICTORY_CARD_WINDOWS_MB`, `VICTORY_WINDOWS_BAR_MB`).
- No adaptive memory-pressure policy (Part 6), command-list splitting, crash
recovery or unified GPU diagnostics is added. No resident-memory measurement
is made or claimed; the line reports allocated host capacity.

## [0.3.0] — 2026-12-30 — Part 4: Shadow Memory Architecture

Version 0.2.1 is the previous tag; this tree has no v0.6.x line. Large title
buffers are now served by ranges instead of whole host copies, a backward
compatible change with an opt-out switch, so the minor component increases.

### Changed

- `victory-gpu/src/shadow.rs`: `decide()` no longer makes a whole host copy
  (`host.shared_buffer(size)`) for a title buffer of 16 MiB or more. It marks
  the buffer as range-served (`Entry::windows`) and answers each ask through
  the existing window table (`loose`, 4 MiB cells; `VICTORY_WINDOW_KB` for a
  finer grid), reused while a list or a slot holds it. Buffers below 16 MiB
  keep whole copies; `crate::inplace` still opens memory in place;
  `VICTORY_SHADOW_WHOLE=1` restores the old whole-copy behaviour for large
  buffers.
- A root view (an ask without a length, `len <= 1`) reads to its buffer's
  end: a range-served buffer asked that way is promoted to one whole copy
  (`decide(..., whole = true)`, `stats::unrange_buffer`) and its windows
  leave the table. The promotion is skipped while memory is short or the
  card is over its target (`deny_whole_buffers`); the buffer then keeps its
  tail window. The Wine title run showed a 174 MiB buffer asked through root
  views made two tail windows of 180 MiB at once and another per new address
  (six times the buffer).
- `unregister` takes the buffer's windows out of the table at once; holders
  (lists, slots) keep their bytes until the submission watermark passes
  (`host::retire`). Idle windows still go through `let_go_idle`.
- Window asks validate ranges: empty or inverted ranges and ranges whose
  rounded end would pass the top of the address space return `None`; a
  debug assertion checks that every window handed out holds its ask.

### Added

- `shadow::stats`: a once-a-second `shadow memory:` line from
  `host::Meter::frame` that keeps logical sizes and allocated host capacity
  apart (never called resident): title buffers newly served by ranges,
  logical KiB served by ranges of KiB registered, whole copies made and KiB
  allocated, range asks of range-served buffers, windows materialised,
  window hits reused, invalidated and KiB, KiB released, allocation
  failures, and live shadow buffers with allocated KiB.
- Tests (`shadow::shadow_memory_tests` and `whole_copy_tests`): window
  alignment and coverage, refused bad ranges, small whole copies against
  large range windows, reuse, byte-for-byte refresh of a window from title
  memory, root-view promotion, per-buffer unregister (with concurrent
  asks), a 992 MiB representative set whose ten windows take 40 MiB, and the
  stats line format. `measure_shadow_memory` (ignored by default) measures
  allocation cost by size and the 4.25 GiB baseline set.

### Measurements (D3DMetal device under Wine)

- `host.shared_buffer` allocation + map, mean of five: 64 KiB 476 µs, 1 MiB
  503 µs, 4 MiB 730 µs, 16 MiB 1,060 µs, 64 MiB 2,832 µs. This justifies the
  16 MiB threshold: a small whole copy costs about one window allocation,
  while a 16 MiB buffer is four windows and its whole copy is one allocation
  and one offset space.
- Representative 4.25 GiB set (20 buffers, 4,456,448 KiB logical), one 64 KiB
  range asked in each and a second in four: 24 windows materialised
  (98,304 KiB allocated, 2.2% of logical), 0 whole copies, 24 first asks in
  20.3 ms in all, reused window ask 0.060 µs; after unregister 0 windows in
  the table, 24 invalidated, 98,304 KiB released, 0 KiB allocated afterwards.
- Wine under D3DMetal, title run of 240 s to its account picker (21–30 fps,
  1.0 GiB of title buffers registered): the one large buffer (174 MiB) is
  asked through root views and copied whole once (178,176 KiB); live shadow
  buffers stay at 2 (182,272 KiB allocated), 0 allocation failures, and
  window asks are reused hundreds of times a second. A build without the
  root-view promotion reached 16 live copies and 1,216,512 KiB in the first
  40 s of the same startup (tail windows of that buffer).

### Limits

- The 4.25 GiB set is synthetic (no title memory is read) and stands for the
  earlier 4,469 MB whole-copy baseline, which was not re-measured in-game:
  the world scene was not reached.
- Root views into range-served buffers promote the buffer to one whole copy;
  bounding root-view reads to 4 MiB windows is Part 5's work and builds on
  these windows.
- One small range allocates a 4 MiB window; only the pages read are copied.
- Per-view `exact` copies are unchanged; card-side copies of windows stay
  opt-in (`VICTORY_CARD_WINDOWS_MB`, `VICTORY_WINDOWS_BAR_MB`).
- No resident-memory measurement is made or claimed; the line reports
  allocated host capacity.

## [0.2.1] — 2026-12-30 — Part 3: Ambient Shader Recovery

Version 0.2.0 is the previous tag; this tree has no v0.6.x line. This part
restores intended behaviour without changing interfaces, so the patch
component increases.

### Fixed

- Ambient stand-in on Wine (`crates/victory-gpu/src/ambient.rs`). Root cause
  of the compile failure: the KEEP pass called `GetDimensions` on a
  `RWTexture2D<float3>`, which `vkd3d-shader` 1.18 refuses with `E5005:
  Method 'GetDimensions' is not defined on type 'RWTexture2D<float3>'`.
  Image sizes now arrive through the root constants (`Set`: `width`,
  `height`, `slices`); the host validates dimensions, format, flags and
  views before a pass records work, and the shader clamps texel reads.
- Cells and points writes. `vkd3d-shader` 1.18 does not implement stores to
  structured buffers and has no `Load` on `RWByteAddressBuffer`. On D3DMetal
  under Wine, `InterlockedExchange` on a structured buffer addresses element
  `i` at word `i + i / 4` (the scalar coordinate's y component is read as a
  byte offset). Typed `RWBuffer<T>` shaders overflow D3DMetal's pipeline
  compiler stack. The shader now reads through structured views (u1, u2) and
  writes through `RWByteAddressBuffer` views of the same buffers (u3, u4)
  with `Store`; the root signature adds root UAVs 3 and 4 and the host binds
  the same buffers to them.
- Fill and march validation now uses `fill_ok` and `march_ok` directly.

### Added

- `ambient::stats`: counters for compile attempts, compiled shaders, compile
  failures, created pipelines, pipeline failures, dispatches recorded in
  lists, and request refusals by reason (`allocation`, `missing view`,
  `dimensions`, `format`); one line a second from `host::Meter::frame` while
  anything happened. A failed build or absent optional pass is counted once
  in the compile/pipeline counters (or logged), not as a refused request. A
  recorded dispatch is never counted as a GPU completion.
- Compiler text and the failing pass are logged on compile and pipeline
  failures; validation refusals log once with their reason.
- Device tests (`ambient::device`, need a D3D12 host device): old
  GetDimensions shader refused with E5005; fill against a CPU reference on
  small, non-square, volume and 1920 × 1080 images; keep and mean against a
  reference (including the slow mean's read-modify-write); place, gather and
  raise on 1 × 1 to 160 × 90 images with non-zero light; clear_air and
  clear_march against a reference; broken shaders and failed allocations
  counted once and not as rejected requests. Pure unit tests cover the
  settings, role names, dual-resolve checks, invalid and oversized images
  and wrong formats and flags in `fill_ok`/`march_ok`/`dims_ok`/`views_ok`/
  `resolve_uav`, and the stats line. Missing-view and wrong-format refusals
  in `draw.rs`, `fill` and `clear_march` are counted and warned once, with no
  runtime tests. The `VICTORY_GATHER_SHARED` path uses 32 scalar groupshared
  variables with unrolled constant-index reads and writes instead of indexed
  groupshared stores that vkd3d 1.18 refuses with E5017; it compiles and
  builds a pipeline under Wine when the switch is set, but is not run on
  Wine by the tests.
- `measure_ambient_costs` (ignored by default): compile, root signature,
  pipeline state, buffer allocation, recording and submit+wait times and GPU
  memory.

### Compatibility

- Validated with `vkd3d-shader` 1.18 under Wine (`target/wine-cx`, Apple
  D3DMetal, Apple M3 host) through `D3DCompile` (`d3dcompiler_47`), shader
  model `cs_5_1`. Microsoft's `d3dcompiler_47` accepts the same shader.

### Measurements (D3DMetal device under Wine)

- Compile RAISE (`cs_5_1`): 36.8 ms, 43,308 bytes.
- Root signature: 0.13 ms. `CreateComputePipelineState`: 0.11 ms.
- `make` of all passes, root signature and both buffers: 285 ms.
- `uav_buffer(73,744)`: 0.23 ms.
- FILL 640 × 360: 24 µs recorded in a list, 340 µs submitted and waited for.
- Memory: cells 73,744 B, points 691,200 B, 4,096 descriptor slots of 24 B.

### Limits

- Production has no GPU-completion or GPU-failure counter; dispatch counts
  mean recorded in a list.
- GTA VI under Wine reached only the account picker (30 fps, 13 draws a
  frame) with no ambient compile error and no ambient dispatch. In-game
  ambient rendering and world loading are not verified.

## Before 0.2.1 (same 0.2.0 branch)

- ExecuteIndirect counted execution path: signature/range/pipeline checks,
  GPU argument clamps, `indirect::stats`, one-second log line, device tests
  and measurements (Part 2).
- Argument-clamp shaders avoid indexed `groupshared` stores and structured
  buffer stores, which `vkd3d-shader` 1.18 rejects with E5017 (Part 1).
