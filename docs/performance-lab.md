# Performance lab: ARCANE and VORTEX

Elvora has two console identities:

- **ARCANE** owns PlayStation titles. The current PlayStation play path is the existing
  relinker/MoltenVK bundle; ARCANE's native renderer has no command-list/presenter frame yet.
- **VORTEX** manages Xbox sessions. VORTEX is Elvora's Xbox orchestration, caching and evidence layer;
  it drives the user's separate **VIctory** GPL process under Wine and Metal. No VIctory code is
  linked into `Elvora.app`. VORTEX does not execute guest code; the native engine remains ARCANE.

`VX` remains the internal code prefix and persisted key (`ConsoleEngine.vx`, `VXPlay`, panel IDs,
`VX_PERFORMANCE_MODE`), not the product name. The naming and comparison record is
[`vortex-engine-2026-12-07.md`](vortex-engine-2026-12-07.md).

The performance work is measurement-first. A launch flag, a model or a short menu sample is not a
performance result. The only claim this build makes is that the measurement and model layer
exists; **no FPS, frame-time, memory, CPU or GPU improvement is claimed** until a comparable real
GTA VI A/B run is recorded.

## What is implemented

`Sources/ElvoraCore/PerformanceLab.swift` contains:

- `PerformanceRun` (schema version 1), `PerformanceSample`, `PerformanceFingerprint` and
  `PerformanceSummary` with p50/p95/p99 frame time, mean FPS, 1% low, CPU/GPU time, memory/swap,
  cache hit rate, allocations/deallocations, pool reuse, duplicate data, async-load wait, generated
  frames, drops and scene cuts. Every sample has a seconds-since-start offset so warm-up can be
  excluded by the model rather than by hand.
- `PerformanceStore`, versioned JSON under Application Support (never in a game dump or `.Elvora`),
  with `importRun(from:)` for a JSON run produced by an external sampler. The store does not read
  the file again after the copy.
- `PerformanceLaunchLedger`, which writes the launch token before a runtime starts; an imported
  run carrying that VORTEX capture method (`vx-process-tree-ps`) is accepted only when its token
  is in this local ledger.
- `PerformanceLab.compare`, which takes three runs per side. It refuses a verdict for synthetic
  data, a changed build/scene/input/machine, mixed profiles, fewer than three runs, a run with
  fewer than 120 samples after warm-up, or the same profile on both sides.
- `AmdahlModel`, `CostModel`, `ComplexityModel`, `WorkloadModel`, `DependencyGraph`,
  `FramePacingModel`, `MemoryBudgetModel`, `CacheModel` and `VisibilityModel`.
- A 50-entry `PerformanceTechnique` catalogue, with a category and evidence gate for every item
  in the brief.

`Settings → Performance lab` reads the local store and shows the honest state: recorded runs (or
none), ARCANE's native frame path is diagnostic-only, and VORTEX's profile effect is measured only
in a present-capped menu scene (see `docs/gta6-frame-measurement-2026-12-05.md`).
`elvora performance list`, `performance compare`, `performance frames` and `performance import`
expose the same evidence from the CLI; import copies a JSON run produced by an external sampler
without changing its source.

`elvora performance frames <log>` reads the runtime's own host frame report out of a finished
VORTEX log (`N fps, M ms/frame (...)`, with its preparing and GPU shares), drops the configured
warm-up report windows (`--warmup <n>`, default five) and reports nearest-rank p50/p95/p99/min/max,
1%-low FPS, report-window standard deviation/CV, dropped draws, streaming counters, median
preparing time, GPU time and draws. Percentiles are over the runtime's five-second aggregate
windows, not presented frames; the basis is in every report.
It records nothing and refuses a log without a frame report; a log's numbers do not become a
claimable GTA VI run by themselves. A log whose frame lines are all inside the warm-up is refused
with its line count, not reported as a log without frames, and frame lines without a positive frame
time are counted in `unmeasurable_frames` instead of being dropped silently. A line that looks like
a frame report but loses a core field is counted in `unparsed_frame_lines` and named in the report.
The CLI launch probe (`performance play`) archives only when explicitly given `--record`; the GUI
Play action records its own evidence.

