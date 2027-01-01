# GPU synchronisation, cross-queue reliability and crash recovery (Parts 8–10)

This page documents the Part 8 synchronisation layer added in v0.6.1. It
covers the original execution paths, the new state model, fence ownership,
dependency tracking, timeout and recovery rules, resource lifetime, Metal
error reporting limits, crash diagnostics, tests and known limits. It is not
a general GPU diagnostics dashboard; Part 9 and Part 10's targeted world-load
fixes and measurements are recorded in [`docs/RELEASE_STATUS.md`](RELEASE_STATUS.md)
and in the Part 10 section below.

## Original architecture (before Part 8)

- **Direct host queue.** `crates/victory-gpu/src/host.rs` owns one D3D12
  device, one direct command queue, one internal D3D12 fence and one event.
  `Host::submit` sends closed command lists, signals the fence once after the
  last part and either waits synchronously or queues a `Flight` for the late
  path. `relay_land`/`settle` copy results back, release tables, write
  bottom-of-pipe values, signal title fences and only then advance `FINISHED`
  and call `bury` for retired objects.
- **Title command queues.** `queue.rs` wraps each title D3D12 command queue.
  A submission whose queue waits for an unreached fence or an unmet memory
  value is kept in `Held` work (`Wait`, `Value`, `Run`, `Signal`) and released
  by `release_held`. `submit_cut` and `submit_split` preserve Part 7's cuts at
  memory waits and split lists into parts; `queue::behind` (`late`) moves the
  same work into an ordered asynchronous lane (`Job::Wait/Value/Run/Joined/
  Lists/Signal/Present`) when `VICTORY_ASYNC_SUBMIT=1` or the relay path is
  active.
- **Title fences.** `fence.rs` is a virtual D3D12 fence: an atomic 64-bit
  value read directly by the title, a vector of event waiters, and a
  `SetEventOnCompletion`/`Signal` surface. Before Part 8 it stored any
  signalled value directly (so a stale signal could move a fence backwards),
  treated a null-event wait as `E_NOTIMPL` unless the late path ran, and a
  blocked event wait used `WaitForSingleObject(..., INFINITE)`.
- **Upload-ahead copy queue.** `texture/ahead.rs` owns a separate D3D12 COPY
  queue and two worker threads, each with its own command allocator, list,
  fence and submission value. A worker that failed to copy still called
  `finish(jobs)` and marked the texture upload `DONE`; that was a concrete
  false-completion bug fixed in Part 8.
- **Resource lifetime.** Host lists, `Detached`/`Flight` values and retired
  D3D12 objects were protected by `STARTED`/`FINISHED` and `RETIRED` burial;
  Part 6 reclamation used the same submission watermark and never forced a
  global GPU wait solely to reclaim memory.

## Unified submission state model

`crates/victory-gpu/src/sync.rs` is a pure-std, bounded tracker. Each
submission has a unique monotonic `SubmissionId`, a `QueueId`, optional
dependencies, optional resource ids, a fence/expected value, timestamps and a
final outcome. All state lives behind one mutex; no command-list data,
payload bytes or resource objects are stored.

```
CREATED → RECORDED → QUEUED → SUBMITTED → EXECUTING → COMPLETED
   │          │          │          │           │
   └──────────┴──────────┴──────────┴───────────┴→ FAILED / CANCELLED / TIMED_OUT
```

- Transitions are validated (`SubmissionState::allowed`). Invalid moves are
  rejected with `TransitionError::InvalidTransition` and counted in throttled
  diagnostics; an unknown id returns `UnknownSubmission`.
- `SUBMITTED` requires all submission dependencies satisfied, the queue not
  stalled and the device not marked lost. Waiting on a fence also records the
  dependency wait start.
- Terminal submissions are removed from the live map. A bounded `recent`
  history (default 64) and a smaller `failed` history (default 16) preserve
  diagnosis without unbounded growth. `SubmissionInfo` exposes queue identity,
  dependency/dependent ids, unsatisfied dependencies, resource ids, age, wait
  time, fence, failure, outcome and recovery.
