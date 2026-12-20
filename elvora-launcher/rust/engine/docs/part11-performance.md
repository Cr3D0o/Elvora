# Part 11 — Performance profiling and benchmarking

Status: the profiling infrastructure and repeatable reports are implemented. The native ARCANE path
still has **no presented game frame**, and there is **no equivalent x86-64 game workload under
Rosetta**. This report therefore contains synthetic offscreen and JIT evidence only. It does not
claim game FPS, game stutter reduction or Rosetta superiority.

Estimate announced before implementation: **12–20 engineer-days / 8–14 agent-hours** for the
infrastructure against available workloads. A real game and Rosetta comparison remain **40–80+
engineer-days**.

## Audited boundary

- The native `Engine` runs a one-shot guest in the interpreter, then produces deterministic software
  frames. It does not present a game frame.
- The real frame source in the launcher is VORTEX, logged as **five-second report windows**, not
  per-frame samples. A five-second window cannot produce a true per-frame 1% or 0.1% low.
- Offscreen Metal frames are real GPU work but not a game frame. The `metal` 0.29 wrapper has no
  typed GPU timestamp API, so the backend reads `GPUStartTime`/`GPUEndTime` from completed
  command buffers through Objective-C `msg_send!`. There is still no counter sampler, GPU
  utilisation counter or VRAM accounting.
- The JIT has synthetic translation/execution benchmarks. It is not wired into `Engine::run`.
- Rosetta is only an installation/relink option. There is no same-game, same-scene Rosetta run to
  compare with ARCANE.

## Implemented pieces

### Frame and bottleneck core

`arcane-runtime::performance` provides:

- `FrameBasis::{PerFrame, ReportWindow5s, SoftwareFrame, SyntheticFrame, Unknown}`;
- `FrameTimeSeries` with finite, positive samples only and a hard 1,000,000-sample bound;
- mean/minimum FPS, p50/p95/p99 frame time, nearest-rank 1% low, 0.1% low only at 10,000+ samples;
- variance, standard deviation, coefficient of variation, spikes over `2 × p50`, pacing mean
  absolute delta and jitter ratio;
- explicit reliability notes, including “not a game frame” and the 0.1% sample requirement;
- `BottleneckInputs::diagnose()` with measured shares and missing-metric output. The thresholds are:
  CPU translation 40%, CPU execution 60%, GPU 60%, shader compilation 20%, synchronization 50%,
  storage 50%, and explicit memory pressure. One cause above threshold wins; multiple causes are
  `Mixed`; insufficient evidence is `Unknown`.

`Engine::run_with_profile` times the existing deterministic software frame loop. It is labelled
`software-frame`. `Engine::run` is unchanged and takes no per-frame timer or sample allocation.

### JIT timing

`JitEngine` has opt-in `JitTimings` for decode/planning, translation, cache lookup, cache load,
publication/cache store, and total execution. Timing is off by default, so the normal path does not
read the clock. Register allocation is included in translation time; it is not separately measured.

### `arcane profile`

```sh
arcane profile frames [--frames <n>] [--width <n>] [--height <n>] [--json] [--overhead] [--no-readback]
arcane profile jit [--iterations <n>] [--optimization none|basic] [--adaptive] [--json]
arcane profile compare <before.json> <after.json> [--allow-config] [--json]
```

`frames` uses the reusable Metal frame renderer on an Apple-silicon Metal device. It performs
five warm-up frames, checks the centre pixel of the first measured frame against an independent
one-shot reference render in default mode, then times each measured frame.
By default the measured interval includes submit, completion wait and CPU readback into
one reusable `Vec<u8>`; `--no-readback` omits the CPU copy and still waits for GPU completion
(only the separate one-shot reference render is checked in that mode).
It records separate CPU submit/wait/readback nanoseconds and actual allocation/reuse counts
(target, buffer, queue, render pass, readback allocations and readback reuses). GPU execution
time is the mean of completed command-buffer `GPUStartTime`→`GPUEndTime` intervals over the
measured frames that report valid timestamps, with `gpu_timed_frames` and `measured_frames`
recording coverage and a reliability note when coverage is partial. When no frame reports valid
timestamps, GPU time stays `null` and `unavailable_reason` says why. A derived synchronization
wait (CPU wait minus GPU execution) is emitted only when every measured frame has a GPU
timestamp. GPU utilisation and VRAM remain **null** with a reason.