Rank 6 adds the unified evidence document and the scene/cache gates. The full format, panel/CLI
surfaces, example JSON and limitations are in
[`rank6-performance-evidence.md`](rank6-performance-evidence.md). In short: the GUI records each
launch's frame, pipeline, system, startup, cache/manifest, version and optimisation evidence;
`performance list --vx`, `performance inspect`, `performance compare --vx` and
`performance export` expose it; and a run without a recorded scene or cache state cannot enter a
profile comparison.

VORTEX also records a small **partial host capture** for each launch: once every six seconds it sums
the CPU% and resident memory of the shell/Wine/title process tree under the launch PID. It is
stored as `source = realOther`, `frameMetricsAvailable = false`, with the launch token as its
provenance. It is useful for spotting CPU or memory pressure, but it cannot produce an FPS claim
and is never compared as GTA VI frame data. The capture is skipped when no samples were taken.

## Technique coverage

The catalogue is exhaustive by enumeration and test: every brief item has one case, one category
and one gate. That does not mean every gated technique has an engine implementation. "Model" means
a pure, tested mathematical model exists.
"Sample field" means the value is part of the measurement schema. "Gated" means the technique
changes a running engine/renderer and is not claimed until a real frame path and real GTA VI
baseline exist.

| Category | Techniques | Current gate |
| --- | --- | --- |
| Mathematics | `amdahl`, `costModelling`, `complexity`, `workloadModelling`, `dependencyGraph` | Amdahl, cost, complexity, workload and dependency models |
| CPU / JIT | `instructionScheduling`, `registerAllocation`, `controlFlow`, `jitCost`, `translationVersusExecution`, `adaptiveOptimisation`, `corePartitioning`, `parallelAlgorithms`, `syncOverhead` | Gated; Amdahl, cost and dependency models are available, not an engine scheduler |
| GPU / graphics | `shaderDependencies`, `shaderInstructions`, `gpuScheduling`, `cpuToGPU`, `metalCompute`, `gpuOpticalFlow`, `motionEstimation`, `frameInterpolation` | Gated; no title shader/frame path |
| Frame generation | `opticalFlow`, `motionVectors`, `temporalInterpolation`, `motionConsistency`, `sceneCut`, `framePacing`, `latency` | Frame pacing/latency model; generation is host-side ASTRIX Vision only |
| Memory / resources | `memoryBudget`, `cacheEfficiency`, `allocation`, `pooling`, `duplicateData`, `diskReads`, `streamingComplexity`, `predictiveResources` | Budget/cache models; allocation, pool-reuse, duplicate and async-wait counters in the schema |
| World / streaming | `frustumCulling`, `occlusionCulling`, `lod`, `visibilityStreaming`, `asyncLoading`, `visibilityPriority` | Priority model; renderer work gated |
| Measurement | `cpuGpuProfiling`, `executionTime`, `memorySwap`, `shaderTranslation`, `cacheHitRate`, `benchmark`, `beforeAfter` | Schema and comparison gate; real GTA VI run required |

## Mathematical checks

- **Amdahl:** `speedup(width) = 1 / (s + (1-s)/width)`, with `s` clamped to 0…1; maximum speedup is
  `1/s`. A model can identify a ceiling, not prove a game improvement.
- **Cost:** per-run saving is `baseline - optimised`; break-even is
  `oneTimeCost / perRunSaving`. A JIT or shader translation with no positive saving has no
  break-even.
- **Dependency graph:** topological order, critical path and maximum ready width. A cycle is a
  hard error rather than a silently wrong schedule.
- **Frame pacing:** p99, jitter, a two-frame conservative latency estimate and a stability bound of
  p99 ≤ 1.5 × mean.
- **Memory:** `available = physical - reserved - GPU budget`; a working set either fits or it does
  not.
- **Cache:** effective latency from measured hit/miss rates.
- **Visibility:** a bounded priority from visibility, distance and screen area; it is a policy
  model, not a renderer implementation.

## Real GTA VI protocol

1. Use the same title build, stage path, machine, macOS version, scene and input fingerprint.
2. VORTEX now starts on its checkout-default profile: it leaves the checkout's environment untouched
   and records `checkout default` in its summary. The candidate is opt-in with
   `VX_PERFORMANCE_MODE=optimised`. The profile string is deliberately outside the fingerprint.