- Queues are registered in the tracker when created (`Direct`, `Compute`,
  `Copy`, `Bundle`, `Other` mapped from the D3D12 command-list type). Read and
  execute writes in the table below:

| Writer | Tracker identity |
| --- | --- |
| Host direct queue | `Host.sync_queue` registered at device creation |
| Host internal fence | `Host.fence_key`, a unique tracker key (never a recycled address) |
| Title virtual fences | `Fence.key`, allocated once at creation via `new_fence_key()` |
| Upload-ahead copy workers | Copy queue registered once; each worker fence has its own key |
| Title queues | `Queue.sync_id`; address→id map serves the async lane |

## Cross-queue dependency tracking

- Submissions created by the host carry the host queue id, their fence
  expectation and host-list resource identities. The host binds the fence via
  `submit_with_fence` after the Part 7 plan, so Part 7 split parts still share
  one submission, one final fence value and one completion.
- Title queue waits call `queue_wait(queue, fence_key, expected)` before any
  `Held` or async-lane work is queued. A queue wait records a waiter with the
  queue id; `queue::signal` records the producer queue and expected value
  before the deferred `Signal` executes (`note_fence_producer`). Diagnostics
  therefore name the consumer queue, waiting submission and, when known, the
  producer submission.
- `Tracker::create(queue, deps, resources)` links producer and consumer ids
  and rejects missing producers. `add_dependency` checks reachability before
  mutating the graph and records a cycle path when the new edge would close a
  cycle.
- A fence signal advances only values above the current completed value and
  evaluates dependency/fence waiters. A producer submission's completion
  removes it from dependents' `unsatisfied` sets. A failed producer propagates
  `DependencyFailed` transitively; a failed fence fails its waiting
  submissions, stalls the waiting queues and records recovery.
- A consumer cannot enter `SUBMITTED` while it has unsatisfied dependencies
  (`DependenciesPending`). Part 7 split order is preserved because parts are
  never split into separate tracker submissions; a later part cannot overtake
  an earlier part on the same queue, and the single final fence signal
  satisfies the one bound expectation.

## Fence lifecycle and failure handling

- **Monotonic values.** `fence::set_with` asks the tracker first. `Advanced`
  stores the higher value and wakes waiters; `Duplicate` is idempotent and
  counted; `Stale` (a value below the completed value) is ignored with a
  warning and never moves the fence backwards; `Rejected` means the fence was
  marked failed and does not advance the value. `completed` remains the last
  successfully reached value.
- **Unique ownership.** A virtual fence owns a `FenceKey` allocated at
  creation. Fence identity is never derived from the object address, so a
  freed and reallocated fence cannot inherit stale completion state. The host
  D3D12 fence uses its own unique key. Product code records the producer queue
  at the queue `Signal` call before any deferred execution.
- **Failure is not completion.** `Tracker::fence_fail` stores a separate
  failure reason, fails waiters expecting values above the completed value,
  stalls affected waiting queues and wakes CPU waiters. `fence::fail_all`
  sets events for every live virtual fence and marks them failed; events wake
  blocked CPU threads, but the completed value stays unchanged and
  `SetEventOnCompletion` on a failed unreached value returns `E_FAIL`. Host
  wait loops re-check the tracker failure after the event fires, so a woken
  wait can never be mistaken for success. `fence::signal` returns `E_FAIL` for
  a rejected (failed-fence) signal.
- **Explicit wait semantics.** `SetEventOnCompletion` with an event returns
  `E_FAIL` immediately when the fence already failed, returns `S_OK` and sets
  the event when the value was already reached, and otherwise registers the
  (value, event) pair once and returns `S_OK`. With a null event, production
  waits in short slices (`poll_ms`, default 50 ms, never a tight spin),
  checking fence failure and device removal, logging slow waits at the soft
  threshold and returning an explicit failure at the configured bound. In
  unit tests the bound is 250 ms so the pre-existing fence test stays fast.
