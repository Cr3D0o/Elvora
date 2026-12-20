# Elvora memory architecture review

> **Update (2026-12-19):** the Metal resource layer and D3D12.X device path now exist and use a
> soft GPU working-set budget with a bounded idle-resource cache. See
> [`elvora-gpu-residency.md`](elvora-gpu-residency.md). Statements below about "no Metal device",
> "no Metal resource layer" and "no GPU memory accounting" describe the 2026-12-01 review and are
> retained as history; the guest-memory (`GuestSpace`/GDK heap) decisions remain current.

Date: 2026-12-01. Scope: the launcher's Rust engine (`elvora-launcher/rust/engine`) and the Xbox runtime path. This review
answers whether Elvora needs a new central memory manager. It does **not** claim a retail game
boots. The retail Xbox image is present and was exercised read-only through CRT startup; no Metal
device exists, and execution stops in the CRT initialization wait.

## Decision

**Outcome A — retain the existing architecture and fix its specific weaknesses.** A complete
replacement is not justified by the code or by a measurable workload. The guest memory model is
already centralised in `arcane-mem`; the concrete defects were an allocator that could not reuse
freed GDK blocks, non-transactional space bookkeeping, and missing diagnostics. Those are fixed
here without introducing a second memory model.

## Evidence: how memory actually flows

| Layer | Current mechanism | Evidence |
| --- | --- | --- |
| Host reservation | `GuestArena` owns one `mmap(PROT_NONE)` reservation and drops it with `munmap` | `crates/arcane-mem/src/lib.rs` |
| Commit/protection | page-aligned `mprotect`; committed ranges are tracked, checked on every safe read/write | `GuestArena::commit_protected`, `covers`, `decommit` |
| Guest address space | `GuestSpace` stores guest base, regions and free runs; 4 KiB guest pages coalesce into 16 KiB host pages | `crates/arcane-mem/src/space.rs` |
| Address translation | guest address → arena offset by subtracting the reservation base; the CPU keeps guest addresses and translates per access | `GuestSpace::translate`, `ThreadMemory` |
| Loader | image sections, import stub page, TLS template/index, GDK heap and stacks are all allocated from the same `GuestSpace` | `crates/arcane-xbox/src/loader.rs` |
| CPU | every guest read/write/fetch goes through `Memory`; Xbox uses `GuestSpace`, PS5 ELF uses `LoadedImage::arena` | `crates/arcane-cpu/src/lib.rs`, `arcane-loader` |
| Threads | each guest thread has a real host thread, its own stack and `hlt` sentinel in the shared space; `SharedSpace` serialises access | `crates/arcane-xbox/src/dispatch.rs`, `threads.rs` |
| GDK heap | 64 KiB-aligned range inside the guest space; now a coalescing first-fit free list, zero-filled on allocation | `crates/arcane-xbox/src/gdk.rs` |
| GPU | no Metal device or resource allocator; `SoftwareGpu` owns a host `Vec<u8>` framebuffer behind the `GpuBackend` trait | `crates/arcane-platform/src/gpu.rs` |
| PS5 path | separate `GuestArena` + loader-owned protections, not yet using `GuestSpace` | `crates/arcane-loader/src/lib.rs` |
| Legacy Xbox map probe | separate `GuestArena` mapper used by `xbox-map`, not the loaded runtime path | `crates/arcane-xbox/src/mapper.rs` |

### Strengths

1. Guest addresses are stable for the lifetime of a load. There is no relocation of live guest
   memory, so CPU, TLS, imports and guest threads all use the same addresses.
2. Bounds and protections are centralised at the `Memory` boundary instead of being reimplemented
   by each subsystem. Bad guest pointers become explicit errors.
3. The loader reserves the GDK heap inside the same space; `XMemVirtualAlloc` returns a real guest
   pointer, and the recent thread work proved a child thread can write through it.
4. `GuestArena` uses RAII for the host reservation, and thread stacks/sentinels are released when
   the thread stops. There is no host-memory ownership leak in the normal path.
5. The host-page protection union records W^X conflicts instead of silently mapping `RWX`.

### Weaknesses found (and disposition)

