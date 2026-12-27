# External GPU memory spill on the Samsung T7

Date: 2026-12-27. Status: first implementation (Elvora 0.15.0-rc.1), tested inside Elvora on an
Apple M3 with 8 GB unified memory and a Samsung T7 Shield at `/Volumes/T7 Shield`.

This note records the research, the architecture, the integration, the measured results and the
limits. It does not claim playable frames or a speedup for any title.

## 1. What the research found

### Apple silicon memory and Metal

- Apple silicon has one unified memory pool shared by the CPU and the GPU. There is no separate
  VRAM. A GPU resource in `MTLStorageModeShared` is visible to both the CPU and the GPU; a resource
  in `MTLStorageModePrivate` lives in the same physical memory but only the GPU can address it, so
  reading it back to the CPU needs a blit copy into a shared staging buffer
  (`copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:` and the texture equivalents).
- `MTLHeap` and resource aliasing let several resources share one allocation; `MTLResidencySet`
  (macOS 15+) lets an app mark which allocations are resident, and Metal may then page the rest.
  Both work on unified memory only. Neither can put a resource in a file.
- Sparse textures (`MTLTextureDescriptor.sparseInfo` / `MTLBuffer` sparse heaps) need macOS 13+
  and device support; the pages still live in unified memory. They help memory-mapped textures, not
  disk spill of arbitrary resources.
- Metal has no API that makes an ordinary file or external volume usable as GPU memory. A file on
  the T7 is reachable only through the CPU: GPU readback through a blit into a shared staging
  buffer, CPU write to the file, and the reverse on restore.
- Metal command queues are thread-safe, so the readback and upload blits can run on the spill
  worker's own queue without touching the title's command buffers. They must not race with GPU
  work on the same resource; a resource is only eligible after it has been drained (no queued
  command buffer can name it) and it is not mapped.

### Elvora's existing GPU resource management

- `arcane-platform::residency` (`ResidencyPolicy`, `ResidencyManager`, `KeptCache`) budgets the GPU
  working set from `MTLDevice.recommendedMaxWorkingSetSize`, keeps a reserve and an LRU cache of
  drained, unmapped Metal objects for exact-match reuse. `KeptCache` only counts bytes; it drops
  native objects when the cache is trimmed.
- `arcane-xbox/src/d3d12.rs` (`State`, `IdleCache`, `ResourceRecord`, `NativeResource`) owns real
  Metal buffers and textures for the Xbox/D3D12.X runtime. Released committed resources go through
  `keep_resource` into `IdleCache.entries`; allocations call `take_cached_resource(key)` first and
  fall back to `MetalBackend::allocate_buffer` / `allocate_texture`. Every cache key is the full
  descriptor, heap properties and storage mode, and D3D12 leaves a newly created resource's
  contents undefined, so reusing a native object of the same key is safe and restored contents are
  legal.
- `arcane-platform::metal_backend` owns the one `MTLDevice`, real `MTLBuffer`/`MTLTexture`
  wrappers, a command queue, blit submissions and shader compile. `MetalBuffer::contents()` exposes
  only shared buffers; private buffers had no readback path before this work.
- `elvora-astrix` (ASTRIX Vision) has its own Rust Metal engine and command queue; it does not go
  through the D3D12 `IdleCache`.
- The Wine/D3DMetal title `victory.exe` used by VORTEX runs in a separate process. Elvora cannot
  see or evict its Metal resources; only Elvora's own Metal objects can be spilled.

### External volume facts measured on the T7

- The T7 Shield is mounted at `/Volumes/T7 Shield` with 1.8 TB capacity and about 1.5 TB free at
  test time. The PS5 folder `/Volumes/T7 Shield/PS5` is writable, and `elvora_gpu_spill.bin` is
  created there directly.
- The drive is USB-C attached; it can be unplugged at any time, and APFS/exFAT writes can fail
  with an I/O error. All store calls therefore treat I/O errors as "volume gone", stop spilling
  and leave resident resources untouched.