- **Host fence waits.** `wait_host_event` in `host.rs` replaces the previous
  `WaitForSingleObject(..., INFINITE)` on the host fence, settle path, relay
  and late helpers. It waits in slices, checks the sync fence failure and
  `GetDeviceRemovedReason`, evaluates tracker timeouts once a second and logs
  slow waits. A timeout alone does not abort a live device; fence failure or
  device removal returns an error that flows to `Host::fail`.

## Timeout detection

- Time uses `sync::monotonic_ms()` (a `std::time::Instant` epoch), never wall
  clock jumps. Defaults: soft 10,000 ms, hard 60,000 ms. Environment:
  `VICTORY_SYNC_TIMEOUT_MS` (soft) and `VICTORY_SYNC_HARD_TIMEOUT_MS` (hard);
  values are clamped to at least 1 ms and the hard value is never below soft.
- The tracker records age, dependency wait, GPU completion wait and queue
  state. A soft timeout records one throttled diagnostic per key
  (`SubmissionSlow`) and does not fail work.
- **Deadlock vs slow execution.** Work waiting on a submission dependency, a
  fence or a queued/recorded state is hard-eligible: reaching the hard
  threshold marks it `TIMED_OUT`, stalls its queue, fails it and its
  dependents, fails fences owned by the stalled queue, and records a Level 2
  recovery. Work that is only `SUBMITTED`/`EXECUTING` with no dependency or
  fence wait is execution-only: a long legitimate submission gets a slow
  warning and is never force-failed by a timeout. `note_progress` refreshes
  progress timestamps. Device/fence failure still ends it explicitly.
- Waiters block on condvars/events or bounded `WaitOnAddress` slices. The
  tracker never busy-spins and never calls a global GPU wait to detect a
  stall.
- `evaluate_timeouts` returns `slow`, `timed_out`, `failed_dependents` and
  `stalled_queues`. A timed-out submission is reported once; a second pass
  finds it only in bounded failed history.

## Recovery levels

| Level | Trigger | Implemented behaviour | Not done |
| --- | --- | --- | --- |
| L1 Submission | Command-buffer/copy/fence/signal failure or timeout of one submission | Mark `FAILED`/`CANCELLED`/`TIMED_OUT`; propagate `DependencyFailed` to dependents; fail produced fences and wake waiters; keep unrelated queues running; pin resources with unknown GPU ownership | No speculative re-execution of arbitrary command lists |
| L2 Queue stall | Fence failure to a waiting queue, owner queue failure, or hard timeout | `recover_queue`/`stall_queue`: mark queue stalled, fail its live submissions, fail fences it waits on/produces, reject new submissions with `QueueStalled`, drop held/async-lane work for that queue, record diagnostics; `Held` clearing avoids running work with unresolved dependencies | No backend reset or forced execution of failed waits; resume only through `resume_queue`, which refuses while the device is lost and returns false if work is live |
| L3 Device failure | `device_lost` (Metal/D3D12 device removed) | Mark device unavailable; stop accepting new host work (`Host::submit` returns), fail all live submissions and fences, resolve CPU waiters with `Failed`, release tracked resources only after this confirmed device termination, preserve diagnostics; `fence::fail_all` wakes live title event waiters | No Metal device reset, no device re-creation, no pretend recovery; `resume_queue` and `create` reject work |
| L4 Runtime termination | Unrecoverable host failure | `Host::fail` captures a bounded sync crash snapshot **before** `device_lost`, appends the device summary and snapshot to the existing reporter text, marks the device lost, wakes live fence events, keeps the existing crash reporter/abort behaviour | No attempt to keep rendering on a failed device |

Recovery actions and outcomes are kept in a bounded 16-entry history
(`RecoveryRecord { level, action, outcome, at_ms, submission, queue }`).
`shutdown` is the runtime-exit path: it fails all live submissions, fails and
clears all fence waiters, releases resources and records a Runtime recovery;
waiters return immediately with failure instead of blocking.

## Resource lifetime and memory-manager integration