A `MetalFrameRenderer` keeps one owned render-pass descriptor, one target, one queue and one
staging buffer; `wait_into`/`render_into` reuse a caller buffer instead of allocating a new pixel
`Vec` each frame. `MetalPresenter` likewise keeps one owned render-pass descriptor and reports its
own GPU execution time and render-pass allocation count. `MetalBackend` trims its hot shader
cache when system memory pressure is reported.

`jit` runs `mov rax,5; add rax,3; ret` through the existing JIT. It measures one cold run, one
compile/hot run, 5,000 hot runs by default, and a paired timing-off/timing-on loop. It reports
compile-phase nanoseconds, hot execution nanoseconds, generated pages/bytes and the signed timing
overhead. Its `duration_ms` covers the whole suite, including cold execution, compilation and both
loops. `--adaptive` enables the opt-in Part 13 profile and adds an `adaptive` diagnostic object
with block profiles, level counters and one bounded maintenance result. The report still has
`presented_frame: false`, `claimable: false` and `fps: null`; the fixture is not a game workload.

`compare` checks schema, workload id and source, presented-frame flag, device, CPU brand,
architecture, macOS version, engine version, sampling basis, sample count, iteration count and
workload configuration. It returns descriptive deltas and sets `claimable: false`. `--allow-config`
permits an intentional variant comparison such as Basic versus None, but still does not make a
superiority claim. A missing field stays `null`; it is never zero-filled.

## Measurements

Hardware: Apple M3, release build, macOS 27.2.1, Elvora 0.1.0.

### Performance optimisation pass (2026-12-20)

256×256 offscreen target, 300 measured frames per run, one warm-up and three samples in
`benchmarks/xbox-runtime/results/2026-12-20-performance-optimisation.json`:

| Metric (median) | `profile-frames` | `profile-frames-noreadback` |
|---|---:|---:|
| Mean frame time | 0.380 ms | 0.346 ms |
| p50 / p95 frame time | 0.294 / 0.753 ms | 0.269 / 0.714 ms |
| Mean synthetic FPS | 2,629.808 | 2,889.263 |
| CPU submit | 8.285 µs | 8.787 µs |
| CPU completion wait | 345.319 µs | 337.222 µs |
| CPU readback | 28.954 µs | 0 (omitted) |
| GPU command-buffer execution | 74.293 µs | 73.330 µs |
| Process RSS | 18.89 MB | 18.43 MB |
| Peak footprint | 65.09 MB | 64.90 MB |
| Target / buffer / queue / render-pass allocations | 1 / 2 / 1 / 1 | 1 / 2 / 1 / 1 |
| Readback allocations / reuses | 1 / 304 | 0 / 0 |

GPU timestamps were valid for all 300 measured frames. Completion wait is about 91% of the mean
frame, while GPU execution is about 74 µs (20% of the frame), so the probe is classified as
**synchronization-bound** with real GPU execution reported separately. GPU execution is
`GPUEndTime − GPUStartTime` for the command buffer; it does not include queue latency or CPU
readback. The one readback allocation is reused for all 305 warm-up and measured frames.

Startup, loading and asset streaming were also recorded with one warm-up and three samples:

| Profile | Result (median) | Memory (max RSS / peak footprint) | Swap delta |
| --- | --- | ---: | ---: |
| `xbox-load` | load 80 ms | 135.23 / 128.24 MB | 0 MB |
| `xbox-map` | 0.05 s real | 193.95 / 188.40 MB | 0 MB |
| `xbox-start-50m` | 50M instructions in 5,502 ms; 8,807,649 instructions/s; probe 42 ms; Metal 35 ms; load 99 ms; total 5,676 ms | 232.42 / 222.54 MB | 0 MB |
| `asset-load` | 32 assets, 393,104 inflated bytes, 512 requests coalesced to 480, 0.03 s | 4.75 / 3.97 MB | 0 MB |

Memory stays within run-to-run noise of the saved pre-change records; no load or rendering
speedup is claimed. `total_ms` and throughput now include `probe_ms` and `metal_ms`, so the
startup throughput value is about 1–3% lower than the earlier load+execute-only total while
remaining above the 8,000,000 instructions/s floor. `xbox-start` prints `probe_ms` and
`metal_ms` on the `astrix:` line, and `xbox-load` prints `astrix:` when `--execute` is not
requested. System swap stayed at its 478.69 MB baseline before, during and after every sample.

### Earlier 64×64 offscreen Metal frame probe (CPU-only timing)

