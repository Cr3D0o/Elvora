# Xbox runtime: mapper, x86-64 execution, GDK HLE, graphics and audio/input

> **Latest 2026-12-03 RPF mount pass — supersedes the header-only block below.** The real-title run
> advances past the RPF header/TOC read: after `appdata0.rpf` reads at explicit offsets `0`, `0x1000` and
> `0x22b0`, it opens all twelve top-level archives (`anim`, `appdata0`, `audio`, `common`, `data`,
> `levels`, `movies`, `navmeshes`, `packs`, `script`, `shaders`, `textures`) and reads large
> explicit offsets up to `0x222588000`. The `--execute 150000000` budget ends the run with no CPU,
> memory, lock or unresolved-import failure. A guest dump of `0x94ce30000` at that stop contains
> the decoded directory names (`common.rpf`, `data.rpf`, `levels.rpf`, `navmeshes.rpf`,
> `audio.rpf`, `packs.rpf`, `textures.rpf`, `anim.rpf`, `movies.rpf`, `script.rpf`,
> `shaders.rpf`) and `platform:/`/`common:/`/`story000:/` mount namespaces beside `9FPR`, proving
> the title decoded and enumerated directory names. Entry offsets/sizes were not separately
> dumped; extraction, a graphics device, a frame and playability remain unproven. The live
> `xbox-stages` count is **155 bound, 4 partial, 428 unresolved** after the four default XMem heap
> exports were classified partial; 150M runs with ASTRIX report 14,538–14,996 ms total across four
> runs, 10,002,167–10,317,671 instructions/s, and a 1,245,184-byte guest-heap peak. The accompanying fixes are VEX byte
> unpack/SAD/MADD, 32-bit BEXTR/BZHI zero-extension, VEX.B extraction, VPERMIL immediate forms, the
> CRT heap, `strcpy`/`strrchr`/`strstr`/`vsscanf`/ASCII ctype, and non-blocking-under-the-GDK-lock
> contention retry. `arcane-cpu` 93 and `arcane-xbox` 191 tests pass, the full workspace reports
> 469 passed, and workspace Clippy is clean.
>
> **Header-only 2026-12-03 status — superseded by the pass above; retained only as history.** `docs/gta6-runtime-status.md` is the
> canonical evidence report. The superseded header-only run reported **139 bound / 448 unresolved** imports,
> invokes the v0 `GameInputCreate` path and `RegisterDeviceCallback`, obtains the DirectStorage
> factory, allocates a real 32 MiB staging buffer, opens `G:\\appdata0.rpf` through `OpenFile` and
> `CreateFileW`, and reads the RPF header block at explicit offset 0 even though the host position
> reached 0x1000; the header is now byte-correct. It still stops on a null file object at
> `0x142237320` (method `0x140fc2490` on the object created at `0x140fc21c0`) after **48.69–58.09
> million** instructions; the RPF table of contents remains undecoded. No graphics device or frame
> exists. The 129/458 and “not rerun” text below is retained as historical pre-correction evidence.

> **Historical status (2026-12-03 pre-correction rerun).** The mounted retail `game_scarlett_master.exe` maps at
> `0x140000000`: 120,179,340 section bytes, 598,282 DIR64 relocations, **129 bound imports and
> 458 unresolved imports across 68 modules**. The TLS template is 5,248 bytes with two callbacks;
> TLS index 0, the main TEB slot, the GDK API-impl resolver, the `XThreadingImpl` task queue and
> Winsock startup all complete. The previous thread-hardening run passed 100,000,000 guest
> instructions without an instruction, memory or stack fault; this run stops earlier at
> DirectStorage. This pass implemented `GameInputCreate` as a real
> per-process `IGameInput` object with an empty device list, added `strtok_s`/`strchr`, and extended
> the UCRT wide formatter's integer, floating-point, `%a`/`%A`, wide-string precision and C-locale
> semantics.
> The title calls `GameInputCreate`, `AddRef`, `Release` and one callback registration before
> `XCRDAPI.dll!DStorageGetFactory` (guest return `0x141d8e4f5`). The pre-correction trace exposed a
> v2-labelled 17-slot object, but the callback arguments fit the legacy v0 `RegisterDeviceCallback`
> slot. The provider now exposes the 22-slot v0 interface, the v0 IID, real empty-device callback
> tokens and legacy stop/unregister semantics; focused unit, synthetic-guest and full library tests
> pass. That historical run was captured before the corrected build could be rerun; the later run
> above supersedes it. **No graphics device, frame, asset stream, save/user service, or gameplay
> has been reached.**
>
> Every earlier count, “volume unmounted” statement, or “next stop unknown” claim below is
> superseded by this rerun and is retained only as history. The current measured counts are
> 155 bound, 4 partial, 428 unresolved; the concrete commands are at the end of this document.

This document records what was implemented beyond the read-only preflight, and — with equal
weight — what is still missing. The retail package at `/Volumes/T7 Shield/PS5/GTA6` was exercised
read-only for the current verified trace. See the current-status block above. Earlier
synthetic-fixture commands below remain reproducible without the game.

## Verified command output

```sh
cd elvora-launcher/rust
python3 /tmp/gen_pe.py            # a synthetic PE32+ dump in /tmp/elvora-xbox-fixture/GTA6
cargo run -q -p arcane -- xbox-map /tmp/elvora-xbox-fixture/GTA6 --execute 64
```

```text
image: /tmp/elvora-xbox-fixture/GTA6/game_scarlett_master.exe
mapped image: base 0x140000000, entry 0x140001000 (offset 0x1000), image 0x8000, reserved 0x10000
loaded 1280 file byte(s), zero-filled 3584 byte(s), 2 host page(s)
  headers 0x140000000-0x140000200 guest R -> host RX (512 file, 0 zero)
  .text 0x140001000-0x140002000 guest RX -> host RX (256 file, 0 zero)
  .data 0x140004000-0x140005000 guest RW -> host RW (512 file, 3584 zero)
host execution: granted
gdk: XGameRuntimeInitialize -> success (0 unimplemented call(s))
execute: entry=0x140001000 rip=0x140001008 rax=0x31 instructions=3
```

`rax=0x31` is 49 from the fixture's `mov eax, 42; add eax, 7; hlt`. The mapping, the section copy,
the BSS zero-fill, the host-page protections, the GDK bootstrap and the interpreter all ran. The
title is synthetic; nothing here implies GTA VI boots.

