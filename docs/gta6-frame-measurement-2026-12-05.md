# GTA VI frame measurement — 2026-12-05

> **Naming note (2026-12-07):** the Xbox layer formerly called **VX** is now **VORTEX**
> (Virtualized Orchestration Runtime for Translated EXecution). This measured report keeps the
> name used at the time; code identifiers, environment variables and cache paths are unchanged.

This report records what the real Xbox GTA VI package did when Elvora ran it through VX on this
machine, and what ARCANE's bounded start measured on the same machine. It does not claim gameplay
FPS for either engine. Every number below comes from a run that happened; nothing is modelled or
estimated.

**Result: no engine improvement was found or shipped in this scene.** This report records the
measurement, the one candidate that was tested, and why every route to a higher steady frame rate
is blocked. `performance frames` is the instrument it was measured with, not the result.

## Setup

| | |
| --- | --- |
| Title | `/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe` (real dump, `Game/` holds `appdata0.rpf`) |
| VX runtime | VIctory at `/Users/kanishk/Documents/VIctory-macOS`, Wine 11.0, D3DMetal 4.0b3 |
| Machine | Apple M3, 8 GB unified memory |
| Console | `series-s` |
| Scene | boot into the title's loading/menu scene, 11 draws/frame; no gameplay was loaded |
| Stop | `VICTORY_QUIT_FILE`, graceful exit (`audio streams closed ... exiting with 0`) |

Run shape:

```sh
cd /Users/kanishk/Documents/VIctory-macOS
VICTORY_QUIT_FILE=<file> tools/macos/victory.sh run /tmp/gta6-stage.Itb9ZN/game_scarlett_master.exe \
  --console series-s --execute > <log> 2>&1
```

## Why 30 fps is this scene's ceiling

The runtime's frame clock is set by the title, not by a default:

```text
INFO victory_gpu::frame: frame interval interval=33.333ms
```

`set_interval` maps a requested `0` to one sixtieth of a second and otherwise honours the title's
microsecond value (`crates/victory-gpu/src/frame.rs`). The line above carries no `frame interval
override`, and that override exists only in `--features diagnostics` builds
(`crates/victory-gpu/src/frame.rs:65`, `:313-318`). GTA VI asked for 33,333 µs, so the scene is
paced at 30 fps before any Elvora setting is involved.

The frames are not GPU-bound either: median GPU time was 7.9 ms (checkout) and 9.0 ms (optimised)
of each 33.3 ms frame, and the scene submits 11 draws/frame. The remaining time is consistent with
the title waiting on its own 33,333 µs interval; the log does not label that wait separately.

**Consequence:** no supported VX profile or environment flag can raise this scene's frame rate.
The runtime does contain a diagnostics-only interval override (`VICTORY_FRAME_HZ`); it substitutes
the title's cadence, changes game timing and is neither used nor shipped. Raising the rate
legitimately would require the title to request a shorter interval.

## Measured A/B

Both runs used the same flat stage, console, executable and stop mechanism. Frames were read from
the runtime's own host report with `elvora performance frames <log>`, which drops the first five
frames by default and reports nearest-rank percentiles over the rest. The drop count is an option,
so every cut below is reproducible with the shipped command.

### Default warm-up: first 5 frames dropped

| | checkout (default) | optimised (`VX_PERFORMANCE_MODE=optimised`) |
| --- | --- | --- |
| Frame lines in the log | 20 | 9 |
| Measured frames | 15 | 4 |
| p50 frame time | 33.30 ms | 33.30 ms |
| p95 frame time | 34.50 ms | 33.60 ms |
| Max frame time | 34.50 ms | 33.60 ms |
| Median GPU time | 7.9 ms | 9.0 ms |
| Draws/frame | 11 | 11 |
| Median FPS | 30.0 | 30.0 |
| FSR4 config-mismatch lines | 1 | 0 |
| `shader does not translate` warnings | 2 | 2 |

