# Part 9 — CPU-to-GPU graphics integration

Status: implemented and tested on the development Apple M3. This part optimises the existing
offscreen Metal path and the D3D12.X empty-submission path. A follow-on change adds a real Metal
window presenter (`arcane-platform::presenter` and `arcane gpu-present`) for RGBA8 test/software
frames, and Xbox `xbox-start --window` presents the latest `PresentX` frame through it (older
unconsumed frames may be dropped); this does **not** add a game graphics backend or command-list
lowering to general title-rendered frames. The
runtime still uses the interpreter and the deterministic software GPU, so there is no game FPS or
game frame-time result.

Estimate announced before implementation: **12–20 engineer-days / 8–14 agent-hours** for an honest
audit and optimisation of the existing graphics path. A real game graphics backend, a presented
frame and reproducible game FPS runs remain **60–120+ engineer-days** and are not claimed here.

## Verified graphics boundary

The audit found three separate layers, not one complete game pipeline.

| Layer | What exists | What does not exist |
| --- | --- | --- |
| Runtime | `arcane-runtime::Engine::run` executes the guest with `Interpreter`, then clears a `SoftwareGpu` framebuffer and draws the deterministic bring-up triangle for each software frame. `run_with_frame_sink` hands each frame to a caller. | The JIT is not referenced by the runtime. No guest graphics submission reaches Metal. |
| Metal primitive layer | `arcane_platform::MetalBackend` creates a real `MTLDevice`, buffers, textures, command queues, shared-event fences, compute pipelines and an offscreen triangle render pass; `MetalPresenter` adds a window, `CAMetalLayer` drawable, reusable source textures and `presentDrawable`. | No guest graphics submission reaches Metal; no game resource lifetime. |
| Xbox compatibility layer | `arcane-xbox` implements a D3D12.X-shaped device, queues, fences, resources and allocators over the real Metal device. | Command-list render/draw/copy commands are recorded but refused. There is no AGC/PM4 processor, RDNA decoder, root signature/resource binding or full graphics command lowering. |

There is no Vulkan backend in this tree. The GTA VI image-copy probe in `arcane-xbox` handles one
verified shader group; it is not a general renderer.

## Audit findings

### CPU/GPU submission

- `MetalBackend::render_triangle` allocated a target texture, two shared buffers and a command queue
  for every frame. The render pipeline was already cached.
- Every one-shot render committed a command buffer, blocked in `wait_until_completed`, then copied
  the full RGBA8 target back to the CPU.
- `MetalCommandQueue::submit_empty` also commits and blocks. D3D12 `ExecuteCommandLists(0, null)`
  called it even though the call has no GPU work.
- D3D12 command lists with zero recorded commands took the same empty-submission path.

### Synchronisation and resource lifetime

- The one-shot path is correct but has no reusable ownership: each frame's resources die after the
  readback.
- D3D12 resource release uses a global pending-submission count across queues. This is conservative
  and is unchanged; per-resource completion tracking remains future work.
- The Metal fence implementation is non-blocking for queue signal/wait paths. The empty command
  buffer path was the avoidable blocking operation in this part.

### Data transfer and CPU work

- A full RGBA8 readback is necessary only for an offscreen probe or a test. It is not necessary for
  a display path that leaves the target on the GPU.
- At 1280x720 the measured readback cost dominates the frame: **484 µs** per frame in this probe.
- The D3D12 empty call paid a Metal commit and wait for no work. It now returns a clear `NoWork`
  diagnostic without creating native work.

### Translation integration

There is no JIT-to-graphics bridge. The interpreter executes a bring-up guest once; the runtime then
produces synthetic software frames. The JIT is an opt-in library and `xbox-start` reports
`H GFX: BLOCKED` / `J RENDER: BLOCKED`. Part 9 therefore provides a safe reusable command-submission
primitive, not a false claim that translated CPU code drives a game renderer.

## Implemented changes

### Reusable Metal frame renderer