| Severity | Finding | Disposition |
| --- | --- | --- |
| High | GDK heap was bump-only. `XMemVirtualFree` marked a block freed but never reused it, so a title that alloc/free cycles eventually got `OutOfMemory` while `free` reported space. `largest_free` was just `total - bump`, not the largest contiguous hole. | Fixed: coalescing first-fit free list, fixed-address reuse, coherent `HeapStats`, zeroing, peak/request/failure/fragment counters. |
| High | `GuestSpace::map` pushed a region and consumed free runs before the host accepted the mapping. A failed `mprotect`/byte install could leave bookkeeping and host protections inconsistent. | Fixed for validation/bookkeeping failures: mapping and free runs roll back, and neighbours are restored best-effort. A host that also fails the restoring `mprotect` cannot be made atomic. |
| Medium | `GuestSpace::protect` changed earlier full regions before discovering a later partial overlap, then returned an error. | Fixed: validate every overlap first, mutate only after validation, restore old protections if the host call fails. |
| Medium | No allocator diagnostics: no free fragment count, largest hole, fragmentation estimate, peak GDK usage or failure count. | Fixed: `GuestSpace::diagnostics` and extended `HeapStats`; `xbox-load` prints a memory summary. |
| Medium | The GDK heap was allocated at 4 KiB alignment, so returned pointers were not necessarily 64 KiB-aligned even though allocations were 64 KiB-granular. | Fixed: loader reserves the heap at `ALLOCATION_GRANULARITY`; test asserts the base. |
| Medium | `Gdk::new` rounded a short heap up to one 64 KiB granularity, advertising memory that may not be mapped. | Fixed: round down; a too-short heap reports zero usable bytes and allocation fails with `OutOfMemory`. |
| Low | The PS5 ELF loader and legacy Xbox mapper still own separate `GuestArena` instances rather than `GuestSpace`. | Accepted for now: they are not the Xbox runtime path and there is no game workload to validate a migration. This is the next incremental refactor if the PS5 path needs threads/allocation. |
| Low | Every guest access takes the one `SharedSpace` mutex. This is a contention point for many guest threads. | Not changed: correctness first; no workload demonstrates a bottleneck. A sharded/per-region lock needs measurement and a much larger change. |
| Low | No host memory-pressure monitor, title budget, GPU memory accounting or compression/swap strategy. | Partly addressed: on macOS, system memory-pressure `WARN`/`CRITICAL` events clear cached idle Metal resources through a libdispatch monitor. Live resources, general host allocations, a title budget and compression/swap remain outside that trim; no retail title was used to calibrate a budget. |

## Platform facts that constrain the design

- Microsoft's GDK documentation describes `XMemVirtualAlloc` as the GDK replacement for
  `VirtualAlloc` with `MEM_RESERVE`/`MEM_COMMIT` behaviour and an additional `XMemFlags` field.
  Public Xbox material also documents 64 KiB/2 MiB page concepts and physical-page mapping; newer
  consoles use a unified CPU/GPU virtual address model, while Xbox One's ESRAM is a different
  generation. Elvora therefore keeps guest virtual addresses stable and does not assume every Xbox
  generation has identical memory.
- Apple silicon has a unified CPU/GPU memory pool, but Metal `.shared` storage still requires
  explicit CPU/GPU synchronization; unified memory removes a copy, not the ordering rule. There is
  no Metal resource allocated by the engine yet, so adding a unified CPU/GPU allocator now would be
  an unexercised abstraction.
- A 4 KiB guest protection granule cannot always be represented independently on a 16 KiB host
  page. The existing union/conflict rule is the correct conservative response. The interpreter
  now checks guest execute permission on every decoded instruction byte, so a data/heap/stack
  region cannot be executed and an instruction cannot run off the end of an RX section. A code
  region on a host page kept writable for a data neighbour can still be interpreted through
  `Memory::fetch`, while host/JIT execution stays reported unavailable.