### Two startup frames, then a steady band

Read in order, each log has two slow frames at the start. The default log's slower frame is the
first (53.7 ms against 47.1 ms); the optimised log's is the second (60.4 ms against 47.3 ms):

| Position | checkout (default) | optimised |
| --- | --- | --- |
| Frame 1 | 53.7 ms | 47.3 ms |
| Frame 2 | 47.1 ms | 60.4 ms |
| Frames 3 onward | 33.3–34.5 ms | 33.3–33.6 ms |

That is why the one-frame cut reports p95 47.10 ms (default) and 60.40 ms (optimised): at that cut
the 95th percentile *is* frame 2. Dropping both startup frames instead gives:

| | checkout (default) | optimised |
| --- | --- | --- |
| Measured frames | 18 | 7 |
| p50 frame time | 33.30 ms | 33.30 ms |
| p95 frame time | 34.50 ms | 33.60 ms |
| Max frame time | 34.50 ms | 33.60 ms |

The candidate's steady band is 0.9 ms narrower here, which is not a profile effect: 18 and 7 frames
in a present-capped scene cannot separate two runtimes, and the candidate's median GPU time is
higher (9.0 ms against 7.9 ms). With no warm-up at all the p50 is 33.40 ms (checkout) and 33.50 ms
(optimised), and the maxima are 53.70 ms and 60.40 ms — frames 1 and 2.

**All three cuts are published because the choice changes the story.** The same logs report p95
34.50 / 33.60 ms after five frames, and 47.10 / 60.40 ms after one: that is the warm-up policy
talking, not the runtime. The first two frames are start-up frames, not steady state. Their
preparing and GPU shares are 8.2, 15.0, 10.1 and 29.4 ms (default frames 1–2, then optimised
frames 1–2), so the two logs' spikes do
not have the same shape: the default log's 53.7 and 47.1 ms frames carry only 8.2 and 15.0 ms of
reported work, while the optimised 60.4 ms frame is 29.4 ms, of which 27.3 ms is GPU time. The
runtime also reports 463 title pipelines still being made at frame 1 (338 at frame 2; 393 and 351
in the optimised log). The log does not split the remainder by phase, so this report does not
attribute the spike; that is why the shipped command defaults to five frames.

The candidate is not a measured frame-time improvement. What it demonstrably does in this scene is
remove the FSR4 config-mismatch line without changing the 30 fps ceiling. It stays opt-in; VX
still launches on the untouched checkout unless `VX_PERFORMANCE_MODE=optimised` is explicit.

Four to twenty frames in a present-capped scene are in any case not evidence of a gameplay FPS
gain, and no such claim is made.

### Reproducing each cut

```sh
elvora performance frames <log>              # five-frame warm-up
elvora performance frames <log> --warmup 2   # drops both startup frames
elvora performance frames <log> --warmup 1   # keeps the second startup frame
elvora performance frames <log> --warmup 0   # every frame the runtime printed
```

A log with frame lines but nothing measurable left after the warm-up is refused with its line
count instead of being reported as a log without frames; `--warmup 0` includes the earlier frames.
Frame lines without a positive frame time are counted separately and never enter the percentiles.

## ARCANE measured throughput (no FPS claim)