Resources have tracker states `Allocated`, `Recorded`, `Queued`,
`WaitingDependency`, `Executing`, `SafeToReclaim`, `Abandoned` and `Reclaimed`.
`holders` is the set of live submissions referencing the resource.

- A resource becomes `SafeToReclaim` only when no live holder remains after
  confirmed completion, cancellation before GPU submission, or confirmed
  device termination. `Tracker::reclaim_resource` refuses a referenced
  resource (`StillReferenced`) and refuses an abandoned resource
  (`UnconfirmedOwnership`).
- A failure of a `SUBMITTED`/`EXECUTING` submission marks every resource it
  held `Abandoned`: command-buffer completion is unknown, so it is never
  reclaimed on timeout or isolated failure. A failure before submission
  (`CREATED`/`RECORDED`/`QUEUED`) has known ended ownership and can release.
- Hard timeout marks GPU-owned submissions failed with unknown ownership, so
  their resources are abandoned, **not** released because a fence timed out.
- A title queue wait on a fence that reaches the hard threshold fails the
  fence (never advancing completion) and stalls that queue; host, copy and
  blocking fence waits advance the monotonic clock with `sync::tick()` before
  evaluating timeouts. Finished resource/fence bookkeeping is pruned at
  bounded caps (4,096 resource records, 8,192 fence records); failed fences,
  records with live holders and abandoned resources are kept.
- Device loss (`device_lost`) is confirmed termination: it clears holders and
  marks remaining non-reclaimed resources `SafeToReclaim`, permitting release
  without a use-after-free assumption. It does not make the device available.
- The host passes host-list identities as resource references and releases
  them when a synchronous submission completes or a flight lands in
  `relay_land`/`settle`. Actual D3D12 object release remains on the existing
  Part 4–7 gates (`FINISHED`, `RETIRED`, `bury` and Part 6 pressure policy);
  the tracker adds bookkeeping, not a second allocator. Split parts share the
  same submission and ownership until the single final fence completes.
- `Host::fail` includes `mem::pressure().name()` in the crash snapshot; memory
  pressure remains the Part 6 source of truth and is not recalculated on the
  failure path.

## Metal error propagation

D3D12/D3DMetal exposes HRESULT errors and device-removed reasons, not public
Metal command-buffer status/NSError fields. The tracker therefore has a
`MetalErrorInfo` record with optional command-buffer status, completion
status, domain, code and description; a diagnostic layer can fill those fields
when available, and `Failure::submission_with_metal` carries them into failed
outcomes and snapshots. Implemented propagation:

- D3D12 `Signal`, `SetEventOnCompletion` and event-wait errors are returned
  as strings/HRESULT failures and reach `Host::fail`; fence failures mark the
  tracker failed before termination.
- Device removal is checked with `GetDeviceRemovedReason` in host waits,
  copy-worker waits, fence null-wait and settle paths; the reason marks the
  device lost and is preserved in the crash text.
- The upload-ahead copy worker returns explicit errors from allocator/list
  reset, close, `ExecuteCommandLists` casting, `Signal`, event registration
  and wait. A failed batch is not marked complete (`finish` is not called);
  callbacks are not run, `HostTexture::ahead` returns to `LISTED` for the
  ordinary list upload path, bytes/waiters are released and waiters wake.
- Resource allocation/encoding failures that D3D12 reports as HRESULTs stay on
  the existing error paths and are never converted into successful no-ops. The
  original early Part 7 crash log showed
  `MTL4CommandQueueErrorDomain Code=3 Insufficient Memory
  (kIOGPUCommandBufferCallbackErrorOutOfMemory)` followed by `0xc0000005`;
  these Metal fields are recorded when a caller supplies them in a failure,
  otherwise the available HRESULT/device reason is recorded and the snapshot
  explicitly says Metal detail is `none`.

## Diagnostics and crash information

- Throttled events (`EventKind`: slow, timed out, stale, duplicate, failed
  fence, cycle, missing producer, queue stalled, dependency failed, device
  lost, invalid transition, recovery, resource blocked, failed) are bounded by
  `event_limit` (default 128), `throttle_ms` (default 1,000) and
  `max_events_per_key` (default 8). Suppressed counts are retained; a persistent
  failure cannot flood logs.