Sources: [Microsoft GDK memory manager](https://docs.xbox.com/build/console-features/memory/system-memory-working),
[XMemMapPhysicalPages](https://docs.xbox.com/reference/system/xmem/functions/xmemmapphysicalpages),
[Apple Metal storage modes](https://developer.apple.com/documentation/metal/choosing-a-resource-storage-mode-for-apple-gpus),
[Apple shared storage synchronization](https://developer.apple.com/documentation/metal/mtlstoragemode/shared).

## Options and scores

Scores are for the current codebase and evidence available in this workspace, not a claim about a
retail workload. They are deliberately below 9.5 where the GPU/runtime gaps remain.

| Category | 1. Keep + targeted fixes | 2. Incremental refactor | 3. New unified manager |
| --- | ---: | ---: | ---: |
| Correctness | 8.5 | 8.5 | 7.5 |
| Performance | 7.5 | 8.0 | 7.0 |
| Memory efficiency | 8.5 | 8.5 | 8.0 |
| Compatibility | 7.5 | 7.5 | 7.5 |
| Stability | 8.5 | 8.0 | 6.5 |
| Architecture | 8.5 | 8.5 | 8.0 |
| Integration | 9.0 | 8.0 | 5.5 |
| **Overall** | **8.3** | **8.1** | **7.1** |

- **Option 1 (chosen).** Small, reviewable changes to the existing central model; preserves every
  guest address and the current loader/CPU/thread contracts. Directly fixes the observable
  allocator and rollback defects.
- **Option 2 (next, only when justified).** Migrate the PS5 `GuestArena` path and the legacy
  `xbox-map` mapper onto `GuestSpace`, then consider sharded locking. This is useful architectural
  cleanup but does not improve Xbox compatibility today and would touch two mature paths without a
  workload to measure.
- **Option 3 (rejected).** A second manager would duplicate `GuestSpace`, require a migration of
  the loader/CPU/thread contracts, and still have no GPU resources to manage. It adds risk and code
  without evidence of a benefit.

## Independent review result

The adversarial reviewer re-audited the final code and scored the implementation Correctness 6.0,
Performance 6.0, Memory efficiency 7.0, Compatibility 6.0, Stability 6.5, Architecture 6.5 and
Integration 6.5. It confirmed that retain-and-improve remains justified, but the 8.3 in the table
above is a comparative option score, not a measured implementation rating; the 9.5 target is not
claimed. The score is capped by the absence of a retail workload, a Metal resource layer, and fault
injection for host `mprotect` failures. The reviewer found no new correctness regression after the
instruction-fetch and legacy-mapper fixes.

## Verification

- `cargo test --workspace` (146 tests) and
  `cargo clippy --workspace --all-targets -- -D warnings` pass; `arcane selftest` runs the PS5
  fixture to `rax=42`.
- New tests cover: 64 KiB-aligned heap reservation; free-block reuse; zeroing on reuse; free-run
  coalescing; fixed-address allocation and conflict rejection; peak/request/failure/fragment stats;
  transactional protection rollback; guest fetch permission for every instruction byte, including
  a cross-page instruction; legacy mapped-image fetch and relaxed-host-page behavior; allocator
  diagnostics; `OutOfMemory` for an exhausted heap.
- The thread test exercises a guest allocation store, a real host thread and a join; the earlier
  `GuestArena::decommit` regression test guards shared host pages.
- No Metal device or profiler is available, and the title does not reach a frame, so no frame-time,
  GPU-bandwidth or loading-time benchmark is claimed. The allocator evidence is functional, not a
  fabricated performance number.

## Remaining gates

1. Add a Metal resource layer only when a device exists: `.private` for GPU-only textures,
   `.shared` for CPU-written buffers, explicit synchronization and budget/pressure reporting.
2. Build the next instruction/startup trace against a real title and collect actual allocation
   sizes and lifetimes; use that to decide whether pools or a sharded space lock are worth it.
3. If the PS5 path gains threads or guest allocation, migrate its `GuestArena` use to
   `GuestSpace` behind tests rather than keeping two address models.
4. Add physical-page/XMem flag semantics and a guest-visible memory budget only against the exact
   target GDK contract; do not infer them from another Xbox generation.
5. Add host-failure injection for `GuestSpace::map`/`protect`/`unmap` and drive a synthetic image
   through `xbox-load --execute`/`xbox-map --execute`; the current rollback tests cover validation
   failures, not a host that rejects the restoring `mprotect`, and the CLI gates are inspected but
   not exercised end-to-end.