`xbox-start` now prints the same `astrix:` metrics line as `xbox-load`, so a bounded start's cost
is measured rather than inferred. That formatter divides instructions by the measured
load + install + TLS + execute phases (Metal initialisation and the guest stack allocation are
outside that sum, so it is not the command's wall time); the execute-only rate is derived from the
same line's `execute_ms` and is listed separately so the two are not confused. Three runs of the
committed baseline, on the real title:

| Budget | Execute time | Execute-only rate | `astrix:` printed rate (total time) | Stop |
| --- | --- | --- | --- | --- |
| 20,000,000 | 8.925 / 9.105 / 9.257 s | 2,240,896 / 2,196,595 / 2,160,527 instr/s | 2,170,831 / 2,147,453 / 2,137,002 instr/s | budget reached |
| 290,000,000 | 59.833 s | 4,846,824 instr/s | 4,837,597 instr/s (59.947 s) | budget reached |

The 20 M spread is 3.7% across three runs. The 290 M run is more than twice the 20 M rate, and the
two are not like-for-like: the 20 M runs stop at `H GFX: BLOCKED` before the guest creates the
D3D12.X device, while the 290 M run reaches it (`H GFX: PARTIAL`, slots 78/79) and executes a
different stretch of the program. Only the order of magnitude is stable, and no single run is
quoted as "the" speed.

The 290 M run still ends at the same boundary:

```text
H GFX: PARTIAL — genuine Metal-backed D3D12.X device created (1 call(s), ... "Apple M3");
           unsupported slots [78, 79]; queues created=5 live=5 submissions=0
J RENDER: BLOCKED — depends on H and a presented frame; 0 frame(s)
K START: STOPPED — instruction budget 290000000 reached ...; 0 frame(s)
```

ARCANE has no swap chain and no presenter, so it produces 0 frames. There is no FPS to improve on
this path yet, and none is claimed.

### Tried and rejected

Hoisting the interpreter's loop-invariant budget and trace-window reads out of
`execute_state`'s per-instruction loop measured **no gain**: 9.54 / 9.49 / 9.49 s user time over
three 20 M runs against 9.37 / 9.44 / 9.44 s for the unmodified binary. The change was reverted
rather than shipped as an unmeasured "optimisation".

## What heavy games try for steady frames, and what applies here

Researched after the measurement, to check that no proven technique had been skipped. Each row says
what the technique actually fixes and its verdict for this run.

| Technique | What it fixes | Verdict here | Source |
| --- | --- | --- | --- |
| Engine frame limiter / console frame interval | Sets delivery cadence; it is a cap, not a target | **This is the cap.** The title called the runtime's frame-interval API with 33,333 µs; nothing downstream can shorten it | [UE console variables (`t.MaxFPS`)](https://dev.epicgames.com/documentation/unreal-engine/unreal-engine-console-variables-reference), [UE performance overview](https://dev.epicgames.com/documentation/en-us/unreal-engine/performance-and-profiling-overview?application_version=4.27) |
| Vsync / Present interval | Tearing and phase alignment; DXGI takes a vertical-blank count, never milliseconds | Irrelevant to this cap: this log's 33.333 ms clock is installed by the console frame-interval method, not by a swapchain `Present` call, so there is no `SyncInterval` here to change | [`IDXGISwapChain::Present`](https://learn.microsoft.com/en-us/windows/win32/api/dxgi/nf-dxgi-idxgiswapchain-present) |
| Max frame latency, buffer count, tearing, `displaySyncEnabled` | Input latency and CPU/GPU overlap | Cannot shorten a wait the title itself performs | [DXGI 1.3 low-latency swap chains](https://learn.microsoft.com/en-us/windows/uwp/gaming/reduce-latency-with-dxgi-1-3-swap-chains), [`CAMetalLayer.displaySyncEnabled`](https://developer.apple.com/documentation/quartzcore/cametallayer/displaysyncenabled) |
| PSO precompilation and pipeline caches | First-use compilation hitches, not average FPS | Hitches only. This run's early frames report 463 pipelines still being made and coincide with 47–60 ms startup frames; the log does not attribute the spike to them, and the measured steady frames are 11 draws. Worth keeping for world loads, not a lever on steady frame time | [D3D12 PSO cache sample](https://learn.microsoft.com/en-us/samples/microsoft/directx-graphics-samples/d3d12-pipeline-state-cache-sample-win32), [UE PSO precaching](https://dev.epicgames.com/documentation/en-us/unreal-engine/pso-precaching-for-unreal-engine), [Khronos pipeline libraries](https://www.khronos.org/blog/reducing-draw-time-hitching-with-vk-ext-graphics-pipeline-library) |
| Async compute, async present, multithreaded submission | CPU-bound frame time and barrier lulls | The candidate profile already sets `VICTORY_ASYNC_SUBMIT`/`VICTORY_QUICK_SYNC`; the A/B shows no frame-time change in a scene with 11 draws | [Khronos async compute](https://docs.vulkan.org/samples/latest/samples/performance/async_compute/README.html), [NVIDIA command buffers](https://developer.nvidia.com/blog/advanced-api-performance-command-buffers) |
| Streaming and residency budgets (virtual texturing, DirectStorage) | Streaming stalls and pop-in; over-budget memory causes spikes | The real risk in the world on 8 GB unified memory. It produces stutter, not a different cap | [D3D12 residency](https://learn.microsoft.com/en-us/windows/win32/direct3d12/residency), [Digital Foundry on 8 GB cards](https://www.digitalfoundry.net/articles/digitalfoundry-2024-indiana-jones-and-the-great-circle-pc-impressive-performance-but-care-is-needed-with-8gb-graphics-cards) |
| Wine/Proton shader caches and sync primitives | Compile stutter and wineserver overhead | VX already sets `WINEMSYNC`, `VICTORY_ASYNC_SUBMIT` and `VICTORY_QUICK_SYNC`; esync/fsync/ntsync are Linux kernel features and unavailable on macOS | [Proton README](https://github.com/ValveSoftware/Proton/blob/proton_11.0/README.md), [ntsync performance (LWN)](https://lwn.net/Articles/962325) |
| Port-side shader completeness and VRAM budgeting | Stutter from incomplete precompilation and mis-sized pools | Applies to the world scene; the two `shader does not translate` warnings are the local counterpart | [Digital Foundry port analysis](https://www.digitalfoundry.net/articles/digitalfoundry-2025-final-fantasy-7-rebirths-pc-port-has-promise-but-too-many-problems) |

**Result of the survey:** no technique on this list can raise a frame interval the title itself
requested. The ones that remain are hitch reducers for the world scene, which this 8 GB machine
cannot load safely. The runtime does contain a diagnostics-only interval override
(`VICTORY_FRAME_HZ`, compiled only under `--features diagnostics`); it substitutes the title's
cadence rather than improving it, changes game timing, and is therefore neither used nor shipped.

## Blocks

- **Gameplay FPS:** this 8 GB machine is below the memory range VIctory's testers document; a world
  load risks the memory-pressure stall reported upstream. Only the capped loading/menu scene was
  measured.
- **ARCANE frames:** the console frame clock (device slots 78–81: interval, schedule, wait,
  statistics) is refused from slot 78, the queue has no `PresentX`, and no presenter exists. The
  title never creates a swap chain; those are the next real boundary, not an FPS tuning problem.

## Reproduce

```sh
# VX frames, from a finished log (the drop count is an option)
elvora performance frames <log> --warmup 5

# ARCANE bounded start with its measured throughput line
elvora-launcher/rust/target/release/arcane xbox-start "/Volumes/T7 Shield/PS5/GTA6" --execute 20000000
```

## Rank 7 recheck

Rank 7 added cache and process guardrails, not a renderer change. A post-change bounded 60 s menu
run (four measured five-second report windows after five warm-up windows) reported p50 33.3 ms,
p95/p99/max 33.3 ms, 8.1 ms median GPU time, 11 draws, 8.79 s time-to-first-frame, 843 MB peak
RSS, 5,303 MB footprint and one pressure event. The earlier Rank 6 menu example was p50 33.80 ms,
p95/p99/max 34.00 ms, 7.5 ms GPU, 10.99 s TTFF, 971 MB RSS and 5,243 MB footprint. This is a
separate menu run, not an interleaved A/B; it is not evidence of a frame-time improvement or
regression. The title's own 33.333 ms interval remains the cap, and the untested world scene
remains the limit of this machine.
