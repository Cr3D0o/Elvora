# GPU working-set budget and idle resource cache

Date: 2026-12-19. Reference project: **PengVIn**
(`rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b`, inspected at `bf8b867d61cf02a8379d2eae67941a0b53b10f5e`).
This note records what Elvora took from PengVIn's low-VRAM method and what Elvora did not take.
It does not claim GTA VI playability, a 10 GB-card run, or console memory budgets.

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

PengVIn is GPL-3.0-or-later. No PengVIn source code was copied into Elvora. Elvora implements an
independent policy and cache based on the observed design.

## What Elvora implements

The portable core lives in `arcane-platform::residency` and `arcane-xbox`:

| Piece | Behavior |
| --- | --- |
| Budget source | `MTLDevice.recommendedMaxWorkingSetSize`, read when the Metal backend is installed. `ELVORA_ARCANE_GPU_BUDGET_MB` with a positive integer overrides it for development or a simulated low-memory device. |
| Headroom | `ResidencyPolicy::from_budget` reserves 1/32 of the budget, with a 64 MiB floor capped at half the budget. Soft limit = budget − headroom. Zero budget disables the policy. |
| Idle cache limit | `min(soft_limit / 8, 512 MiB)`. |
| Soft cap | Live resource bytes may exceed the soft limit; allocation is not refused only because of the cap. Each admission above the limit increments `overflow_events` and records the peak overflow. |
| Exact-match reuse | `KeptCache<ResourceCacheKey, NativeResource>` keeps drained, unmapped Metal buffers and textures. The key is the full resource descriptor plus the full validated heap properties and Metal storage mode; it is stored once on the resource record and reused at release. A matching create reuses the native object. |
| Release gate | A resource is cached only after the existing final-release check passes (no command queue has pending submissions) and it has no guest mapping. Mapped resources and resources with pending queue work are never cached. |
| Pressure trim | Before a fresh allocation, the cache is trimmed LRU-first to the limit left by `soft_limit − (live + incoming)`. Policy shrink and device teardown also drop entries. |
| Idle expiry | Entries idle for 10 seconds (`IDLE_TIMEOUT`, matching PengVIn's `VRAM_IDLE`) are dropped on the next resource operation. |
| System memory pressure | On macOS, a libdispatch memory-pressure monitor (`DISPATCH_SOURCE_TYPE_MEMORYPRESSURE`, subscribed to `NORMAL`/`WARN`/`CRITICAL`) clears every cached idle resource when the system reports pressure and pauses idle-resource caching while pressure is active; a `NORMAL` event resumes caching. On a pressure event it also trims the Metal hot shader cache through a weak backend reference. It runs on a private serial queue, shares only the locked idle cache (entries and pressure totals) with the D3D12 state, and never takes the GDK lock. Live resources, the soft budget and the LRU policy are unchanged. Trims are counted separately as `pressure_trims` and `pressure_trimmed_bytes`, not as LRU `evictions`. The monitor starts when Metal is installed and stops when the D3D12 state is dropped. If it cannot start, `Status.last_pressure_error` and the H GFX line report the error. |
| Accounting | `ResidencyStats` reports budget, headroom, soft and cache limits, live and peak live bytes, cached resources/bytes, reuse hits, evictions, evicted bytes, overflow counters and pressure trims/trimmed bytes. `Status.residency` carries it; `xbox-start` prints it on the H GFX line. |

A `WARN` or `CRITICAL` event drops all entries cached at that moment, marks pressure active and
trims the hot shader cache. While pressure stays active, `keep_resource` releases a resource
instead of adding it to the idle cache, so cache occupancy cannot grow back under sustained
pressure. The first `NORMAL` event clears the active flag and allows caching again. Resources
released while caching is paused are not counted as LRU evictions or pressure trims.

Reusing an allocation does not preserve old contents. D3D12 defines a newly created committed
resource as having undefined contents, so an application must initialize it again; the cache
relies on that contract.

The implementation keeps the existing `live_native_bytes` meaning: live guest-referenced Metal
resource bytes. Cached bytes are tracked separately and are never included in `live_native_bytes`.
`ResidencyManager` is the single owner of live-byte accounting; `Status.live_native_bytes` and
cache-room decisions both read from it. Idle-cache and pressure-trim totals live in the locked
idle cache; `State::status` snapshots all four under one lock and passes them to
`ResidencyManager::stats`.

## What Elvora does not implement

- **No VRAM/host spill for live resources.** Apple silicon has one unified CPU/GPU memory pool.
  Moving an idle resource to host RAM does not reduce physical memory use, so this change does
  not claim PengVIn's VRAM savings on a Mac.
- **No streamed-texture pager or live spill/restore.** Elvora has no guest command-list lowering
  or copy path to save and restore texture contents. A resource is either live or idle in the
  cache; a live resource is never moved or evicted.
- **No RADV unified-memory patch, title hooks, or console `MakeResident`/`Evict` policy.**
  D3D12.X command-list execution and swap chains remain unimplemented. The budget covers D3D12.X
  committed resources only; renderer, presenter and pipeline allocations in `MetalBackend` are
  outside this budget.
- **No 10 GB-card or GTA VI result.** The policy is exercised by Metal integration tests with
  synthetic sizes and an explicit small policy, not by a retail frame.
- **Separate custom page manager.** [`elvora-custom-runtime.md`](elvora-custom-runtime.md)
  describes the 64 KiB GPU page manager added alongside this policy. Its eviction is logical
  residency accounting with host backing retained, so it likewise does not claim VRAM savings or
  guest `XMemMapPhysicalPages` aliasing on unified memory.

## Verification

Focused checks after the change:

- `cargo test --manifest-path elvora-launcher/rust/Cargo.toml -p arcane-platform -p arcane-xbox`
- `cargo clippy --manifest-path elvora-launcher/rust/Cargo.toml -p arcane-platform -p arcane-xbox --all-targets -- -D warnings`
- `cargo fmt --manifest-path elvora-launcher/rust/Cargo.toml --all -- --check`

Unit tests cover the policy arithmetic (including a 10 GiB budget giving 320 MiB headroom and a
9,920 MiB soft limit), LRU cache order, exact-key reuse, oversized refusal, trim/clear and idle
expiry accounting, manager overflow/cache-room calculations, MSAA texture estimates, cache-key
coverage and budget-override resolution. The macOS platform tests cover memory-pressure mask
mapping, handler delivery through the test hook, and starting and stopping a real dispatch
source. A focused Metal test puts a live buffer beside a cached idle buffer and invokes the
callback that `set_metal` registered with the monitor through the same test hook: `NORMAL`
leaves the cache alone, `WARN` drops only the cached entry, leaves live bytes and LRU eviction
counters unchanged, records one pressure trim with the idle bytes, an empty-cache `CRITICAL`
adds no trim, and normal caching still works afterward. A real OS memory-pressure event was not
forced. A macOS Metal integration test drives the D3D12.X guest ABI
to check budget wiring, buffer and texture exact-match reuse by GPU address, LRU eviction with an
explicit policy, soft-limit overflow success, mapped-resource exclusion, device-teardown cache
clearing, and the pending-queue `E_FAIL` gate leaving the cache unchanged. Runtime diagnostics
were inspected in the CLI code; a full GTA VI run was not performed for this change.