- Measured throughput in the Elvora benchmark (4 x 16 MiB private buffers): about 207 MiB/s write
  and 287 MiB/s read including the Metal upload/readback; a 64 MiB workload is 309 ms to spill and
  223 ms to restore. Unified-memory upload plus readback of the same buffers is 31 ms
  (2038 MiB/s). Spilling is therefore for idle resources, never for hot ones.

## 2. Architecture implemented

```text
GPU resource (Metal buffer/texture owned by Elvora)
  -> resource tracking        SpillManager::register / touch / pin / release
  -> memory pressure          host_statistics64 free+inactive+speculative, pressure level
  -> eviction decision        SpillConfig::eviction_need + choose_victims (LRU/adaptive score)
  -> GPU synchronisation      resource is drained and unmapped (IdleCache release gate)
  -> GPU resource readback    Metal blit into a shared staging buffer (MetalBackend::read_buffer_bytes)
  -> CPU staging buffer
  -> asynchronous SSD write   spill worker thread, positional write, CRC32C, index fsync
  -> T7 backing store         /Volumes/T7 Shield/PS5/elvora_gpu_spill.bin
```

Restoration is the reverse: worker reads the extent and checks its CRC32C, the caller uploads the
bytes through a shared staging buffer with a Metal blit into a new private resource
(`MetalBackend::allocate_buffer_with_bytes` or `allocate_texture` + `upload_rgba8`), and the data
is validated against the caller's original.

### Backing store (`elvora_gpu_spill.bin`)

- First 1 MiB: two index slots (A at 0, B at 512 KiB). A slot holds a 64-byte header, up to 4000
  resource records (64 bytes each) and up to 2000 free extents (16 bytes each), protected by a
  CRC32C. Data extents start at offset 1 MiB, 4 KiB aligned.
- Every save writes the next generation into the slot that is not current and calls `fsync`
  before it becomes current. A crash or a torn write leaves the previous slot valid; opening the
  file picks the valid slot with the highest generation.
- The file is opened with `create(true).truncate(false)`: an existing file is never cut back or
  truncated. Removing a resource only returns its extent to the free list. The store limit is
  `ELVORA_GPU_SPILL_MAX_GB` (32 GiB by default); the file grows only as extents are written.
- Each entry records a resource id (hash of the cache key), a version, kind, importance, length,
  offset, last access, access count and the CRC32C of its data. On read a mismatch drops that
  entry, counts an integrity failure and reports an error. An entry pointing past the file end is
  dropped as invalid.
- Elvora only creates, reads and writes `elvora_gpu_spill.bin` and a temporary
  `.elvora_spill_probe` for the writability check in the PS5 folder. Game data is never touched.

### Manager (`arcane-platform::spill`)

- `SpillManager` tracks managed resources (resident, evicted, dropped), pins, importance and use
  history. One worker thread (`gpu-spill-io`) owns every file write and read; callers never block
  a render thread on the disk.
- Eviction score: older, larger, lower-importance and less frequently reused resources score
  higher. Never chosen: pinned resources, `IMPORTANCE_CRITICAL` resources, resources used within
  the last 2 s, resources reused at 0.25 times per second or more, and resources restored within
  the last 20 s (thrash guard).
- Thresholds come from the device: budget = `min(recommendedMaxWorkingSetSize, physical RAM)`,
  headroom = `max(budget / 32, 160 MiB)`, reserve = `clamp(RAM / 16, 512 MiB, 2 GiB)`, spill target
  = budget - headroom - reserve. On the 8 GB M3: budget 5461 MiB, reserve 512 MiB, spill target
  4778.6 MiB. Pressure (available RAM at or below 20% / 10%) raises the needed eviction amount.
- Prefetch: `prefetch(id)` reads an evicted extent into a bounded in-memory buffer (256 MiB
  default) so the next restore is a memory hit. Prefetch hits are counted separately. Cache hit
  rate = (disk restores + prefetch hits) / (those + lookups that found nothing stored).
- Fallback: `can_spill()` checks the T7 folder before any eviction is planned. When the T7 is
  missing or read-only, eviction is refused and resources stay in unified memory; a job that
  hits an I/O error marks the store unavailable and the manager reopens it when the folder
  returns. A full store refuses the new extent without touching existing entries.