`MetalFrameRenderer` in `arcane-platform/src/metal_backend.rs` owns:

- one real `MTLCommandQueue`;
- one shared RGBA8 render target;
- one 24-byte shared position buffer;
- one 16-byte shared colour buffer;
- the backend's cached render pipeline.

`MetalFrameRenderer::new` allocates those resources once. `render` reuses them for every frame.
`stats()` counts successful constructor allocations, submissions, waits, readbacks and CPU-side
phase timings. The renderer retains its `Arc<MetalBackend>`, and its `Drop` implementation waits for
a pending command buffer before native resources are released. The one-shot
`MetalBackend::render_triangle` remains unchanged as the compatibility and correctness reference.

### Safe submit/wait split

`submit` commits one frame without waiting. `wait` waits for that exact command buffer, checks the
real Metal status and then reads pixels. At most one frame may be in flight:

- a second `submit` before `wait` is refused before shared buffers are touched;
- `wait` with no pending frame is refused;
- a failed wait consumes the pending handle, so no uncollectable command buffer remains.

This permits CPU work between submission and wait without early target reuse.

### Readback-free completion

`render_without_readback` and `wait_without_readback` complete the same GPU pass without copying the
target to the CPU. They check real `Completed` status and increment `frames`, `waits` and `wait_ns`,
but not `readbacks` or `readback_ns`. This is the correct path when the caller does not need pixels;
it is not used to skip correctness checks in tests.

### D3D12 no-work submission

`D3D12CommandQueueExecuteCommandLists` now treats these as true no-ops:

- `count == 0` (including a null list array);
- one or more closed command lists with zero recorded commands.

The call returns success, records `last_queue_submission = "NoWork"`, does not call
`submit_empty`, does not increment the per-queue or global submission count, and leaves
`last_submission` untouched. Non-empty recorded lists still return `E_NOTIMPL` before any Metal
work. The queue probe now verifies that the no-work call leaves zero native work, then submits a
real blit fill and verifies its bytes.

### Benchmark command

`arcane gpu-bench` measures:

- the unchanged one-shot path;
- the reusable path with full readback;
- the reusable path without readback.

Each reusable path is timed in an alternating loop with its own paired one-shot baseline. This
reduces order, cache and thermal bias. The `readback_free` JSON object includes its own paired
`one_shot` baseline. The command checks pixel equality before timing, validates
allocator/submission/wait/readback counters, and prints one JSON object. It is an offscreen probe.
Its values are not game FPS, 1% lows, GPU utilisation or compatibility results.

## Correctness and regression tests

| Check | Result |
| --- | --- |
| `cargo test -p arcane-platform --lib` | **42 passed, 0 failed** |
| `cargo test -p arcane-xbox --lib` | **262 passed, 0 failed** |
| `cargo clippy -p arcane-platform --all-targets -- -D warnings` | passed |
| `cargo clippy -p arcane-xbox --all-targets -- -D warnings` | passed |
| `cargo clippy -p arcane --all-targets -- -D warnings` | passed |
| `cargo fmt --all --check` | passed |
| `cargo run --release -p arcane -- gpu-bench --frames 300 --width 64 --height 64` | passed |
| `cargo run --release -p arcane -- gpu-bench --frames 60 --width 1280 --height 720` | passed |

Graphics tests cover:

- reusable output is pixel-identical to the one-shot render for the same input;
- 32 repeated frames keep one target, two buffers and one queue, and do not recompile the pipeline;
- one-frame-in-flight refusal and missing-wait refusal;
- no-readback completion, unchanged readback count and safe target reuse;
- two independent renderers submitting from two threads;
- invalid sizes;
- D3D12 zero-work calls create no native work and do not advance counters;
- D3D12 closed empty lists behave the same, while a real blit fill still increments once;
- all existing Metal buffer, texture, compute, fence, queue-order and D3D12 tests.

These tests prove the primitive paths, not a playable game. No signed game or game command stream is
available.