## 1. Host mapper (`arcane-xbox::mapper`)

`map(image_bytes, plan, options)` performs real host work:

1. Reserves one anonymous arena sized from the plan's 64 KiB-aligned `reservation_size`.
2. Translates guest addresses by subtracting the preferred image base, so the mapping does not
   depend on the host placing the reservation at that exact address.
3. Copies each region's file bytes (`file_offset`, `file_size`) and explicitly zero-fills the BSS
   tail, then verifies by re-reading every region: file bytes must match and everything past them
   must be zero.
4. Computes protection per **16 KiB host page** from the plan's **4 KiB guest pages** and applies
   it with `mprotect`.

Coalescing rules, all tested:

* A host page whose guest pages are all read-only becomes `R`.
* Any writable guest page makes the host page `RW` (and non-executable).
* An executable guest page with no writable guest page becomes `RX`.
* A host page that would need both write and execute is refused with `HostPageConflict` naming
  the sections; it is never mapped `RWX`. `MapOptions::allow_shared_wx` keeps it `RW`, records the
  conflict and reports execution as unavailable.
* If the OS refuses `PROT_EXEC`, the image still maps read/write and `execute_available()` is
  false. In this run macOS granted it.

The reported `headers … guest R -> host RX` line is the coalescing working as designed: the
headers and `.text` share one host page, and that page must stay executable.

## 2. x86-64 execution (`elvora-cpu::Interpreter`)

The interpreter now runs a documented subset with a real flags register:

| Area | Supported |
| --- | --- |
| Moves | `mov` r/r/m, imm8/imm32/imm64, `movzx`, `movsx`, `movsxd`, `lea` |
| ALU | `add`, `or`, `adc`, `sbb`, `and`, `sub`, `xor`, `cmp`, `test`, `inc`, `dec`, `not`, `neg` |
| Control | `jmp`, `jcc` (rel8/rel32), `call`, `ret`, `push`, `pop`, `hlt`, `pause` (`F3 90`) |
| Multiply/divide | one- and two-operand `imul`, `mul`, `div`, `idiv` (32/64-bit) |
| Shifts | `shl`, `sal`, `shr`, `sar` (imm8 and `cl`) |
| SSE/SSE2 subset | `movups`, `movaps`, `movdqa`, `xorps`/`pxor`, `addps`, `ucomiss`/`comiss`; 16-byte XMM file; MXCSR save/restore (`stmxcsr`/`ldmxcsr` and VEX forms) |
| Strings | `movs`, `stos`, `lods`, `cmps`, `scas` in 8/16/32/64-bit forms, `REP`/`REPE`/`REPNE`, `CLD`/`STD` |
| Leaves | `cpuid` (virtual vendor, implemented feature bits, extended long-mode leaf), `rdtsc` (monotonic virtual nanoseconds shared by all interpreters in the process) |
| Addressing | ModR/M, SIB, RIP-relative, disp8/disp32, REX, high-byte registers |
| Boundary | host dispatch through a patched GOT/IAT token |

Anything outside this subset — most AVX-256 arithmetic, SSE3+, packed-double forms, x87, and
16-bit operand size except the verified word moves/CMOVcc and locked `cmpxchg`/`xadd` forms — is a
`CpuError::Unsupported` naming the instruction address and rejected opcode. The prefix pairs
that would name those forms (for example `F3 0F 10` for `movss`, `66 0F 28` for `movapd`) are
rejected rather than executed as their packed-single lookalike. `66` or `F2`/`F3` on any other
`0F` form is rejected (for example `66 0F B6` would be 16-bit `movzx` and `F3 0F B6` is not a
valid spelling of the 32-bit form); the one exception is the architectural `66`-prefixed
multi-byte NOP. Segment, address-size and `LOCK` prefixes are rejected everywhere because this
subset has no segment model and does not provide locked read-modify-write atomicity. Misaligned
`movaps`/`movdqa` is a `CpuError::Misaligned` with the guest address. Memory access goes through a
`Memory` trait, so the same core runs the PS5 ELF arena and the mapped Xbox image, and guest
protections are enforced by the arena rather than assumed.

## 3. Xbox GDK HLE (`arcane-xbox::gdk`)