3. Warm up, then record at least 120 comparable samples per run; three runs per side is the
   minimum for a report.
4. Record CPU/GPU time, memory/swap, disk reads, shader-compile time and frame-pacing fields. Mark
   external-process or runtime-reported values as such; do not present them as launcher-measured
   GPU time.
5. Run `PerformanceLab.compare`. A verdict is `inconclusive` if the fingerprints differ, any run
   is not `realGTAVI`, provenance is missing or partial, either side has fewer than three runs, a
   run has fewer than 120 samples after warm-up, the profiles are mixed within a side, or both
   sides use the same profile.
6. Never call a menu, loading screen or host-side ASTRIX frame a gameplay result.

ARCANE's current PlayStation path cannot satisfy this protocol: it has no frame/presenter path, so
its renderer/JIT/culling/streaming entries remain gated. The native `xbox-start` diagnostic is an
instruction-budget probe, not a VORTEX performance run.

## Current evidence

| Item | Evidence |
| --- | --- |
| ARCANE native Xbox diagnostic | Bounded instruction budget and exact stop; no frame |
| VORTEX + VIctory external runtime | Real Account Picker frame on 2026-12-04 under VIctory/Wine; not produced by this profile |
| VORTEX checkout default | Menu/loading A/B on 2026-12-05: p50 33.30 ms, p95/max 34.50 ms after the two startup frames (53.7 and 47.1 ms); 30.0 fps ceiling set by the title's 33.333 ms interval |
| VORTEX candidate profile | Same capped scene: p50 33.30 ms, p95/max 33.60 ms after its two startup frames (47.3 and 60.4 ms), FSR4 config mismatch removed; opt-in, not a gameplay result |
| ASTRIX Vision | Host-side post-capture frame generation; menu/loading measurements only |
| Real GTA VI gameplay A/B | **None** |

Focused checks for 0.8.3: the VX-prefixed cache/play/performance suite passed 105/105, and the
full `swift test` run passed with 0 failures (the opt-in VX integration and CI-only window tests
were skipped). The cache report is read-only; the only write in the cache path is copying an existing
prefix's wide-store lists into the new identity, so fault tracking keeps its Rosetta lists.

The 8 GB M3 used for the earlier VORTEX check is below the memory range VIctory's testers document.
That makes it a setup/readiness machine, not a source of credible FPS claims.

## Rank 7: maintenance and guardrails

Rank 7 changed no renderer, frame generator or title asset. It made the existing warm and
prebuild paths fail closed and repeatable: scoped warm-ledger fingerprints, atomic manifest
recovery, child-owned heavy-job locks, a validated single-pack prebuild, pending-library seal
checks, a real wall-clock timeout, and evidence stores that reject corrupt/future JSON instead of
silently starting empty. The commands and failure cases are in
[`vx-warmup-2026-12-07.md`](vx-warmup-2026-12-07.md).

A post-change 60 s menu recording (identity `4718f482…`, cache state `recorded`, 4 measured report
windows after five warm-up windows) reported p50 33.3 ms, p95/p99/max 33.3 ms, 8.1 ms median GPU
time, 11 draws, no dropped draws, 8.79 s time-to-first-frame, 843 MB peak RSS, 5,303 MB peak
footprint, 2,533 MB peak system swap and one pressure event. The Rank 6 menu example on the same
M3 was p50 33.80 ms, p95/p99/max 34.00 ms, 7.5 ms GPU, 971 MB RSS, 5,243 MB footprint, 2,315 MB
swap and one pressure event. These are separate bounded menu runs, not an interleaved A/B: the
differences are within run-to-run noise and do not establish a frame-time or memory improvement.
There is still no five-run gameplay comparison.

A repeated warm on the vendored identity returned `made 0`, 0 current bad keys, no driver-cache
growth and 164 MB peak RSS; the first full warm of 769 keys used 432–539 MB and no pressure events.
A two-second timeout stopped a warm with exit 7, and a two-second timeout stopped a prebuild while
leaving its 424-byte host library and verified backup intact.
