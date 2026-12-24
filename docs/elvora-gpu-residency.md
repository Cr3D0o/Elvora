# GPU working-set budget and idle resource cache

Date: 2026-12-21. Reference projects: **PengVIn**
(`rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b`, inspected at `bf8b867d61cf02a8379d2eae67941a0b53b10f5e`)
and **Tequila** (`https://github.com/recompdev/tequila`). This note records what Elvora took
from their low-VRAM methods and what Elvora did not take. It does not claim GTA VI playability,
a retail frame, or console memory budgets.

## What PengVIn does on a low-VRAM card

PengVIn is a Linux/RDNA GTA VI runtime; its low-memory path is wider than one allocator change:

- It derives a card budget from the Vulkan heap and reserves headroom (`host.rs`:
  `DEFAULT_VRAM_SLACK_SHARE = 32`; NVIDIA uses a 768 MiB–1 GiB clamp).
- Its stream pager keeps backing blocks in host RAM, binds a bounded window in VRAM, and
  reclaims idle VRAM blocks under pressure (`backing.rs`: `VRAM_IDLE` and `VRAM_BIND_PAUSE` are
  10 seconds; the cap is soft, so commits may go past it while hits and evictions are counted).
- Its kept-texture cache stores a texture either in card memory or spilled in host RAM; spilled
  textures do not charge the VRAM budget, and the cache evicts the oldest entry when full
  (`streamed_textures/kept.rs`).
- Released placed chunks are fenced before their card memory is reused (`stream_pager/vram.rs`).
- A custom patched RADV unified-memory path and title/profile hooks provide the larger virtual
  mappings and driver integration behind those pieces. They are Linux/RDNA-specific.

PengVIn is GPL-3.0-or-later. Tequila is GPL-3.0. No source code from either project was copied
into Elvora. Elvora implements an independent policy and cache based on the observed design.

## What Tequila does for 8 GB cards

Tequila's low-memory strategy is in `crates/larp-gpu/src/cardmem.rs` and the `cardmem/` modules.
The parts relevant to Elvora's residency layer are:

- **Card budget:** take the lower of the card budget and the user budget override, and classify
  budgets below 10 GiB as tight for smaller pools and limits.
- **Target and margin:** target = budget − max(budget / 32, 160 MiB), so an 8 GB card keeps a
  256 MiB margin rather than a 64 MiB one.
- **Reserve:** keep a free reserve of clamp(budget / 16, 256 MiB, 1 GiB) below the target, used
  to bound idle cache growth and recovery goals.
- **Five pressure tiers:** Calm below 70%, Steady at 70%, Warm at 80%, Critical at 88%, and Over
  at 100% of the budget. Lower tiers use a 4-point downward hysteresis; Over holds until use is
  back at or below the target.
- **Post-spill recovery:** after any sample goes over the budget, keep trimming tightly until use
  stays at or below `target − reserve` for 120 consecutive frames, with a 2,400-frame maximum.
  This prevents idle caches from refilling during repeated near-budget bounces.
- **Commit-refusal reclaim:** when an allocation fails with an out-of-memory or commit-limit
  error, reclaim layer caches once and retry the allocation exactly once. Re-entrant retries on
  the same thread are refused. Tequila exposes this as `LARP_COMMIT_GIVE_BACK` (default on).
- Tequila also runs a background trimmer and Windows/WDDM-specific spill guards. Those parts are
  listed under "What Elvora does not implement" below.

## What Elvora implements

The portable core lives in `arcane-platform::residency` and `arcane-xbox`:

| Piece | Behavior |
| --- | --- |
| Budget source | `MTLDevice.recommendedMaxWorkingSetSize`, read when the Metal backend is installed. A positive `ELVORA_ARCANE_GPU_BUDGET_MB` override is combined with the device budget using the lower non-zero value. Zero budget disables the policy. |
| Target and headroom | `ResidencyPolicy::from_budget` reserves 1/32 of the budget, with a 160 MiB floor capped at half the budget. Target (`soft_limit_bytes`) = budget − headroom. |
| Reserve | `clamp(budget / 16, 256 MiB, 1 GiB)`, capped at half the target for tiny budgets. Explicit `ResidencyPolicy::new` keeps a zero reserve so small unit-test policies keep their exact values. |
| Idle cache limit | `min(target / 8, 512 MiB)`, capped below the Critical entry. Idle cache room and fresh-allocation trim goals subtract the reserve and become zero in Critical, Over, and active recovery, so caching an entry cannot by itself push the next sample into Critical. |
| Pressure tiers | `Calm <70%`, `Steady >=70%`, `Warm >=80%`, `Critical >=88%`, `Over >=100%` of the budget. Use samples include live and cached bytes. Falling below a tier needs 4 points of headroom; `Over` holds until use is at or under the target. |
| Post-spill recovery | An issued origin frame token (`D3D12WaitFrameEventX` type 0 producing a token) over the budget enters recovery. It stays active until 120 consecutive origin-token samples are at or under `target − reserve`, or 2,400 such samples pass without another over-budget sample. Failed waits, timeouts without a token and later event kinds do not sample; allocation-side refreshes update the tier but do not advance the frame counter. |
| Soft cap | Live resource bytes may exceed the target; allocation is not refused only because of the cap. Each admission above the target increments `overflow_events` and records the peak overflow. |
| Exact-match reuse | `KeptCache<ResourceCacheKey, NativeResource>` keeps drained, unmapped Metal buffers and textures. The key is the full resource descriptor plus the full validated heap properties and Metal storage mode; it is stored once on the resource record and reused at release. A matching create reuses the native object. |
| Release gate | A resource is cached only after the existing final-release check passes (no command queue has pending submissions) and it has no guest mapping. Mapped resources and resources with pending queue work are never cached. |
| Pressure trim | Before a fresh allocation, the cache is trimmed LRU-first to `min(cache_limit, target − (live + incoming) − reserve)`. Policy shrink and device teardown also drop entries. Critical, Over, and active recovery drop the idle cache and refuse new idle entries. |
| Commit-refusal retry | Metal buffer and texture refusal (zero/short buffer, zero-width or invalid-format texture) returns `GpuError::OutOfMemory`. The D3D12 committed-resource path calls `State::retry_resource_allocation`: on `GpuError::OutOfMemory` it clears the idle cache once and retries the Metal allocation exactly once. A thread-local guard prevents nested reclaims. `ELVORA_ARCANE_COMMIT_GIVE_BACK=0`, `off`, `false`, or `no` disables the retry; unset keeps it on. Other Metal errors are not retried. |
| Idle expiry | Entries idle for 10 seconds (`IDLE_TIMEOUT`, matching PengVIn's `VRAM_IDLE`) are dropped on the next resource operation. |
| System memory pressure | On macOS, a libdispatch memory-pressure monitor (`DISPATCH_SOURCE_TYPE_MEMORYPRESSURE`, subscribed to `NORMAL`/`WARN`/`CRITICAL`) clears every cached idle resource when the system reports pressure and pauses idle-resource caching while pressure is active; a `NORMAL` event resumes caching. On a pressure event it also trims the Metal hot shader cache through a weak backend reference. It runs on a private serial queue, shares only the locked idle cache (entries and pressure totals) with the D3D12 state, and never takes the GDK lock. Live resources, the soft budget and the LRU policy are unchanged. Trims are counted separately as `pressure_trims` and `pressure_trimmed_bytes`, not as LRU `evictions`. The monitor starts when Metal is installed and stops when the D3D12 state is dropped. If it cannot start, `Status.last_pressure_error` and the H GFX line report the error. |
| Accounting | `ResidencyStats` reports budget, headroom, soft/target and cache limits, reserve, pressure tier, recovery flag, live and peak live bytes, cached resources/bytes, reuse hits, evictions, evicted bytes, overflow counters, pressure trims/trimmed bytes, and commit refusal/recovery/reclaimed counters. `Status.residency` carries it; `xbox-start` prints it on the H GFX line. |

A `WARN` or `CRITICAL` system memory-pressure event drops all entries cached at that moment,
marks pressure active and trims the hot shader cache. While pressure stays active,
`keep_resource` releases a resource instead of adding it to the idle cache, so cache occupancy
cannot grow back under sustained pressure. The first `NORMAL` event clears the active flag and
allows caching again. Resources released while caching is paused are not counted as LRU evictions
or pressure trims.

Reusing an allocation does not preserve old contents. D3D12 defines a newly created committed
resource as having undefined contents, so an application must initialize it again; the cache
relies on that contract.

The implementation keeps the existing `live_native_bytes` meaning: live guest-referenced Metal
resource bytes. Cached bytes are tracked separately and are never included in `live_native_bytes`.
`ResidencyManager` is the single owner of live-byte accounting; `Status.live_native_bytes` and
cache-room decisions both read from it. Idle-cache and pressure-trim totals live in the locked
idle cache; `State::status` snapshots all four under one lock and passes them to
`ResidencyManager::stats`, then adds the commit-retry counters. Commit reclaim clears the idle
cache and counts the removed entries as evictions plus `commit_reclaimed_bytes`.

## What Elvora does not implement

- **No VRAM/host spill for live resources.** Apple silicon has one unified CPU/GPU memory pool.
  Moving an idle resource to host RAM does not reduce physical memory use, so this change does
  not claim PengVIn's or Tequila's VRAM spill savings on a Mac.
- **No streamed-texture pager or live spill/restore.** Elvora has no guest command-list lowering
  or copy path to save and restore texture contents. A resource is either live or idle in the
  cache; a live resource is never moved or evicted.
- **No first-load headroom.** Tequila keeps an extra 512 MiB below the target on cards under
  16 GiB for 1,800 frames after use first nears the target (its `FirstLoad` window). Elvora does
  not reserve that extra window; its idle-cache room stays bounded by the reserve and the
  Critical entry, and live allocations remain governed by the soft cap.
- **No background 250 ms trim thread.** Elvora samples on D3D12 resource operations and issued
  origin frame tokens, not on a timer thread.
- **No WDDM spill guard or Windows pool policies.** Tequila's sustained/burst system-budget
  spill detector for 7–17 GiB dedicated cards, streaming-band thinning, RT slab limits under
  10 GiB, pipeline cold sweep and DLSS/FG idle buffers have no Elvora counterpart yet.
- **No RADV unified-memory patch, title hooks, or console `MakeResident`/`Evict` policy.**
  D3D12.X command-list execution and swap chains remain unimplemented. The budget covers D3D12.X
  committed resources only; renderer, presenter and pipeline allocations in `MetalBackend` are
  outside this budget.
- **No retail title result.** The policy is exercised by unit tests and Metal integration tests
  with synthetic sizes and explicit policies, not by a retail presentation frame.
- **Separate custom page manager.** [`elvora-custom-runtime.md`](elvora-custom-runtime.md)
  describes the 64 KiB GPU page manager added alongside this policy. Its eviction is logical
  residency accounting with host backing retained, so it likewise does not claim VRAM savings or
  guest `XMemMapPhysicalPages` aliasing on unified memory.

## Verification

Focused checks after the change:

- `cargo test --manifest-path elvora-launcher/rust/Cargo.toml -p arcane-platform`
- `cargo test --manifest-path elvora-launcher/rust/Cargo.toml -p arcane-xbox d3d12::tests`
- `cargo test --manifest-path elvora-launcher/rust/Cargo.toml -p arcane-xbox gdk::tests::d3d12_resource_cache_reuses_allocations_and_respects_soft_budget`
- `cargo clippy --manifest-path elvora-launcher/rust/Cargo.toml -p arcane-platform -p arcane-xbox -p arcane --all-targets -- -D warnings`
- `cargo build --manifest-path elvora-launcher/rust/Cargo.toml --release -p arcane`

The changed Rust files were formatted with `rustfmt --edition 2021`. Workspace-wide
`cargo fmt --all -- --check` passes.

Tests cover the Tequila arithmetic (an 8 GiB budget gives a 256 MiB margin, 7,936 MiB target,
512 MiB reserve and 512 MiB cache limit; a 10 GiB budget gives 320 MiB headroom and 640 MiB
reserve), five-tier thresholds and 4-point downward hysteresis, Over holding until the target,
reserve- and Critical-capped cache room, Critical/Over zero-cache behavior, 120-calm-frame and
2,400-frame recovery limits with a restart on another spill, commit-retry
success/failure/disabled/non-OOM paths, re-entry blocking, lower-of budget-override resolution,
LRU cache order, exact-key reuse, oversized refusal, trim/clear and idle expiry accounting,
manager overflow/cache-room calculations, MSAA texture estimates, cache-key coverage, and
pressure mask mapping. The macOS platform tests cover memory-pressure mask mapping, handler
delivery through the test hook, and starting and stopping a real dispatch source. A focused
Metal integration test drives the D3D12.X guest ABI to check budget wiring, buffer and texture
exact-match reuse by GPU address, LRU eviction with an explicit policy, soft-limit overflow
success, mapped-resource exclusion, device-teardown cache clearing, and the pending-queue
`E_FAIL` gate leaving the cache unchanged. State tests check that only an issued origin token
samples recovery, that a populated idle cache is cleared and counted on commit retry, and that
commit counters reach `Status`. A real OS memory-pressure event and a forced Metal
out-of-memory allocation were not exercised. A full GTA VI run was not performed for this
change.