| Module | Implemented | Deliberately not implemented |
| --- | --- | --- |
| `xgameruntime.dll` | initialize/uninitialize, initialized query, title id out-parameter, activate/deactivate, active query | Xbox Live, suspend/resume, user sign-in |
| `xmem.dll` | heap range reserved inside the loaded guest space, 64 KiB allocation granularity, fixed-address requests inside the heap, free, statistics; `XMemAllocatePhysicalPages`/`XMemFreePhysicalPages` sections with real 64 KiB guest backing and frame numbers; `XMemMapPhysicalPagesScatter` maps and unmaps batches from parallel 64 KiB VA/PFN arrays; default `XMemAlloc`/`XMemFree` are explicit zero-attribute partials | guest mapping/aliasing of physical pages (`XMemMapPhysicalPages`, `XMemTransferMemory`), GPU-memory and hooks, tools-memory and title-budget APIs |
| `d3d12_xs.dll` | `D3D12ConfigureVirtualMemoryX` policy validation; genuine Metal-backed device, buffers/textures, DIRECT/COMPUTE/COPY command queues, and `MTLSharedEvent`-backed fences with queue signal/wait and guest event notification; the 38-slot newer Xbox console queue table (older console layouts are not modeled) with `SuspendX`/`ResumeX` refusing later submissions until resume, `SignalX`, host-clock timestamp/calibration queries, blank `PresentX(0, null, null)`, single-plane and two-plane `PresentX` presentation (two-plane composites a full-output base plane and a sub-rect premultiplied-alpha overlay) of committed render targets into an offscreen RGBA8 drawable with format/state validation and a first-present trace, optional `xbox-start --window` delivery of the latest `PresentX` frame to a Metal window, and `ExecuteCommandListsX`; console DMA type `0x10` normalized to COPY for allocators/lists and the DMA list IID accepted on COPY lists; allocator generation checks that reject closed lists after an allocator `Reset`; command-list lifecycles and reference guards; the newer 160-slot console command-list table with state setters (topology, viewports, scissors, pipeline state, descriptor heaps, root signature/table, index/vertex buffers, render targets, depth order, shading rate, barrier groups) and slots 11 `ClearState`, 15 `CopyBufferRegion`, 17 `CopyResource` (buffers only), 26 `ResourceBarrier`, 52 `ClearRenderTargetView` lowered to a batched Metal render pass, and value writes/waits (`Write64`/`Write32`/`Wait64`); closed-list execution applies recorded state, clears and value ops, while a recorded draw is refused with `E_NOTIMPL`; device slot 86 `D3D12CreatePipelineState` parses the console subobject stream into reference-counted graphics pipeline states (208-byte objects in packed 64 KiB pages) and decodes native GFX10 stage code, stage data and root/used-resource layouts (no GFX10 instruction is translated or executed); device slot 133 `CreatePlacedResourceX` creates real Metal buffers and textures; the DirectStorage factory, queue and status objects complete requests synchronously (file or guest-memory source, optional zlib inflate, guest-memory or physical-page-list destination); `XGCreateTextureComputer` returns a COM object; descriptor view writers validate resources and write tagged records; fence slot 12 exposes a completed-value cell; initial resource-state validation and per-resource `D3D12_RESOURCE_STATES` tracking; ordered barrier, buffer-copy and whole-buffer-copy operations executed through Metal in one batched blit command buffer; validation before native submission so a failed list leaves guest state unchanged; state-only barrier lists execute without an empty Metal submission; a live Metal GPU-address range registry covering each buffer until release; `D3D12ConfigureVirtualMemoryX` segment policy recorded on the D3D12 state; a translated clear/draw display list with a reusable one-to-three-target offscreen Metal ring; a soft working-set budget from Metal's recommended working-set size with a bounded exact-match LRU cache of drained, unmapped resources, and macOS system memory-pressure handling that clears that idle cache on `WARN`/`CRITICAL`; the console descriptor-handle increment query at device slot 15 (`D3D12GetDescriptorHandleIncrementSize`, returning 32/16/112/128-byte strides for CBV/SRV/UAV, sampler, RTV and DSV); a logical non-blocking console frame clock at device slots 78–81 (`SetFrameIntervalX`, `ScheduleFrameEventX`, `WaitFrameEventX`, `GetFrameStatisticsX`) that records the title's cadence, issues monotonic frame tokens, records bounded 0x40-byte origin/flip statistics and marks a matching `PresentX` token flipped; unsupported graphics exports return a structured refusal | typed guest draw lowering and GFX10→MSL shader translation, descriptor lowering, texture `CopyResource` lowering, multi-resource and cropped/scaled/placed `PresentX` planes, sRGB presentation formats, non-default colour spaces/scale filters/extended descriptors, VRAM/host spill, wall-clock frame pacing and ancillary frame-event handle signalling |

`xgameruntime.dll` also implements the six API-impl resolver exports, an `XThreadingImpl` COM
object and the task-queue lifecycle; `XNetworkingImpl` is refused with the documented
`0x80070032`. `XMemVirtualAlloc` is complete; default `XMemAlloc`/`XMemFree` are explicit
zero-attribute partials. `XMemAllocatePhysicalPages`/`XMemFreePhysicalPages` are partial with
real 64 KiB guest backing and frame numbers, while `XMemMapPhysicalPages`, `XMemTransferMemory`
and tools-memory exports remain unresolved. The separate GPU-side `custom_runtime::GpuPageManager`
does not change these guest mappings (see [`elvora-custom-runtime.md`](elvora-custom-runtime.md)).

`Gdk::call` returns a `GdkStatus`; unsupported exports are recorded, never returned as success.
An unknown module is an error instead of a silent success. Each call is logged with module,
function and status, so a startup trace can point at the exact import that stopped it.

The heap is not a second arena. `LoadedXbox` reserves a 64 KiB-aligned read-write heap region
inside the one guest space at load time and hands that range to `Gdk`; every `XMemVirtualAlloc`
result is therefore an ordinary guest address that x86-64 code can dereference. The `Gdk` slab is
a coalescing first-fit free list: freed blocks are reusable, allocations are zeroed before being
returned, and fixed-address requests only succeed inside a free run. The heap's end is a mapped
boundary, an allocation past it is `OutOfMemory`, and the region's protection is the one the guest
space records. `HeapStats` reports free fragments, largest free run, peak use, requests and
failures. The detached `xbox-map` path still uses the conventional base `0x7f00_0000_0000`.

### Asset streaming and decompression (`xbox-detect::streaming`)

RPF9 asset loading now has a demand-driven asynchronous path. `AssetStreamer::open` validates the header and
carves the stream index once. Carving inflates each stream transiently to measure and classify it, then discards
the decoded bytes; no resource is decoded again until it is requested. `request` returns a ticket for a background
worker, `load` waits for one resource, and `prefetch` queues low-priority jobs behind demand requests. A bounded
worker pool inflates different resources in parallel, while repeated or concurrent requests for the same resource
share one decode. Completed resources enter a byte-bounded LRU cache and are returned as shared `Arc<Vec<u8>>`
handles, so cache hits and coalesced waiters do not copy bytes. Oversized resources are refused by a configurable
bound; assets larger than the cache budget are delivered but not cached. `StreamStats` reports hits, misses,
coalesced requests, evictions, bypasses, cached bytes and inflated bytes.

Decompression no longer copies compressed bytes into a temporary buffer: `carve::inflate_stream_into` reads an
indexed stream straight from the archive in buffered steps and appends into pre-sized output, and rejects truncated
streams without a zlib end marker. The probe's resource load, `inflate_run` and continuation joins use this path,
so they avoid per-chunk temporary allocations and copies. `probe_archive`/`probe_package` (the path behind the
native-start `I ASSET` diagnostic) now load recognized candidate resources through `AssetStreamer`. The new
`xbox-assets` CLI exposes the streamer (`--asset`, `--offset`, `--prefetch`, `--repeat`, `--workers`,
`--cache-bytes`, `--limit`) for diagnosing real archives; `arcane-xbox` re-exports the streamer types. The
synthetic tests cover demand-only inflation, shared cache hits, prefetch/demand deduplication, LRU eviction,
oversized bypass, resource bounds, polling tickets, decode failures, truncation rejection, shutdown and index
limits. The title's own guest asset reads are still not routed through it.