- Crash recovery: on the next start the manager loads the valid index and lists its entries as
  evicted, so an entry spilled before a crash or restart can still be restored.

### Metal and ARCANE integration

- `MetalBackend::read_buffer_bytes` and `MetalBackend::allocate_buffer_with_bytes` add the GPU
  readback and upload paths (direct copy for shared buffers, blit plus shared staging buffer for
  private buffers).
- `d3d12.rs`: `record_evictions` (LRU trim, idle expiry, pressure-driven cache drop, policy shrink)
  offers evicted idle buffers of 1 MiB to 1 GiB to the spill store before dropping them, with at
  most 512 MiB of readback per call. `keep_resource` under active pressure does the same. On a
  `take_cached_resource` miss, an evicted buffer with the same cache key is restored from the T7,
  uploaded to a new private Metal buffer and reused. Textures and resources in flight, mapped, or
  not drained through the cache are never touched; critical resources stay resident.
- The spill switch is `ELVORA_GPU_SPILL` (on by default; `0` turns it off). `ELVORA_GPU_SPILL_DIR`
  overrides the T7 folder, `ELVORA_GPU_SPILL_MAX_GB` the store limit, `ELVORA_GPU_SPILL_STATUS`
  the status file.

### Compatibility and conflicts

- M3 / macOS: everything uses public Metal APIs on the existing `MTLDevice`; no private frameworks
  and no D3DMetal hooks. Thresholds use Metal's reported working-set recommendation.
- ARCANE D3D12: eviction only takes resources the existing `IdleCache` already decided to drop, so
  policy counters and guest-visible behaviour are unchanged. The 25 existing D3D12 residency/cache
  tests pass with `ELVORA_GPU_SPILL=0`.
- ARCANE GTA VI (Xbox) and PS5 paths, shaders, caches, saves: no file other than the spill store
  and its probe is written. The engine only spills buffers that reach the idle cache; textures,
  shader caches and game data are out of scope. The D3D12 hook has not yet been measured on a
  title run; only the Metal self-test and benchmark below are measured end to end.
- ASTRIX Vision: a separate Rust Metal engine with its own resources; it is unaffected. Resources
  it owns are not registered with the spill manager.
- Wine/D3DMetal (`victory.exe` for GTA VI under VORTEX): a separate process. Its Metal resources
  are not reachable from Elvora, so this system does not reduce `victory.exe` memory or swap.

## 3. Monitoring and CLI

- Dashboard: Settings -> Engine -> "GPU Memory" (`Sources/Elvora/GPUMemoryPanel.swift`). It polls
  `elvora-backend gpu-spill {"action":"status"}` every 2 s and shows four separate groups:
  physical unified memory (total, available, used, pressure), active Metal resources (active bytes
  and resources, managed capacity, reserve), evicted on the T7 (bytes, resources, store path, T7
  connected/writable, store used/max, volume free, fallback note when the T7 is missing), and
  performance (read/write throughput, last/average restore latency, evictions, restores, cache hit
  rate, failures, integrity failures). No combined "VRAM" figure is shown. A "Run self-test" button
  runs the real self-test and lists its checks. "Active Metal resources" counts the resources the
  spill layer tracks: buffers that passed through the D3D12 idle cache and spill hook, or resources
  of the self-test. Live Metal allocations that never reach the spill hook are not counted.
- CLI: `elvora gpu-memory [status]`, `elvora gpu-memory self-test`, `elvora gpu-memory benchmark`
  (add `--json` where the CLI supports it). The backend command is
  `elvora-backend gpu-spill` with stdin `{"action":"status"|"self-test"|"benchmark"}`.
- A live engine session writes its snapshot to
  `~/Library/Application Support/Elvora/gpu-spill-status.json` when the spill manager starts and
  after each spill/restore. `status` shows it while that process is alive and the file is under
  10 minutes old (there is no separate heartbeat thread). Otherwise `status` reads unified memory from the
  kernel, probes the T7 and reads the store index without writing anything.

