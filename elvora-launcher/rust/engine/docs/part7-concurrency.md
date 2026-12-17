# Part 7 — Parallel compilation and memory leases

Status: implemented in `arcane-cpu` and tested on the development Apple silicon host. Part 7 is an
opt-in library layer beside `JitEngine::run`; it is not wired into `Engine::run`, the launcher or a
game process. The interpreter remains the default and fallback path. No FPS result is claimed.

Estimate announced before implementation: 12–18 engineer-days / 7–10 agent-hours.

## What changed

| Area | Implementation |
| --- | --- |
| Scheduler | `TranslationPool` owns a fixed set of reusable workers, a bounded queue and chunked jobs. |
| Parallel translation | Independent decoded blocks are translated by workers with the same Part 3 `translate_with_options` path as sequential translation. |
| Batch owner | `JitEngine::compile_blocks` plans on the owner thread, translates in the pool, and stages pages before a single publication pass. |
| Coordination | Workers never touch an engine, cache, page or `Memory`. The owner thread performs planning, source revalidation, page publication, cache insertion and statistics updates. |
| Work distribution | A batch is split into contiguous chunks sized to amortise queue traffic. Results return in input order. |
| Thread reuse | The pool is reusable across batches. It does not create a thread per block. |
| Bounded CPU use | Requested workers are clamped to available parallelism. The default leaves one logical CPU free and uses at most four workers. |
| Page ownership | `CachedBlock` holds `Arc<ExecutablePage>`. `JitEngine::lease` gives a `JitPageLease` that keeps the mapping alive after invalidation. |
| Normal dispatch | `JitEngine::run` keeps a raw code pointer under its exclusive `&mut self` borrow; the hot path does not clone an `Arc` for every block. |
| Page publication | `ExecutablePage::new` writes words directly into the committed page. It no longer builds `to_bytes`, clones the word vector, collects another byte vector, and then copies into the page. |
| Metadata release | After page publication, decoded instructions, translated words and instruction boundaries are released. A cache hit does not retain boundary payloads it does not need. |
| Cache | Parallel batches store verified entries through the existing bounded cache after owner-thread validation. Cache identity and generated code are unchanged. |
| Error handling | Translation errors fail the whole batch before any page is published. Worker panic, timeout and shutdown return explicit `JitError::Worker` errors. |

## Scheduler

`TranslationPool::new(workers)` and `TranslationPool::with_config` create a fixed pool. A worker
waits on a condition variable, takes one chunk, translates every block in it, and sends one result
back. The queue lock is held only while adding or removing a chunk, never while translating.

The default worker count is `min(4, max(1, available_parallelism - 1))`. An explicit request is
clamped to `available_parallelism`, so a request cannot oversubscribe the host. A zero requested
worker count selects the default. Queue capacity counts **chunks**, not blocks; a zero capacity
selects `workers * 4` chunks. A chunk holds one or more blocks and amortises queue traffic.

The `TranslationPoolStats` counters report workers, batches, submitted blocks, completed blocks,
failed blocks and blocks cancelled from the queue on a timeout or pool drop. They are diagnostics,
not proof of CPU utilisation.

## Page leases and reclamation

A published page is RX and immutable. `ExecutablePage` has no safe method that writes it after
publication. `JitPageLease` holds an `Arc<ExecutablePage>` and is `Send + Sync` because the page is
immutable and the arena is released only after the last owner drops.

The reclamation rule is:

1. Invalidation or cache eviction removes the engine lookup entry first.
2. A thread that executes a page holds a lease for the whole call.
3. Removing the engine's `Arc` does not unmap the page while a lease exists.
4. The last `Arc` drop unmaps the page.
5. `JitEngine::run` is still single-owner. Its raw pointer is safe only because `&mut self` prevents
   concurrent invalidation during that call.

This is not a page-reuse pool. One host page is still reserved per compiled block. Page reuse needs
a quiescence protocol and is left for a later part.

## Correctness and safety tests

The Part 7 tests cover:

- Parallel output equality with sequential translation for every job.
- Reuse of the same workers across repeated batches.
- Concurrent batches on one pool.
- Translation error propagation without a deadlock.
- Pool creation and shutdown across repeated cycles.
- A batch of independent blocks with all-or-nothing publication on failure.
- Cache-bound rejection before any page publication.
- Source-change rejection after planning and before publication.
- Shared page publication for fresh words and persisted bytes.
- Duplicate addresses and already compiled blocks.
- Parallel batch publication and byte-for-byte page metadata.
- Cache entries produced by a parallel batch and restored by a second engine.
- Page leases after invalidation, including four concurrent calls.
- Repeated compile/invalidate cycles with no retained instruction metadata.
- 64 distinct compiled pages under one batch.
- Existing Part 4–6 execution, persistence, invalidation and cache tests.