## 4. D3D12.X command lowering, RDNA shader path and Metal status (`arcane-xbox::graphics`)

Implemented and tested:

* A D3D12.X-shaped command list (`Clear`, `Draw`) lowers onto the engine's software `GpuBackend`,
  so a translated stream produces real CPU pixels (`lower` is covered by a rasterisation test).
  This is not a guest D3D12 command stream. The separate D3D12.X device path now has a real Metal
  buffer/texture backend, real DIRECT/COMPUTE/COPY command queues, real Metal fences and a real
  compute pipeline created from a translated GTA VI shader. Guest command lists execute
  resource barriers and Metal-backed buffer copies; typed guest draw/PSO/root-signature lowering
  remains outside this part.
* On macOS the same translated list lowers through `graphics::lower_metal` to an ordered Metal
  display list. `MetalRenderCommand` carries clears and triangle draws in list order; the
  renderer converts pixel-space vertices to clip space and submits one native command buffer on
  one cached pipeline and command queue. Each target has its own reusable shared vertex and
  colour buffers; render preparation writes positions and colours directly into those shared
  buffers after a capacity check, with no temporary per-submission `Vec` allocations. `MetalFrameRenderer::new_swapchain` creates a ring of two or three RGBA8
  targets, so several display lists can be in flight without overwriting a target or its
  buffers; a target is reused only after its frame completes. A clear uses Metal's `Clear` load
  action, and a later draw without a clear uses `Load`, so overlap and target persistence follow
  the recorded order. A leading draw on a fresh target first clears to opaque black, so draw-only
  lists match the software backend's zero fill. Buffers start sized for 16 draws and grow with
  the submitted draw count. One submission accepts at most 4096 commands; empty, oversized and
  non-finite vertex lists are refused. Tests compare Metal samples with the software lowering
  and exercise in-flight target reuse and buffer growth. `arcane gpu-commands` runs two
  translated display lists on a two-target ring and checks the read-back pixel samples.
### Custom runtime: GPU page manager and RDNA optimization (2026-12-19)

`arcane-xbox::custom_runtime` adds a platform-neutral GPU page manager with 64 KiB pages, a
2 MiB buddy allocator for physical pages, stable PFN/frame numbers and real zeroed backing (a
shared Metal buffer per `allocate_physical` page when a Metal backend is attached, host backing
otherwise; GDK `XMemAllocatePhysicalPages` sections keep their separate guest backing), a sparse
GPU VA page table with reservation, remapping and multi-VA aliasing, cross-page read/write/copy,
read-only protection, pinning, and soft-budget LRU logical eviction through `ResidencyPolicy`.
Eviction clears the logical resident state but keeps the backing, including shared Metal
buffers, on Apple unified memory; it is not VRAM spill and does not reduce physical RAM use.
`Gdk::custom_runtime_probe`
and `ELVORA_ARCANE_CUSTOM_RUNTIME_PROBE=1` print `C RUNTIME: READY — runtime=custom-gpu-pager v1 ...`
after exercising buddy split/coalesce, aliasing, protection, remap, eviction/restore, overflow
and mapped-free refusal. The manager does not change guest CPU mappings: `XMemMapPhysicalPages`
and `XMemTransferMemory` stay unresolved because `GuestSpace` has no shared host-page aliasing;
snapshot copies are not passed off as mapping. Details and limits are in
[`elvora-custom-runtime.md`](elvora-custom-runtime.md).

`arcane-xbox::rdna_opt` decodes the one supported GTA VI image-copy group into structured IR
instead of an exact-array comparison, validates every operand, and runs copy propagation
(`v5`/`v6`/`v7 = v4` collapse into `float4(v4)`), dead-move elimination, coordinate
simplification, wait/ordering folding and MSL emission. Any altered or unsupported word is still
refused with `TranslateError::Unsupported { index, word }`. The real shader reports 11 decoded
instructions, 4 emitted, 3 moves removed, 2 waits folded and 0 coordinate simplifications (the
real coordinates are already compact); the `S SHADER` line includes these `rdna_optimizer=v1` metrics. The translated-MSL cache identity is
bumped to `metal:msl3.1:gta-image-copy-msl:v3`. The optimizer covers this operation group only,
not the general RDNA ISA, and its counts are static pass metrics, not measured speedup.

### GPU residency policy (2026-12-21)

`Gdk::set_metal_backend` takes the lower of `recommendedMaxWorkingSetSize` and a positive
`ELVORA_ARCANE_GPU_BUDGET_MB` override. It adapts Tequila's card-memory policy for low-VRAM
cards: headroom is 1/32 of the budget with a 160 MiB floor (`target = budget - headroom`), and
reserve is `clamp(budget / 16, 256 MiB, 1 GiB)` below the target. Five pressure tiers
(Calm/Steady/Warm/Critical/Over at 70/80/88/100%) use 4-point downward hysteresis, with Over
held until use returns under the target. After an issued origin frame token goes over budget,
recovery trims idle caches until use stays under `target - reserve` for 120 tokens
(2,400-token maximum).
Critical, Over and recovery hold no idle cache; otherwise released buffers and textures that are
drained and unmapped enter an exact-match LRU cache capped at `min(target / 8, 512 MiB)` and
fresh allocations trim LRU-first while accounting for the reserve. Live bytes may pass the
target and are counted as overflow rather than refused. On a Metal out-of-memory refusal, the
committed-resource path clears the idle cache once and retries the allocation once
(`ELVORA_ARCANE_COMMIT_GIVE_BACK` disables this when `0`/`off`/`false`/`no`). On macOS, a
libdispatch memory-pressure monitor clears cached idle entries on `WARN`/`CRITICAL` without
touching live resources or the LRU eviction counters; its separate `pressure_trims` and
`pressure_trimmed_bytes` counters appear on the H GFX line, and a monitor start failure appears
as `memory_pressure error=...` via `Status.last_pressure_error`. Cached bytes are separate from
`live_native_bytes`. `D3D12ResourceRelease` still returns `E_FAIL` while any queue has pending
submissions. Apple silicon has one unified memory pool, so this policy reduces allocation churn
and idle retention but does not spill live resources to host RAM; there is no streamed-texture
pager or live spill/restore. Full details, PengVIn/Tequila comparison and limits are in
[`elvora-gpu-residency.md`](elvora-gpu-residency.md).