10,000 measured frames, 5 warm-up frames (before command-buffer GPU timestamps were added):

| Metric | Result |
|---|---:|
| Mean FPS (synthetic) | 2,677.00 |
| Minimum FPS | 121.09 |
| 1% low FPS | 335.41 |
| 0.1% low FPS | 267.67 |
| Mean frame time | 0.37355 ms |
| p50 / p95 / p99 frame time | 0.28067 / 0.91583 / 2.71846 ms |
| Standard deviation | 0.40142 ms |
| Coefficient of variation | 1.0746 |
| Spikes over 2 × p50 | 691 / 10,000 (6.91%) |
| Pacing mean absolute delta | 0.1563 ms |
| Pacing jitter ratio | 0.4185 |
| Duration | 3.7366 s |
| Process RSS | 39.55 MiB |
| CPU submit / wait / readback | 9.2 / 360.5 / 3.7 µs per frame |

The 0.1% low now has exactly 10 slow samples, so it is reported but remains weak evidence.

Three repeat runs of 300 frames produced mean FPS **2,760.83 / 2,762.18 / 2,774.73** and p50 frame
time **0.27479 / 0.27125 / 0.27167 ms**. The spread is under 0.6% in mean FPS and under 1.4% in p50.
A same-configuration comparison reported mean FPS +7.23%, p50 +0.15% and 1% low +1.41%; the mean FPS
move is an example of why synthetic repeatability is not a game claim.

### JIT synthetic block

5,000 hot runs, Basic optimization, timed loop:

| Metric | Result |
|---|---:|
| Cold decode/planning | 36.25 µs |
| Translation | 46.46 µs |
| Page publication/cache store | 5.67 µs |
| Compile-and-first-hot execution | 148.04 µs |
| Hot execution per run | 118.66 ns |
| Timed loop per execution | 173.15 ns |
| Untimed loop per execution | 138.34 ns |
| Signed timing overhead | +34 ns/run |
| Generated code | 244 bytes, 1 page |
| Reserved virtual bytes | 16,384 |
| Persistent cache | absent; hit/miss unavailable |
| Process RSS | 6.27 MiB |

The timed loop’s clock reads added **34 ns per JIT run** in this sample. Timing is opt-in, so the
normal path avoids that cost; enabled timing is not claimed to be free. The optimization-`None`
variant measured 110.49 ns hot and 160.25 ns timed, versus Basic at 118.66 ns hot and 173.15 ns
timed. The comparison marks `config_changed: true` and `claimable: false`; the tiny block and run
noise are not enough evidence to call Basic faster or slower.

Three separate 5,000-run samples measured hot execution **110.58 / 98.10 / 103.43 ns**, timed
execution **161.84 / 143.49 / 151.58 ns**, and signed overhead **36 / 26 / 28 ns/run**. The spread
is about 11%, so these are descriptive engineering measurements, not statistical claims.

### Profiler overhead

The frame `--overhead` mode ran the same 300-frame workload with and without per-frame `Instant` and
series capture. One paired run measured 113.34 ms profiled versus 111.34 ms unprofiled, a signed
delta of **+6.67 µs/frame**. A prior paired run measured −5.58 µs/frame. The sign changed because
run-to-run frame noise was larger than the capture cost in these samples. No “low overhead” or
speedup claim is made from either pair.

The JIT timing-off/on comparison is a controlled same-process pair. It showed **−11 to +36 ns** per
hot run across the collected samples; the sign changed with run noise. Timing is opt-in, so the
normal path avoids this cost. This is instrumentation overhead, not game profiling overhead.

## Bottleneck results

- The 2026-12-20 256×256 offscreen probe is classified as **synchronization-bound**: completion
  wait is 90% of the mean frame, while separately measured GPU execution is 75 µs (20%). CPU
  submit plus readback is about 10%, below the 60% CPU-execution threshold. The result still
  describes an offscreen synthetic triangle, not a game frame.
- GPU utilisation, per-pass GPU breakdown and shader compilation time remain missing, so a
  utilisation-based GPU-bound diagnosis is not possible; command-buffer execution time and
  derived synchronization wait are now measured.
- The JIT report returns **unknown**: it has CPU phase evidence but no frame time and no
  GPU/synchronization evidence.
- No real game bottleneck is classified.

## Tests

- `cargo test -p arcane-platform`: **98 passed**; includes GPU timestamp validation,
  reusable readback/render-pass allocation tests and pressure trim of the hot shader cache.
