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
- Offscreen Metal frames are real GPU work but not a game frame. `metal` 0.29 exposes no
  `GPUStartTime`/`GPUEndTime` and there is no counter sampler or VRAM accounting.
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
arcane profile frames [--frames <n>] [--width <n>] [--height <n>] [--json] [--overhead]
arcane profile jit [--iterations <n>] [--optimization none|basic] [--adaptive] [--json]
arcane profile compare <before.json> <after.json> [--allow-config] [--json]
```

`frames` uses the real reusable Metal frame renderer on an Apple-silicon Metal device. It performs
five warm-up frames, one reference correctness render, then times each measured frame including
submit, completion wait and CPU readback. It records submit/wait/readback nanoseconds and actual
allocation counts. GPU execution time, utilisation and VRAM are **null** with a reason.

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

Hardware: Apple M3, 64×64 offscreen target, release build, macOS 27.2.1, Elvora 0.1.0.

### Offscreen Metal frame probe

10,000 measured frames, 5 warm-up frames:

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

- The offscreen Metal probe returns **unknown**, not synchronization-bound. The synchronous
  completion wait is 0.360 ms of the 0.374 ms frame (96.5%), but `metal` 0.29 has no GPU timestamp,
  so the probe cannot separate synchronization from GPU execution. The wait is reported as an
  observation only. CPU submit plus readback is 3.5%, below the 60% CPU-execution threshold. The
  table above is one 10,000-frame run; repeat runs stay in the same range.
- GPU execution time, GPU utilisation and shader compilation time are missing, so a GPU-bound
  diagnosis is not possible.
- The JIT report correctly returns **unknown**: it has CPU phase evidence but no frame time and no
  GPU/synchronization evidence.
- No real game bottleneck is classified.

## Tests

- `arcane-runtime --lib`: **16 passed**.
- `arcane --lib`/CLI tests: **33 passed**, including option bounds, null GPU fields, 0.1% refusal,
  comparison gates for sample/iteration counts, CPU identity and engine version, and the real JIT
  fixture.
- `arcane-cpu --lib`: **289 passed, 13 ignored**; the 13 are release benchmark probes.
- `arcane-platform --lib`: **66 passed**.
- `cargo test --workspace`: passed.
- `cargo clippy -p arcane-platform -p arcane-xbox -p arcane-runtime -p arcane-cpu -p arcane --all-targets -- -D warnings`: passed.
- `cargo fmt --all --check`: passed.
- `arcane profile frames --frames 20 --json`: passed and produced a schema-valid report.
- `arcane profile jit --iterations 1000 --json`: passed and returned `rax=8`.
- `arcane profile compare` compatible frame and JIT reports: passed; mismatched workloads and
  configurations are refused unless `--allow-config` is explicit.
- `swift test --filter PerformanceLabTests` and `swift test --filter VXLiveStatsTests`: passed. The
  Swift performance model and five-second VX-window tests were not changed.

## Missing metrics and limitations

- No presented game frame. Average FPS, minimum FPS, 1% low, 0.1% low, spikes and pacing above are
  synthetic offscreen results.
- VORTEX data remains five-second report windows. Its 1% low is not a per-frame 1% low.
- No Rosetta run. `rosetta.available` is false and no number is fabricated.
- No GPU timestamps, utilisation, VRAM or Metal counter sampling; `metal` 0.29 lacks the timestamp
  API. CPU `wait_ns` is not GPU time.
- No separate register-allocation, SIMD execution, thread-scheduling or allocator timing. Register
  allocation is inside translation; the others are absent.
- The JIT fixture has no persistent cache, so cached-versus-uncached comparison is not exposed.
- The profiler does not yet hook the Metal presenter, a game command list or the VORTEX process;
  `gpu-present` reports its own CPU upload/encode/wait counters separately.
- The comparison is descriptive; it has no bootstrap interval and never produces a superiority
  verdict. It refuses different sample/iteration counts, CPU brands, architectures and engine
  versions; a default 300-frame synthetic run is also shorter than five seconds, so it is marked as
  short for pacing comparisons.
- Process RSS is a process-level sample from `ps`, not GPU or guest memory.

## Part 12 handoff

1. Hook the native `MetalPresenter` and a real per-frame timestamp source into the profiler; keep a
   synthetic basis distinct from a presented game frame.
2. Add a supported VORTEX frame trace or per-frame hook so 1%/0.1% lows have per-frame evidence.
3. Add Metal counter sampling and, if the wrapper permits, command-buffer GPU time; never infer
   GPU time from CPU wait.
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
cargo run --release -p arcane -- profile frames --frames 300 --overhead --json
cargo run --release -p arcane -- profile jit --iterations 5000 --json
cargo run --release -p arcane -- profile jit --iterations 5000 --optimization none --json
cargo run --release -p arcane -- profile compare before.json after.json --json
```

No game file is read or written by these commands.