Attempted checks on the host:

```sh
cargo test -p arcane-cpu --lib
cargo test --workspace
cargo clippy -p arcane-cpu --all-targets -- -D warnings
cargo fmt -p arcane-cpu --check
```

Current focused result: **260 passed, 0 failed, 12 ignored** (12 release-only probes).
ThreadSanitizer for Rust on this host was not available in the project toolchain. The stress tests
use bounded channels, barriers, joins and timeouts; they do not prove the absence of every race.

## Measurements

All numbers are release measurements on the development host. `sysctl` reports Apple M3, 8 logical
CPUs (4 performance and 4 efficiency), a 128-byte cache line and 16 KiB pages. The benchmark uses at
most four workers, so it leaves headroom for the host and the game. Translation blocks contain 64
`ADD` instructions and a `RET`; the parallel benchmark uses 1,024 independent blocks.

| Configuration | Blocks/second | Speedup vs direct sequential |
| --- | ---: | ---: |
| Direct sequential (median of 3) | 273,650 | 1.00× |
| Pool, 1 worker (median of 3) | 326,145 | 1.19× |
| Pool, 2 workers (median of 3) | 484,295 | 1.77× |
| Pool, 4 workers (median of 3) | 939,557 | 3.43× |

The one-worker pool adds queue and thread hand-off cost; its result ranged from below sequential to
about 1.2×. This is why the pool is opt-in for batches, not a replacement for the on-demand path.

Repeated runs showed large host variability. Across measured runs the four-worker result ranged from
about 1.1× to 3.4×; the table is a median of three runs from one measurement session, not a
guaranteed speedup. The useful conclusion is that parallel translation can help large independent
batches without oversubscribing the host. It does not prove a frame-time gain in a game.

Generated code and page memory:

- A 3-instruction hot block remains 61 words / 244 bytes, one 16 KiB RX page reservation.
- A 64-add block is 496 generated bytes.
- A 64-block batch reserves 1 MiB of virtual page space on a 16 KiB-page host.
- `metadata_bytes()` is zero after a parallel batch has published its pages; decoded instructions
  and boundaries are released.
- The normal non-cache publication path now has one code copy into the RX page instead of the old
  `to_bytes` allocation, word-vector clone, page byte-vector collect and final arena copy.
- A persistent-cache batch still needs one byte vector for the cache entry. No page memory is
  shared with the cache.

Execution throughput did not show a reliable improvement. The 3-instruction hot block measured
98–109 ns per `JitEngine::run` across runs after Part 7; the latest run was 99 ns. The Part 6 range
was about 98–105 ns. The page-lease overhead is kept off the normal run path; the difference is
within host noise. No execution-speed claim is made.

## Remaining bottlenecks and limits

1. **Planning is serial.** `Memory` has no `Send`/`Sync` bound, so guest decode stays on the owner
   thread. Parallelising planning needs a committed source snapshot or a thread-safe memory view.
2. **Page reuse is absent.** One page per block is still reserved. Reuse needs a quiescence and
   republish protocol; reusing an RX page while a lease exists is forbidden.
3. **No cross-thread engine mutation.** `JitEngine` is still single-owner. Page leases allow
   concurrent execution, but invalidation through one engine cannot run concurrently with its
   `&mut self` methods.
4. **Cache writes are serialised by the owner.** Translation itself does not hold a cache lock, but
   a batch stores entries one at a time. The cache already has a writer lock and index lock with
   readers not blocked by disk writes.
5. **No allocation or RSS counter in production.** `metadata_bytes`, page bytes and cache statistics
   are reported. Process RSS, heap high-water marks and allocation frequency were not measured.
6. **No sanitizer run.** ThreadSanitizer was not available for this toolchain. Stress tests and
   compile-time `Send`/`Sync` boundaries are the available evidence.
7. **No game benchmark and no FPS result.** The current JIT is not wired into a signed game process
   and no existing game benchmark exercises this backend. Frame-time consistency, 1% lows and
   average FPS are unmeasured.
8. **Apple silicon assumptions are bounded.** Worker count comes from
   `available_parallelism`; page size comes from the host arena. No fixed core count or M3-only
   instruction is assumed.

## Part 8 handoff

Part 7 stops at the library boundary. The next part can attach a shared engine service and a game
benchmark, but it must preserve these invariants:

- Invalidation removes lookup state before reclamation, and leases gate unmapping.
- Planning and source fingerprint validation stay on the thread that owns `Memory`.
- No engine, cache or page lock is held while generated code runs.
- Parallel publication remains all-or-nothing for source validation and page staging.
- Worker count remains bounded and configurable; do not assume more threads always help.
- Keep the interpreter fallback and the `OptimizationLevel::None` differential path.

Do not claim FPS or frame-time improvements until a reproducible game measurement exists.