* An RDNA program container parses up to `s_endpgm` (`0xBF81_0000`) with a bounded scan and
  explicit empty/unterminated/oversized errors.
* `shader::read_gta_shader` extracts the bounded real image-copy body from `shaders.rpf` stream
  477. `rdna_opt::optimize_gta_image_copy` decodes that 16-word operation group into structured
  IR, runs copy propagation, dead-move elimination, coordinate simplification and wait folding,
  and emits the optimized MSL. `translate_gta_image_copy` returns that MSL, Apple's Metal
  compiler builds a genuine `MTLComputePipelineState`, and the app probe dispatches it and reads
  back the texture. The real
  shader accepts zero and synthetic nonzero `s5`/`s6` coordinate offsets; its full test output is
  in the Part 6 release notes, and the `S SHADER` report includes the optimizer metrics.
* A scalar shader IR still emits Metal Shading Language text for the software path; its test
  checks structure, not compilation.
* The console presentation path is implemented without an `IDXGISwapChain`: Xbox titles render
  into committed 2D render-target resources and present them as `PresentX` planes. The runtime
  parses the x64 `D3D12XBOX_PRESENT_PLANE_PARAMETERS` block (72 bytes), validates the plane and
  resource (2D, one slice, one mip, single-sample, `ALLOW_RENDER_TARGET`, linear display colour
  format, tracked state `COMMON`/PRESENT), accepts the title's full-frame source rect and
  identity `{0,0,1,1}` destination placement plus zeroed present parameters, and samples the
  resource directly in a full-screen Metal pass
  into a shared RGBA8 offscreen drawable (`MetalBackend::present_texture_offscreen`).
  `MetalPresenter::present_texture` gives the same drawable path for a windowed presenter. Status
  records `present_attempts`, `presents`, `present_planes`, `last_present_error`, and
  `first_present`/`last_present` traces naming queue, resource, frame token, dimensions, format,
  checksum and first pixel. `arcane-xbox`'s `d3d12_present_probe` creates a 16x16 guest render
  target, seeds a four-colour frame, calls `PresentX` through the guest queue, and checks the
  traced first pixel. Resource creation now rejects render-target/depth flags on incompatible
  formats and buffers before Metal allocation.
* A real Metal render pass now exists: `MetalBackend::render_triangle` wraps a clear and one
  triangle into `MetalBackend::render_commands`, reuses one cached inline vertex/fragment
  pipeline, waits for the command buffer and reads every pixel back. `arcane gpu-triangle`
  reports it as one counted frame (`frames: 1`, `draws: 1`) and refuses with a structured error
  when Metal is unavailable. This is an offscreen bring-up frame: no drawable, no window and no
  title content, so it is not a presented frame and not a title frame. Separately,
  `arcane-platform::presenter` and `arcane gpu-present` provide a reusable windowed Metal presenter
  for synthetic test patterns and ARCANE's own software frames.

### VODKA v0.8.1 learning boundary

VODKA (`skuza-oss/vodka` v0.8.1, GPL-3.0-or-later) was reviewed as a design reference for a
high-performance D3D12 layer. No VODKA code, shaders or assets were copied. The useful lessons
applied here are: record ordered GPU work separately from host execution, keep a reusable
per-frame target and buffer ring for work in flight, preserve clear/load order inside one
command buffer, and refuse unsupported or oversized work explicitly. This part applies those
ideas to ARCANE's own Metal renderer and translated display list. It does not port VODKA's
Windows D3D12 runtime, shader translator, descriptor system or game hooks.

Not implemented, and refused rather than approximated: GFX10 shader translation, general RDNA
decoding, descriptor/root state reconstruction, a title-requested shader path and typed guest
D3D12 draw lowering. Root-signature and pipeline-state objects are now created and native GFX10
stages are decoded, but no GFX10 instruction is executed, and the chain still has no drawable
swap chain. The Metal display-list ring uses its own command queue, is not yet driven by guest
D3D12 queue/fence submissions, and is an offscreen path; the title's two-plane `PresentX` frames
are composited offscreen (checksum evidence), and `xbox-start --window` can show the latest
`PresentX` frame in a Metal window.
`translate_to_msl` accepts only the selected GTA VI image-copy operation group and names the
first word outside it:

```text
RDNA instruction 0 (0x7e020a00) is outside the one GTA VI image-copy operation group translated
by Part 6; no guessed Metal lowering was emitted
```

That is the current boundary of the shader path: one real compute operation group is translated,
compiled and dispatched; the rest of the ISA is not decoded.

## 5. Audio and input backends (`elvora-platform`)

* `WavSink` writes real 16-bit PCM RIFF/WAVE files (header, clipped conversion, size patching),
  so mixed audio can be captured and inspected on a headless machine.
* `Resampler` is a deterministic linear 48 kHz↔44.1 kHz converter.
* `FilePadSource` reads a small `key=value` pad state file, which is how an external controller
  bridge or a harness drives the engine; `MergedSource` merges several sources without a
  disconnected one erasing a live one.
* `input::xbox::xinput_buttons` maps a pad state onto the XInput mask the GDK gamepad API uses.

These are file-backed backends, not CoreAudio/IOKit device backends. A CoreAudio output unit and
a GameController HID source are still to be written behind the same traits.

## Launcher recognition

The launcher now finds and identifies an Xbox Series title on its own, so a dump shows up in the
library instead of being skipped:

- `elvora-launcher/Sources/ElvoraCore/XboxDump.swift` reads the PE32+ header with every access
  bounded by the file's length: machine `0x8664`, preferred base, entry RVA, image size, subsystem,
  the section table with each section's protection, and the import table's module names. A
  truncated or non-PE file is `nil`, never a crash.
- `XboxDetect.title(in:)` identifies a folder by the known title executable
  (`game_scarlett_master.exe` → **GTA VI**), else by a PE32+ that imports a GDK module
  (`xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll`, …). A Windows program that imports
  `kernel32.dll` is not taken for one.
- `GameLibrary.inspect` returns such a title as `Game.Executable.xbox` with a stable identifier
  derived from the image (base, entry, size), so the same dump in two folders is one game. It is
  never treated as a PS5 dump: the branch only runs when there is no `eboot.bin`.