- `cargo test -p arcane-runtime performance`: **12 passed**; includes `PhaseStats` validation,
  percentiles and empty/negative/non-finite rejection.
- `cargo test -p arcane profile::tests`: **9 passed**; includes separate GPU timing, `--no-readback`
  and JSON schema options. `metrics::tests`: **2 passed**; `total_ms` includes probe and Metal
  phases.
- `cargo test -p arcane-xbox memory_pressure`: **1 passed**; the device-state test covers pressure
  cache clearing and paused caching until normal pressure returns.
- `cargo clippy -p arcane -p arcane-platform -p arcane-runtime -p arcane-xbox --all-targets -- -D warnings`: passed.
- Release build of `arcane` and `xbox-assets`: passed.
- `arcane profile frames --frames 5 --width 64 --height 64 --json` and the same with
  `--no-readback`: passed, with GPU timestamps reported as available.
- `arcane gpu-bench --frames 120 --width 256 --height 256`: passed; reusable and readback-free
  loops kept target/buffer/queue/render-pass allocations at 1/2/1/1 and reported GPU time.
- `python3 benchmarks/xbox-runtime/measure.py`: seven profiles, one warm-up and three samples,
  saved to `benchmarks/xbox-runtime/results/2026-12-20-performance-optimisation.json`.
- `measure.py --check` accepts both older saved records and the new record; render checks enforce
  readback, allocation/reuse and GPU-timestamp invariants, and `--profiles` limits a check to the
  selected profiles.
- Prior measurements in this document were recorded before this pass; earlier workspace and
  Swift test results remain in the repository history.

## Missing metrics and limitations

- No presented game frame. Average FPS, minimum FPS, 1% low, 0.1% low, spikes and pacing above are
  synthetic offscreen results.
- VORTEX data remains five-second report windows. Its 1% low is not a per-frame 1% low.
- No Rosetta run. `rosetta.available` is false and no number is fabricated.
- No GPU utilisation, per-pass GPU breakdown, VRAM or Metal counter sampling. Command-buffer
  `GPUStartTime`/`GPUEndTime` execution time is available on this Metal device and is reported
  separately; CPU `wait_ns` includes queue latency and is not GPU time.
- No separate register-allocation, SIMD execution, thread-scheduling or allocator timing. Register
  allocation is inside translation; the others are absent.
- The JIT fixture has no persistent cache, so cached-versus-uncached comparison is not exposed.
- `profile frames` does not hook the Metal presenter, a game command list or the VORTEX process;
  `gpu-present` reports its own CPU upload/encode/wait counters plus GPU time and render-pass
  allocations separately. Presented game frames remain unmeasured.
- The comparison is descriptive; it has no bootstrap interval and never produces a superiority
  verdict. It refuses different sample/iteration counts, CPU brands, architectures and engine
  versions; a default 300-frame synthetic run is also shorter than five seconds, so it is marked as
  short for pacing comparisons.
- Process RSS is a process-level sample from `ps`, not GPU or guest memory.

## Part 12 handoff

1. Hook the native `MetalPresenter` and a real per-frame timestamp source into the profiler; keep a
   synthetic basis distinct from a presented game frame.
2. Add a supported VORTEX frame trace or per-frame hook so 1%/0.1% lows have per-frame evidence.
3. Add Metal counter sampling for utilisation and per-pass breakdown; keep command-buffer GPU
   execution time separate and never infer GPU time from CPU wait.
4. Run identical game, scene, settings and build on ARCANE and Rosetta; only then publish a
   comparison with intervals.
5. Add cached-versus-uncached and Basic-versus-None suites to the JIT report, with repeated runs and
   variance.
6. Add per-thread CPU and allocation counters only if their overhead is measured and acceptable.

## Reproduction

```sh
cd elvora-launcher/rust
cargo test --workspace
cargo run --release -p arcane -- profile frames --frames 10000 --json
cargo run --release -p arcane -- profile frames --frames 300 --no-readback --json
cargo run --release -p arcane -- profile frames --frames 300 --overhead --json
cargo run --release -p arcane -- gpu-bench --frames 120 --width 256 --height 256
cargo run --release -p arcane -- profile jit --iterations 5000 --json
cargo run --release -p arcane -- profile jit --iterations 5000 --optimization none --json
cargo run --release -p arcane -- profile compare before.json after.json --json
```

No game file is read or written by these commands.