- `diagnose` reports findings: `UnsignaledFence` (expected/observed, waiter
  count and oldest wait), `DuplicateFenceSignal`, `StaleFenceSignal` (with the
  attempted value), `MissingProducer`, `DependencyCycle` (path),
  `StalledQueue`, `WaitingOnFailedDependency`, `FenceFailed`, `SlowSubmission`
  and `TimedOutSubmission`.
- `crash_snapshot(memory_pressure)` is capped at 4,096 bytes (`SNAPSHOT_MAX`)
  and contains: header with monotonic time and pressure, device/live/queue/
  fence/resource/suppressed counts, lifetime stats, last completed, last
  submitted, last failed submission, up to 12 live submissions (queue, kind,
  state, deps, unsatisfied, fence, age, wait, resource count, outcome,
  failure), unresolved fences with completed/expected/failure/waiters/oldest
  wait, cross-queue dependency edges and fence producer mapping, recent
  recovery history and recent completed/failed history. Long failure and
  Metal descriptions are clipped; if the byte budget fills, later lines are
  dropped rather than allocating or growing the report.
- `Host::fail` builds the snapshot before `device_lost`, appends it to the
  existing failure text after marking the device lost, calls
  `fence::fail_all`, and then invokes the existing crash reporter/abort. This
  does not rely on the title's own crash handler.

## Deterministic tests

`sync::tests` has 20 Wine-run unit tests (all simulated state-machine/backend
behaviour, not real Metal hardware proof). Required table coverage:

| Requirement | Test | Result |
| --- | --- | --- |
| Normal queue execution | `normal_queue_execution_completes_and_releases_resources` | Pass |
| Multiple queue execution | `multiple_queues_execute_and_track_independently` | Pass |
| Cross-queue dependencies | `cross_queue_dependencies_block_until_the_producer_fence_signals` | Pass |
| Fence signal and wait | `fence_signal_and_wait_follow_monotonic_values` | Pass |
| Duplicate fence signal | `duplicate_and_stale_fence_signals_are_handled_without_regression` | Pass |
| Failed submission | `failed_submission_propagates_to_dependents_and_fence_waiters` | Pass |
| Unsignaled fence | `unsignaled_fence_is_detected_with_oldest_waiter_age` | Pass |
| Dependency cycle | `dependency_cycles_and_missing_producers_are_detected` | Pass |
| Queue timeout | `queue_timeout_is_detected_soft_then_hard_with_stalled_queue` | Pass |
| Resource lifetime | `resource_lifetime_is_safe_on_completion_failure_and_cancel` | Pass |
| Split submissions | `split_submissions_keep_part_order_and_shared_resource_lifetime` | Pass |
| Device failure simulation | `device_failure_marks_unavailable_resolves_waiters_and_never_pretends_recovery` | Pass |
| Runtime shutdown | `runtime_shutdown_resolves_all_waiters_without_blocking` | Pass |

Additional tests cover `execution_only_slow_work_is_not_force_failed_by_timeout`,
diagnostic throttling and history bounds,
`crash_snapshot_is_bounded_with_large_metal_description`,
invalid transitions, progress timestamps and the overhead benchmark
(`tracking_overhead_is_bounded_in_time_and_memory`). Existing suites
(`fence::tests` 3, `queue::tests` 5, `queue::behind::tests` 4,
`submit::tests` 21 passed/1 ignored, plus the host/memory/shadow/indirect
suites listed in `docs/data/test_results.csv`) were rerun.

**Simulated vs real.** The 20 tests use the in-process tracker, virtual
fences and mocked failure data; they prove state transitions, monotonic
signalling, propagation, bounds and timer logic. They do not prove Metal
command-buffer recovery, real device reset (not implemented) or GTA VI world
loading. The host/queue integration tests and any Wine D3DMetal run exercise
the real crate path but not a real Apple Metal failure injection; the copy
worker failure path is covered by code review and state logic, not hardware
fault injection.