- `GameState.xbox` shows it with an Xbox mark in the grid. Xbox Play starts the VORTEX path using
  the in-repository VIctory runtime (`elvora-launcher/rust/victory/`) as a separate Wine/D3DMetal process (or an existing
  configured checkout; see [GTA VI on 4 GB cards](gta6-4gb-runtime.md)). The native Rust ARCANE
  session (`arcane xbox-start <title> --execute 1000000 --session --window`) remains the early
  native launch path: it streams status, shows the latest `PresentX` frame in a Metal window
  (older unconsumed frames may be dropped), accepts `stop` on standard input (EOF also ends it)
  and cancels the child when Elvora quits. The stop path waits up to 15 seconds for the current
  slice's exact stop report before terminating the child. Legacy VORTEX warm, prebuild and
  pipeline-recording actions remain disabled and do not start the runtime. `ConsoleEngine.forExecutable`
  maps Xbox images to `.arcane`, while `.vx` survives only as the legacy performance-evidence
  identity. The phone's game list shows the title as unavailable.

Elvora has an explicit native launch exception for this path:
`ArcanePlay.allowsNativeLaunchWithoutFullCompatibility` is true, and
`ArcanePlay.nativeLaunchExceptionAllows(report)` accepts a completed native session report even
when compatibility is partial and the title may present no frame. The exception permits Play and
Stop only; `Report.isPlayable` stays strict, and the compatibility status is never promoted. A
separate bounded `arcane xbox-start <title> --execute <n>` check without `--window` remains
available in the Xbox panel as a headless short diagnostic and does not open a session. The
launcher streams `session: ready`, `session: slice ...` and `session: ended ...` lines while the
Rust engine resumes guest state via `execute_state` and preserves `gs_base`/`fs_base` across
instruction limits.

Recognising and starting a dump is not full compatibility. The session reports its exact stop.
It shows a frame only if the title reaches `PresentX`; the title now composites about 256
two-plane frames per bounded run and stops later at a worker breakpoint at `0x14374f361`. The proprietary
title executable is read-only and is never rewritten or replaced; only clean-room Rust code in
this repository implements the loader, CPU, HLE, memory and launch layers.

## Loader, unified memory, threads and the wider decoder

### One guest address space (`elvora-mem::GuestSpace`)

Every subsystem now maps into one reserved guest space. Regions carry a label, length, protection
and kind (image, heap, stack, TLS, stub). The space owns a first-fit allocator, translates guest
addresses to arena offsets, refuses overlapping mappings and re-applies protections per **host**
page: a 16 KiB page that would need to be writable and executable stays writable, and the conflict
is recorded instead of silently executed. `SharedSpace` wraps it in a mutex for guest threads.
Mapping and protection changes are transactional for validation and bookkeeping: a failed host
`mprotect` rolls back the region/free-run state and restores neighbour protections best-effort,
but a host that fails the restoring call as well cannot be made atomic. `GuestSpace::diagnostics`
reports region count, free runs, largest hole, fragmentation and W^X conflicts without adding
work to individual guest reads. Every instruction-stream byte uses `Memory::fetch`, which requires
the guest region to be RX; data/heap/stack bytes remain readable but cannot be executed by the
interpreter, and an instruction cannot run off the end of an RX section into data.

### Lazy reservations and streamed image sections

GPU virtual-memory windows are reserved lazily: guest pages become host-committed on first read or
write, and `decommit` replaces freed host pages with fresh `PROT_NONE` mappings so zeroes are
returned and physical memory is released. The title loader maps its file read-only for headers and
tables, then streams section bytes with positioned reads through one 1 MiB `SectionStream` buffer.
The shipped support DLLs and the host mapper (`map_image`, used by `arcane xbox-map`) use the same
buffer, so their section pages are not faulted from the file mapping. `xbox-map` verification also
streams through that buffer.

On 2026-12-20, after the support DLLs shared that buffer, `xbox-load` used 135.27–135.41 MB max RSS
and 128.32–128.47 MB peak footprint; `xbox-start --execute 50000000` used 232.28–232.29 MB max RSS
and 222.56 MB peak footprint and still executed 50,000,000 instructions. These results are within
run-to-run noise of the 135.45–135.61 MB / 128.27–128.40 MB and 232.03–232.19 MB / 222.32–222.48 MB
baselines before support streaming; the loaded support DLLs are small.

The Part 1 memory baseline saved on 2026-12-20 covers `xbox-load`, `xbox-start --execute 1000` and
`xbox-start --execute 50000000` in
[`2026-12-20-part1-memory-baseline.json`](../benchmarks/xbox-runtime/results/2026-12-20-part1-memory-baseline.json).
Median peak RSS was 135.28 MB, 186.61 MB and 232.49 MB; median peak footprint was 128.35 MB,
176.77 MB and 222.66 MB; end-of-run guest committed memory was 196,444,160 B, 206,700,544 B and
219,725,824 B respectively against a 52,001,570,816 B reservation. All samples had 0 swaps. The
launcher now prints the same `memory:` snapshot in `xbox-start`; it is a snapshot, not a peak
counter. The 1,000- and 50,000,000-instruction runs both stop at the exact requested count.

Audit on 2026-12-20 confirmed the lazy GPU reservation (`allocate_lazy` / first-touch host commit)
and the shared 1 MiB `SectionStream` paths in the loader, support-DLL loader and host mapper are
still covered by passing unit tests. The synthetic `memory_regression` suite checks lazy startup
RSS, footprint, guest committed memory and exact 1,000- and 5,000,000-instruction stops.

Streaming the host mapper changed `arcane xbox-map` read-only load from 312.84–312.87 MB max RSS and
187.38–187.42 MB peak footprint to 193.94–193.97 MB max RSS and 188.43–188.45 MB peak footprint.
The 1 MiB reusable buffer accounts for the footprint increase. `arcane xbox` inspect does not map
the image; it stays at about 7.9–8.0 MB max RSS and 2.4–2.5 MB peak footprint.

The saved 50M benchmark record, limits, and reproduction commands are in
[`benchmarks/xbox-runtime/README.md`](../benchmarks/xbox-runtime/README.md). The normal Rust test
suite also runs [`memory_regression.rs`](../elvora-launcher/rust/engine/crates/arcane/tests/memory_regression.rs)
with synthetic 32 MiB loads and a throughput floor, so a full-file copy or large slowdown fails
`cargo test -p arcane`.

