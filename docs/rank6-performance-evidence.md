# Rank 6: unified VORTEX performance evidence

This is the measurement and reporting layer for Ranks 1–5. It does not add a new runtime
optimisation and it does not claim a GTA VI improvement. It turns the runtime's own reports and
the launcher's own process sampling into one reproducible document, then makes the comparison
rules refuse evidence that is not comparable.

## What a run records

### Frame performance

`VXFrameLog` parses the runtime's `N fps, M ms/frame (...), D draws/frame` report line. The runtime
prints one aggregate roughly every five seconds, so every percentile is over **5-second report
windows**, not presented frames. The summary now contains:

- report windows after warm-up, skipped warm-up windows and unmeasurable windows;
- p50, p95, p99, minimum, maximum and mean frame time;
- p50/p95/p99/mean FPS, and a 1%-low FPS from the slowest 1% of report windows;
- population standard deviation and coefficient of variation of the report-window averages;
- median preparing time, GPU time, draws and the optional copies/textures/copy-back MB counters;
- the runtime's dropped-draws-per-frame median/max/count and an explicitly derived estimated
  dropped-frame total;
- the measurement basis string, so a consumer cannot mistake these for per-frame samples.

A missing optional counter stays `nil`/`NSNull`. It is never filled with zero. A line the parser
cannot read is skipped; a log with no frame report is refused with its counts.

### Pipeline and cache performance

`VXPipelineEvidence` reads only the runtime's own lines, keeping each absent field `nil`:

- host pipelines made, loaded, started early, started when set and admitted when set;
- host library saved/loaded bytes, load duration, mapped state, entries created and distinct;
- title pipelines and shaders known from earlier runs;
- shader-cache hits and misses;
- warm and prebuild job duration, made/bad/refused/crashed/completed and built/loaded/already
  built/refused counts;
- first-use cold count, waits and wait time;
- ahead jobs started/completed/reused/skipped/pending/queue limit and ahead-ready first uses,
  remaining waits and wait time.

Warm and prebuild results are attached only when their manifest fingerprint equals the manifest
recorded immediately before launch. Their duration includes the job process's own startup, not a
sum of per-pipeline compile times; the document says so.

### System performance

`VXSystemEvidence` records the measured host process tree and memory state:

- peak resident MB, peak footprint MB, peak system swap used MB;
- memory pressure events, peak pressure level and memory sample count;
- mean and peak host CPU percent, with the CPU sample count;
- GPU utilisation only when a real sampler supplies it (the current runtime path does not, so it
  stays `nil` and a limitation says so);
- the runtime's median GPU time per report window;
- streaming counters: median copies, textures and copy-back MB per frame.

The exact Elvora version/build, macOS version, machine model, runtime log build, game build, cache
identity, runtime hash, runtime commit, runtime executable SHA-256, host and D3D12/Metal version are
stored in `VXRunVersions`. Missing values stay missing.

## Run context and archive

`VXRunContext` is the run's identity and evidence beside the compact A/B row:

- explicit `VXScene` (`gameplay`, `menu`, `loading`, `benchmark`, `other`, `unknown`);
- pre-launch cache snapshot and the exact pipeline manifest fingerprint;
- pipeline, startup, system, version, log-path, optimisation-switch and tuning-summary fields;
- the frame summary, raw report windows and limitations.

`VXEvidenceBaseline` is captured **before** the runtime starts. A cold first run cannot be
relabelled warm by the cache it just wrote. The full `VXEvidenceDocument` is written to
`~/Library/Application Support/Elvora/vx-evidence/vx-run-<UUID>.json` before the 100-run tuning
history is updated. If the archive fails, the raw samples stay in the tuning history rather than
being discarded. A run that is not clean is archived with a limitation and excluded from the A/B
history.

The JSON document format is `elvora.vx-performance-evidence`, schema version 1. It contains the
compact run, raw frame report windows, the exact basis, limitations and the run context. It never
contains a game executable, asset or cache file.

## A/B rules

- The interleaved profile A/B still needs five complete ten-minute runs per side. A run with fewer
  than 120 report windows or less than 600 s of wall clock cannot count.