## Performance

- Normal path cost: one tracker mutex per create/transition/signal/complete,
  map lookups plus copied small vectors; no command data, no GPU wait, no
  extra command buffer, no global synchronisation. Diagnostics log only on
  thresholds/errors and are throttled.
- Measured in the unit test under Wine debug (not release): 20,000 tracked
  submissions (create, Recorded, Queued, submit-with-fence, signal, complete)
  took **359.94 ms total, about 18.00 µs per submission** on the test machine
  (Apple M3 host, Wine 11.0, x86_64-pc-windows-gnullvm debug build). This is a
  bookkeeping measurement, not submission latency or a frame-rate result.
- Bounded memory: live submissions are removed at terminal states; recent,
  terminal, failed, event, cycle, missing, recovery, throttle and per-fence
  producer maps (64 entries max) are capped. Snapshot allocation is capped at
  4,096 bytes. No unbounded submission history.
- Host waits use 50 ms slices (configurable `poll_ms`), not busy-wait loops;
  one tracker lock is never held while calling logging or host code.

## GTA VI integration status

See `docs/architecture.md` and `docs/RELEASE_STATUS.md` for the latest
direct-launch status. The string `Unsignaled CrossQueueBarrier` does not exist
in the repository source and was not found in the saved Part 7 logs. The saved
early Part 7 crash log shows `MTL4CommandQueueErrorDomain Code=3 Insufficient
Memory (kIOGPUCommandBufferCallbackErrorOutOfMemory)` then `0xc0000005`; the
final Part 7 240 s run stayed on the startup screen with 26,836 requests and 0
failed fences, one flight still in the air at timeout. Part 8's recovery and
timeout changes prevent failed/submitted work from blocking waiters
indefinitely, but this does not prove the old GTA VI crash was caused by
synchronisation or that it is fixed.

**Part 8 direct launch (final build, 180 s, Wine D3DMetal, Apple M3 8 GB).**
Command: `wine target/x86_64-pc-windows-gnullvm/release/victory.exe run
~/Library/Caches/Elvora/Victory/GTA6-stage/game_scarlett_master.exe --execute`
with `VICTORY_SKIP_CPU_CHECK=1 VICTORY_LATE_WAIT=1 VICTORY_RELAY=1`. It stayed
on the startup screen at 30.0 fps and 13 draws/frame with 0 dropped frames,
26 cached shaders, 0 compile failures, 0 failed fences (last Part 7 diagnostic
window: 124 requests, 152 parts, 0 failures, 124/124/0 fences), pressure
ELEVATED (3 transitions), accounted host 829 MB (textures 797 MB, shadow
40 MB) and GPU 512 MB. No Metal error, `Unsignaled CrossQueueBarrier` or
Elvora device-lost diagnostic appeared before the 180 s timeout. It did not
reach Prestream, a scene change or a playable world. An earlier run of the
same release before the final audit fixes reached a low-draw loading
state under CRITICAL pressure and hit `MTL4CommandQueueErrorDomain`
OutOfMemory at about 143 s, then exited code 1; it logged no
`Unsignaled CrossQueueBarrier` and no Elvora device-lost diagnostic. This is
the same host-texture/texture-pool memory exhaustion path as Part 7: the
Metal queue error is not returned through D3D12, so the sync layer cannot
observe or recover it and it remains unfixed. No claim is made that the old
crash is caused by synchronisation or is resolved.

**Part 9 working tree (unreleased).** Part 9 keeps the same queue order,
one-fence-per-submission and cross-queue dependency model; no extra GPU
synchronisation is introduced. It adds a separate post-paid wait budget for
ExecuteIndirect pipelines (default 10,000 ms via `VICTORY_INDIRECT_WAIT_MS`),
returns rejection reasons instead of silent indirect drops, adds measured
Metal wired-limit logging and shadow pressure eviction, and turns late
wait/relay off with a warning under `VICTORY_INPLACE=2` on this D3DMetal stack.
The GTA VI post-paid run reached world-load frame 3415 with 0 indirect drops
and waited 1531/1539 ms with `made=true`, then D3DMetal logged Metal 4
`Insufficient Memory` at 02:40:05 (about 5.3 GB card use against measured
maxWired 5461 MiB) and the process was killed at timeout. The Metal error
still bypasses D3D12 and is not a synchronisation failure; Part 9 does not
resolve it. Details: [`docs/RELEASE_STATUS.md`](RELEASE_STATUS.md).