### IAT binding (`arcane-xbox::imports`)

Import descriptors, lookup thunks and IAT slots are parsed with every read bounded by the file.
Each import gets one 16-byte stub token in a read-only page and an 8-byte IAT slot:

* a GDK export this runtime implements → the slot holds the token address;
* a GDK export it does not implement → the slot holds zero and the report says
  `unresolved` with the reason;
* a module that is not part of the GDK surface → `missing-module`;
* an ordinal import → `unresolved` unless its module has a published ordinal mapping; `ws2_32`
  ordinal 115 maps to `WSAStartup`, while the GDK is matched by name.

No unresolved slot is pointed at a different function. The interpreter dispatches a call by
seeing guest `rip` reach a registered token, so a zero slot faults in the guest.

### Host dispatch (`arcane-xbox::dispatch`)

Every token the loader bound is registered with the interpreter as a host call. A handler gets the
guest register file and the same `Memory` the CPU is executing against, reads arguments with the
Microsoft x64 convention (`RCX`, `RDX`, `R8`, `R9`, then the stack behind the 32-byte shadow
space), calls the GDK layer and writes the result to `RAX`. An invalid guest pointer is an error
naming the address. Graphics exports without an implementation are left unbound; a direct call
returns an explicit refusal rather than a fake device. The full coverage matrix is in
[`xbox-import-dispatch.md`](xbox-import-dispatch.md).

### Base relocations (`arcane-xbox::relocations`)

| type | name | implemented |
| --- | --- | --- |
| 0 | `IMAGE_REL_BASED_ABSOLUTE` | yes (padding) |
| 3 | `IMAGE_REL_BASED_HIGHLOW` | yes (32-bit add of the delta) |
| 10 | `IMAGE_REL_BASED_DIR64` | yes (64-bit add of the delta) |
| any other | — | refused by default, listed with kind and guest address; `--allow-unsupported-relocations` keeps the image and reports it |

The delta is `actual_base - preferred_base`; a test maps the image a 64 KiB slot higher and
checks both widths. Malformed blocks, overflows and truncated directories are errors.

### TLS (`arcane-xbox::tls`)

The PE32+ TLS directory is read (template range, index address, callbacks, zero fill). The template
is copied into the guest space, the shared index is written with its zero-based value (the first
module receives slot 0), and callbacks are translated to guest addresses. `TlsLayout::new_thread_block`
gives every guest thread its own copy initialised from the template; joining a thread releases it.
The main image's block is installed in an allocated TEB TLS-slot array at `gs:[0x58]`, so a CRT
initialiser can dereference `gs:[0x58]` and its slot. `CreateThread` workers receive their own TEB,
TLS slot array and zero-filled block; attach/detach callbacks for those workers are still missing.

`LoadedXbox::run_tls_callbacks` runs the callbacks in table order before the entry point, with
`DLL_PROCESS_ATTACH` (1): `RCX` is the image base, `RDX` the reason, `R8` zero, on a 16-byte
aligned stack with shadow space. A one-instruction `hlt` page stands in for the return address, so
a callback's `ret` ends it; a callback that faults stops the run with its address. Callbacks are
run once per load, and the driver prints each one (`tls callback: 0x… rax=… instructions=…`).

### Threads (`arcane-xbox::threads` and `dispatch::ThreadRuntime`)

A guest thread is a real host thread running its own interpreter over `SharedSpace`. It has its
own stack, optional TLS block, instruction budget and exit result (`rax` at `hlt`). A failure is
recorded as `failed` with the interpreter's message. Mutexes, manual and auto-reset events and
semaphores block the calling host thread on a condition variable with a deadline; priority is
recorded but not applied, because the guest classes do not map one-to-one and no title has yet
shown it depends on them.

Guest code can now create threads through the kernel32 imports:

* `CreateThread(attributes, stack_size, start, parameter, flags, thread_id)` allocates the
  requested stack (default 1 MiB, bounded) and a one-byte `hlt` return page inside the guest
  space. The start routine receives `parameter` in `RCX`; `ret` lands on the sentinel and ends the
  thread normally, and its `RAX` becomes the exit value.
* `WaitForSingleObject(handle, milliseconds)` joins the host thread and returns `WAIT_OBJECT_0`
  (0) or `WAIT_TIMEOUT` (0x102); `INFINITE` waits without a deadline. The thread's stack and
  sentinel are released before the wait can return.
* `CloseHandle`, `GetCurrentThreadId` and `Sleep` are implemented. A closed running handle is
  detached, and the thread still frees its own memory when it stops.
* Every bound token is replayed into the new thread's interpreter, so an import called from a
  guest thread reaches the same GDK state and can itself create further threads.

The main image's TLS block is installed in the main TEB slot array. `CreateThread` workers now get
their own TEB, TLS slot array and zero-filled TLS block, and their interpreter runs with that TEB
as the GS base. Not modelled yet: per-thread TLS attach/detach callbacks, `ExitThread`, APC
delivery and priority scheduling.

### Verified loader output

```sh
cd elvora-launcher/rust
cargo run -q -p arcane -- xbox-load /tmp/elvora-xbox-fixture/GTA6 --execute 8
```

```text
image: /tmp/elvora-xbox-fixture/GTA6/game_scarlett_master.exe
loaded image: base 0x140000000 (preferred 0x140000000), entry 0x140001000, image 0x8000
mapped 1280 section byte(s) into a 196608 byte space
  headers 0x140000000-0x140001000 R
  .text 0x140001000-0x140002000 RX
  .data 0x140004000-0x140005000 RW
relocations: 0 applied (0 HIGHLOW, 0 DIR64), 0 absolute, delta +0
imports: 0 bound, 0 unresolved, 0 module(s)
tls: none
host execution: granted
startable: yes
execute: entry=0x140001000 rip=0x140001008 rax=0x31 instructions=3
```

The fixture has no imports or TLS directory. The loader's unit tests build a full PE with three
imports (two GDK exports and `kernel32!Sleep`), a DIR64 entry and a TLS template, and check the
bound tokens, the zero unbound slot, the relocated pointer, the TLS index and block, the applied
`RX`/`RW` protections, and execution from the entry.

### Instruction coverage after this pass