## Before-and-after measurements

Release build, Apple M3, 3 warmup frames. Times are per offscreen frame. The one-shot path is the
before path. "Reusable" uses one queue, one target and two buffers for every frame. These are
representative runs; p99 varies with host scheduling and OS activity, so p50/p95 are the stable
comparison.

### 64x64 triangle, 300 timed frames

| Path | p50 | p95 | p99 | Mean |
| --- | ---: | ---: | ---: | ---: |
| One-shot, reusable pair | 519.2 µs | 2.327 ms | 2.831 ms | 711.1 µs |
| Reusable, with readback | 277.4 µs | 451.4 µs | 2.562 ms | 344.1 µs |
| One-shot, readback-free pair | 664.3 µs | 2.638 ms | 3.041 ms | 837.7 µs |
| Reusable, no readback | 270.5 µs | 966.0 µs | 2.532 ms | 350.2 µs |

Reusable phase means: submit **8.5 µs**, wait **332.0 µs**, readback **3.4 µs**. The reusable
with-readback p50 latency ratio is **1.87×** against its paired one-shot (519.2 vs 277.4 µs); the
mean ratio is **2.07×**. The readback-free p50 ratio is **2.46×** against its paired baseline. The
two one-shot baselines differ because of run variance. At this size readback is only 3.4 µs, so the
two reusable p50s are close (277 vs 270 µs), as expected.

### 1280x720 triangle, 60 timed frames

| Path | p50 | p95 | p99 | Mean |
| --- | ---: | ---: | ---: | ---: |
| One-shot, reusable pair | 1.273 ms | 2.616 ms | 2.974 ms | 1.435 ms |
| Reusable, with readback | 0.836 ms | 2.576 ms | 3.100 ms | 1.030 ms |
| One-shot, readback-free pair | 1.251 ms | 2.812 ms | 3.256 ms | 1.483 ms |
| Reusable, no readback | 0.339 ms | 1.069 ms | 2.063 ms | 0.464 ms |

Reusable phase means with readback: submit **11.0 µs**, wait **534.5 µs**, readback **484.1 µs**.
Without readback: submit **11.7 µs**, wait **452.3 µs**. The with-readback p50 latency ratio is
**1.52×** against its paired one-shot (1.273 vs 0.836 ms); the mean ratio is **1.39×**. The
readback-free p50 ratio is **3.69×** against its paired baseline (1.251 vs 0.339 ms); the mean ratio
is **3.20×**. Without readback, p50 is **2.47×** smaller than the with-readback path. The p95/p99 are
lower too on this run, but a single synthetic run is not a frame-time guarantee.

The allocation counters are incremented at each successful constructor allocation: **1 target,
2 buffers, 1 queue** for the whole run. The one-shot path allocates a new target, two buffers and a
queue per call by construction. At 1280x720 the shared target is **3.52 MiB**; each requested
readback also allocates a **3.52 MiB** pixel vector. At 64x64 both are **16 KiB**. The reusable
renderer does not grow these resources over 300 frames.

## Bottleneck analysis

- At 64x64, synchronous GPU completion is the dominant cost. Readback is only about 3 µs.
- At 1280x720, the full CPU readback is the largest cost in the reusable path, about 484 µs. Removing
  it reduces p50 from 0.836 ms to 0.339 ms.
- Command submission and encoding are small: about 8–12 µs per frame. The allocation reuse removes
  repeated native resource creation, not the GPU wait.
- Empty D3D12 submissions had a pure synchronisation cost and now do no native work.
- No game workload reaches this path. No game can be classified as CPU-bound, GPU-bound or
  translation-bound from these probes. A GPU-bound game must not be described as CPU-limited.

## Window presenter (added after Part 9)

`arcane-platform/src/presenter.rs` adds a reusable `MetalPresenter` over the backend's `MTLDevice`:

- an AppKit `NSWindow`/`NSView` hosting a resizable `CAMetalLayer` (`BGRA8Unorm`, optional vsync);
- two shared RGBA8 source textures, one fullscreen textured-triangle pipeline, one sampler and one
  command queue, all allocated once;
- at most two command buffers in flight; each frame uploads RGBA8 pixels, renders into the drawable,
  calls `presentDrawable`, and never reads back to the CPU;
- stats for submitted/presented/dropped frames, drawable misses, resizes, allocation counts and
  CPU upload/encode/wait timings. GPU time remains unreported because `metal` 0.29 lacks timestamps.

`arcane gpu-present [--frames N] [--width W] [--height H] [--no-vsync] [--title TEXT]` opens that
window and presents an animated synthetic test pattern, labelled `synthetic_frames: true` and
`game_frames: false`. `arcane run <elf> [--frames N] --present` connects the runtime's software
frames to the same presenter through `Engine::run_with_frame_sink`; those are ARCANE's software
bring-up frames, not guest game frames. `arcane xbox-start <title> --window` publishes each
successful guest `PresentX` frame to the main thread and presents it with
`MetalPresenter::present_frame`, which resizes the source textures to the frame dimensions; the
bounded check stays headless unless `--window` is passed. `MetalPresenterConfig::activate_application` defaults to
false so a host that already runs AppKit (such as the SwiftUI launcher) keeps its lifecycle; the
standalone CLI sets it true. These are real presented frame paths, not an FPS claim.

## Remaining limitations

- Guest command lists and general title-rendered frames do not yet reach the presenter. Xbox
  `PresentX` frames reach the window, but the presenter's synthetic test pattern and the runtime's
  software bring-up triangle are not game frames.
- No general D3D12 command-list lowering. Draw, render, copy and state methods on non-empty lists
  still return `E_NOTIMPL`.
- No AGC/PM4 command processor or general RDNA shader translation. The existing image-copy probe is
  one verified group.
- No Vulkan backend and no complete DirectX 11/12 backend.
- The runtime still uses `SoftwareGpu` and the interpreter. The ARM64 JIT is not connected to the
  graphics path.
- D3D12 release still uses a conservative global pending-submission check. Per-resource completion
  tracking is not implemented.
- The compute image-copy probe still allocates a uniform buffer and reads the full destination
  texture. It is a diagnostic path, not the main frame path.
- Average game FPS, 1% lows, frame-time consistency in a game, CPU utilisation, GPU utilisation,
  rendering latency and game compatibility remain unmeasured.

## Part 10 handoff

1. Connect general guest-produced RGBA8 frames to the existing `MetalPresenter` beyond the Xbox
   `PresentX` path (the runtime software-frame sink and `arcane run --present` are the bring-up
   path); add a real per-frame timestamp source and keep synthetic/software results separate from
   game FPS.
2. Lower real D3D12/AGC command lists: resource bindings, render passes, draws, copies, state cache
   and fence ownership. Replace the `E_NOTIMPL` boundary rather than bypass it.
3. Add per-resource completion tracking and a bounded frame ring. Do not reuse a target before its
   command buffer completes.
4. Connect the ARM64 JIT and guest render loop to the graphics submission boundary. Keep the
   interpreter and software GPU as fallbacks.
5. Add a game benchmark harness with frame capture, CPU/GPU timing and Metal GPU counters. Keep
   synthetic probe results separate from game FPS.
6. Test multithreaded rendering with shared resources, not only independent renderers.
7. Keep all unsupported API paths explicit. Do not add a fake backend or a silent success stub.

## Reproduction

```sh
cd elvora-launcher/rust
cargo test -p arcane-platform --lib
cargo test -p arcane-xbox --lib
cargo run --release -p arcane -- gpu-info
cargo run --release -p arcane -- gpu-triangle
cargo run --release -p arcane -- gpu-bench --frames 300 --width 64 --height 64
cargo run --release -p arcane -- gpu-bench --frames 60 --width 1280 --height 720
```

`gpu-bench` prints one JSON object. It does not present a frame.