- **Scene must be recorded and equal** on both sides. An unrecorded scene is not gameplay.
- **Cache state must be recorded and equal.** `cold`, `recorded`, `warm`, `partial` and `stale` are
  different workloads and are never pooled.
- Titles, runtime build markers, draw workload and switch sets remain gated exactly as before.
- Warm-up exclusion is configurable: the persisted default is five report windows (25 s), with
  panel choices for none, 12 (1 min) and 30 (2.5 min), and `performance frames --warmup <n>`. The
  report states the excluded count and the raw windows keep all reports.
- Single-lever A/B keeps its stricter one-switch attribution and also refuses a missing or mixed
  scene/cache state.
- `VXRunComparison` compares two individual runs descriptively. It shows p50/p95/p99/max, 1%-low,
  mean FPS, RSS, footprint and TTFF changes, scene and cache state, and every reason the pair is
  not comparable. It is never claimable: one pair cannot separate a change from noise.
- The verdict labels deliberately say "descriptive improvement/regression", not "proven".

## Elvora surfaces

Settings → Performance lab:

- scene picker for the next run (unrecorded stays unrecorded);
- warm-up exclusion picker;
- latest-run row with p50/p95/p99/max, 1%-low, report CV, dropped counter, system summary, TTFF,
  cache/manifest, pipeline counters, enabled optimisations and versions;
- latest two-run descriptive comparison and its reasons;
- **Export VORTEX evidence**, which writes the latest archived document.

CLI:

```sh
elvora performance list --vx [--detailed]
elvora performance inspect <run-id-or-prefix>
elvora performance compare <before-run-id> <after-run-id> --vx
elvora performance export <run-id-or-prefix> --file /tmp/run.json
elvora performance play <title-id> --scene <scene> [--seconds <n>] [--lever <name>] --yes
elvora performance frames <log> [--warmup <n>]
```

`performance play` does not add a run to the GUI's A/B history; it is a bounded launch probe. The
GUI's Play action records the full evidence. `performance inspect` returns `schema_version`,
`format`, `exported_at`, `frame_time_basis`, the detailed run, raw frame samples and limitations.
`performance compare --vx` exits 1 for a regression or inconclusive pair and 0 otherwise, so a
script cannot mistake a descriptive change for a pass.

## Real example, 2026-12-07

A bounded VORTEX menu launch on the 8 GB M3, GTA VI Xbox dump, scene explicitly `menu`, then
`elvora performance frames <log> --warmup 5`:

```json
{
  "report_windows": 10,
  "skipped_warmup_frames": 5,
  "median_frame_time_ms": 33.3,
  "p95_frame_time_ms": 33.6,
  "p99_frame_time_ms": 33.6,
  "max_frame_time_ms": 33.6,
  "one_percent_low_fps": 29.76,
  "frame_time_cv_percent": 0.27,
  "median_gpu_ms": 7.6,
  "median_draws_per_frame": 11,
  "dropped_per_frame_median": 0,
  "estimated_dropped_frames": 0,
  "frame_time_basis": "runtime 5-second aggregate report windows"
}
```

The same launch recorded TTFF 8.54 s, peak RSS 839 MB, peak footprint 5,457 MB, peak system swap
2,879 MB, 82 memory samples and pressure level 4. It is a **menu** result, not gameplay, and the
title's 30 fps interval caps it. It is not an A/B and makes no improvement claim.

## Remaining limitations

- The frame percentiles are over five-second aggregate windows. They are not a per-frame capture
  and cannot show per-frame stutter hidden inside a window.
- GPU utilisation is unavailable on the current host path; only the runtime's window GPU time is
  stored. CPU is the `ps` host process tree, not the title's internal accounting.
- Warm/prebuild durations include process startup. The runtime does not print per-pipeline compile
  time.
- The real example is a menu scene on an 8 GB M3. No gameplay A/B, no cold/warm pair and no
  five-run profile comparison has been recorded in this build.
- An old run without context is archived or listed as history but cannot enter a scene/cache-gated
  comparison. The UI says why instead of guessing.