The interpreter now decodes a verified SSE/SSE2 subset with an XMM register file, VEX-encoded
128-bit AVX forms (`vmovaps`/`vmovups`/`vmovdqa`/`vmovdqu`, `vxorps`/`vxorpd`/`vpxor`, `vaddps`),
256-bit moves/logical/add forms with explicit YMM upper state, immediate `vpblendw` word select
for 128- and 256-bit operands, scalar-SS and packed 128/256-bit FMA, and
`vzeroupper`/`vzeroall`. It also
implements `movdqu`, `ret imm16`, 16-bit `C7` stores, register `BT/BTS/BTR/BTC`, `CMPXCHG`, and the five x86
string operations with `REP`/`REPE`/`REPNE` and the direction flag, `CLD`/`STD`, `CPUID` and
`RDTSC`. Every encoding is exercised by an exact-byte test, including misaligned `movaps`, the
REPE early-exit count, the rejected `movss`/`movapd`/VEX forms and the rejected `66 0F B6` /
`F3 0F B6` prefix combinations. `CPUID` advertises only features this CPU implements (TSC, CX8,
CMOV, SSE, SSE2, long mode) and returns a virtual vendor string; it does not claim AVX or x87.
`RDTSC` reads one process-wide monotonic virtual nanosecond counter, so guest threads and nested
interpreters cannot observe contradictory timelines; it is not the host TSC. Still absent: most
AVX-256 arithmetic beyond the implemented moves/logical/add and FMA forms, SSE3+ forms outside
the implemented scalar conversions, packed double precision, x87, `SYSCALL`, exceptions and
16-bit operand-size semantics generally.

### What this can and cannot do

* A PE that imports only implemented GDK/kernel32 exports, has supported relocations and a TLS
  directory loads completely, runs its TLS callbacks, dispatches its imports, allocates from its
  own guest heap and can start guest threads — until it needs an unimplemented instruction, the
  GPU, or an export outside the covered surface.
* `startable` now means the interpreter can enter: the entry is in a guest RX region and every
  import is bound. `execute_available` separately reports whether the host granted `PROT_EXEC`
  for a future JIT. On a 16 KiB host page shared by code and data the interpreter can still run
  through `Memory::fetch`; a JIT would not be able to.
* The guest heap, thread stacks and the stub page are all regions of the same guest space, so a
  pointer from one subsystem is valid in another and protections apply uniformly.
* D3D12.X and RDNA remain unimplemented (below).
* AVX-128 and the listed AVX-256 moves/logical/add and FMA forms are implemented; most other
  AVX-256 arithmetic, SSE3+ outside the implemented scalar forms, x87 and most scalar forms
  remain unsupported, and the interpreter stops with the exact encoding.
* The retail title was exercised read-only on 2026-12-03. It passes the earlier wide formatter,
  thread and precise-time startup path, `strtok_s`/`strchr`, `GameInputCreate` and v0
  `RegisterDeviceCallback`, the DirectStorage factory, the 32 MiB staging buffer, `OpenFile`, real
  file reads and `strcspn`. The RPF mount pass then reads `appdata0.rpf` at explicit offsets `0`,
  `0x1000` and `0x22b0`, opens all twelve top-level archives, and reads large explicit offsets up
  to `0x222588000`. It stops on the 150,000,000-instruction budget with no CPU, memory, lock or
  unresolved-import failure. That establishes the mount/open path, not full TOC extraction, a
  graphics device or a frame.

## What still blocks a GTA VI boot

1. The next title-level gate is no longer the RPF header/TOC read: the title opens every top-level
   archive, streams data, creates the graphics device and pipeline states, and stops at a worker
   breakpoint at `0x14374f361`. Complete TOC extraction, resource materialization, real draw
   lowering and a complete game frame remain unverified.
2. 428 imports are unresolved and 4 are partial in the current real-title run; every one is listed by
   `xbox-load`/`xbox-stages`, and no unresolved import is bound to a dummy. The full inventory is
   [`gta6-import-inventory-2026-12-03.md`](gta6-import-inventory-2026-12-03.md).
3. The DirectStorage factory, staging allocation, read-only file path and queue/status/completion
   objects are implemented; requests complete synchronously, and asynchronous streaming is not.
4. Per-thread TLS attach/detach callbacks, `ExitThread` and APC delivery are incomplete.
5. `d3d12_xs` has a genuine device, real buffer/texture creation and five live DIRECT/COMPUTE
   queues and fences in the current title run. Console command lists record state, lower
   `ClearRenderTargetView` to Metal render passes, apply value writes and perform barriers and
   copies; closed lists execute (`ExecuteCommandListsX`), while a recorded draw is refused with
   `E_NOTIMPL`. Pipeline-state creation (slot 86) builds reference-counted graphics states and
   decodes native GFX10 stages; no GFX10 instruction is translated to Metal (`metal_lowered=0`),
   so the recorded `DrawInstanced` draw is still refused. The title composites two-plane
   `PresentX` frames offscreen (and `--window` shows the latest frame in a Metal window), then
   stops on a worker breakpoint at `0x14374f361`.
6. One real GTA VI image-copy operation group is decoded and dispatched, and native GFX10 stages
   are decoded (code words, stage data and root/used-resource layouts), but GFX10 instruction
   translation, general RDNA decoding and title resource binding do not exist, so no
   title-requested draw shader path is available yet.

## Next gates

1. Implement the missing guest-side object/interface initialization reached after the RPF reads,
   then rerun the real title and capture the genuine import or instruction stop. Do not infer it
   from the static import list.
2. Load the game-local support PEs and implement their required loader/dynamic-export interfaces;
   this is the main path to reducing the 428 unresolved imports (plus 4 partial).
3. Extend DirectStorage with asynchronous completion and streaming semantics behind the existing
   synchronous queue and staging path.
4. Extend per-thread TEB/TLS attach callbacks, `ExitThread`/exit-code exports and APC delivery.
5. Translate the decoded GFX10 vertex and pixel stages to MSL and lower the recorded draw
   (`DrawInstanced`) with its root bindings, so guest draws execute instead of returning
   `E_NOTIMPL`.
6. Extend the image-copy path with the next RDNA instruction group needed by a title-requested
   shader, using an authoritative ISA reference; then bind guest descriptors.
7. Wire output audio to `WavSink` and a CoreAudio unit, and poll a GameController source in the
   engine loop.