## 4. Tests and measurements (this Mac, Apple M3, 8 GB, T7 Shield)

### Unit tests (`cargo test --release -p arcane-platform --lib spill::`): 8 passed

CRC32C vector; store round trip and crash recovery without shutdown; torn index slot falls back to
the older slot and a corrupted extent is detected and dropped; full store refuses without
truncating; manager spill/restore/prefetch/metrics; fallback when the T7 folder is missing and
reconnect when it returns; eviction policy protects hot, pinned, critical, recent and restored
resources; thresholds scale with device facts.

### In-Elvora self-test (`elvora gpu-memory self-test`, real Metal + real T7): passed

- 5 real Metal resources: private buffers of 2, 4, 8 and 16 MiB and a 512x512 RGBA8 shared
  texture (31 MiB total).
- Checks all "ok": M3 with unified memory; T7 folder connected and writable; Metal readback matches
  all 5 sources; each resource written to the store; manager evicted bytes equal 32,505,856; store
  index valid with 5 entries; every restored resource uploaded to Metal and byte-for-byte equal;
  restored extents released (store 0 bytes used); no integrity or restore failures.
- Measured: write 149.1 MiB/s, read 227.9 MiB/s; restore 8.6 to 57.1 ms per resource (read + CRC +
  Metal upload + verify). `elvora_gpu_spill.bin` is 32 MiB on the T7 after the test.

### In-Elvora benchmark (`elvora gpu-memory benchmark`): verified

| Workload (4 x 16 MiB private buffers, 64 MiB) | Time | Rate |
| --- | --- | --- |
| No spill: unified-memory upload + readback | 31.4 ms | 2038 MiB/s |
| With spill: upload + readback + T7 write | 309.0 ms | 207.1 MiB/s |
| With spill: T7 read + upload + readback + verify | 223.1 ms | 286.8 MiB/s |

Both runs verified every byte. The spill path is roughly an order of magnitude slower than
unified memory; it pays only when a resource would otherwise push the working set past the target
or when the alternative is a failing allocation.

### Testing time and not yet tested

- Planned as about 1 day of implementation and half a day of testing inside the repo. Done in one
  session: core store/manager/policy with unit tests, Metal bridge, self-test, benchmark, D3D12
  hook, dashboard, CLI and this note.
- Not yet tested: a full ARCANE Xbox title run with the D3D12 spill hook active (no measurement of
  eviction/restore counts or frame time in a title); T7 unplug during an active engine run (the
  folder-missing/reconnect path is covered by unit tests); disk-full on a real full T7 (covered by
  the store limit test); concurrent ASTRIX Vision workload; recovery across a real engine restart
  (store-level recovery is covered by tests).

## 5. Known gaps and roadmap

1. Done (0.15.0-rc.1): store, manager, policy, Metal readback/upload, D3D12 idle-buffer spill and
   restore, self-test, benchmark, dashboard, CLI, docs.
2. The spill manager is currently driven by the existing D3D12 idle-cache eviction points
   (`record_evictions`, `keep_resource` under pressure), not by its own pressure-sampling loop:
   `plan_evictions`, `pin`/`unpin`, `set_importance` and `prefetch` exist and are unit-tested but
   the engine does not call them yet. Live, mapped and in-flight resources are never considered.
3. The spill worker performs all file writes and reads, but the manager's state lock is held
   during the worker's store call, so a status query or registration can wait behind one T7
   operation. Eviction readback (Metal blit and wait, at most 512 MiB per call) and restore (wait
   for the worker read, then Metal upload) run on the thread that called the D3D12 cache function.
   This is not yet measured in a title run and is the first thing to move off the caller thread.
4. Texture spill is implemented and tested only for shared RGBA8 textures through the self-test;
   the D3D12 hook spills buffers only. Compression is not implemented.
5. Next: run the D3D12 hook on a real title, add counters to run logs, move the store into the
   worker, drive eviction from the pressure loop with prefetch hints, then decide on texture spill.
6. Next: measure ASTRIX Vision concurrency and tune the prefetch window from real access patterns.