**Part 10 working tree (bundled; acceptance not met).** The title's saved
WER text prints `Unsignaled CrossQueueBarrier: <title hash>` (`cf82834d`
earlier, `f8dcd913` in the Part 10 run); the string is not in this runtime's
source and the hash cannot be mapped to a tracker queue. Part 10 fixes the
tracker's own fence attribution: `FenceRecord` now keeps a bounded
`producer_queues` map per fence value (filled by `fence_producer`,
`submit_with_fence`, `bind_fence` and signals), so `stall_queue` fails only
waiters whose expected value the stalled queue actually produces; crash
snapshots print the per-value producer queue list and timeout reports keep
fences failed through `stall_queue`. D3D12 barrier semantics and queue order
are untouched. In the GTA VI direct launch, the final submission window had
0 failures (`fences signalled/completed/failed 82/81/0`, 63 deferred, one
flight outstanding), while the title crashed at `0xc0000005` at unmapped
generated-code address `0x2126bd453` and D3DMetal later emitted Metal 4
`Insufficient Memory` at `currentWired 5315 MiB` / `maxWired 5461 MiB`; both
still bypass or precede any tracker-controlled recovery. Crash diagnostics
now record `rip`/`rflags`/`mxcsr`, memory-region ranges, previous mappings
and executable anonymous code locations, follow leaf return addresses only
when executable, and guard the title's unhandled filter against re-entry
during a WER/dbghelp fault. Full results:
[`docs/RELEASE_STATUS.md`](RELEASE_STATUS.md).

## Known limitations

- D3D12/D3DMetal does not expose Metal command-buffer status or NSError
  fields directly; those `MetalErrorInfo` fields are optional and are filled
  only when a diagnostic layer provides them. Real Metal command-buffer
  failure injection is not available through the current backend tests.
- No speculative Metal device reset or device re-creation is implemented.
  Level 3 marks the device unavailable; Level 4 uses the existing fatal crash
  reporter.
- A live device with a genuinely hung (but not removed) fence keeps waiting
  with warnings after the hard threshold rather than aborting a legitimately
  long workload; device removal or fence failure is what ends the wait with
  failure. Queue waiters and dependency timeouts do hard-fail and stall
  affected work, and are evaluated from the host, copy and blocking-fence
  wait loops (not from a separate background thread).
- The memory manager's real eviction/allocation decisions still use the
  Parts 4–7 policies; Part 8 tracks host-list resources, marks them
  `Abandoned`/`SafeToReclaim` and refuses unsafe `reclaim_resource` calls,
  but `mem.rs`/`shadow.rs`/`resource.rs` do not consult the tracker table
  before evicting. This is bookkeeping plus safe ownership state, not a
  replacement allocator.
- The tracker stores resource identities and submission metadata only; actual
  GPU memory reclamation remains in the Part 4–7 memory manager. Copy-worker
  failure handling falls back to the ordinary list upload path and has no
  hardware fault-injection test.
- Part 7's submission-time limit remains for a single closed host list:
  it is atomic at submission time. Oversized title command lists are split
  earlier at recording time into ordered host segments, each submitted as
  its own run in the same submission and fence.
- Parts 9–10 fixes and diagnostics are not a completed milestone: GTA VI
  still stops in `Prestream` with the title `0xc0000005` at unmapped
  generated code and D3DMetal's Metal 4 `Insufficient Memory` at about
  5315/5461 MiB `currentWired`/`maxWired` on the 8 GB M3. Real Metal
  command-buffer status/error recovery and device reset are not implemented;
  the full diagnostics dashboard is not part of this tree.
