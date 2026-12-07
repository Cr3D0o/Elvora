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
- the runtime's dropped-draws-per-frame median/max/count. The runtime does not report dropped
  presented frames, so no dropped-frame total is derived; `dropped_frames` is null and the report
  says why;
- the measurement basis string, so a consumer cannot mistake these for per-frame samples.

A missing optional counter stays `nil`/`NSNull`. It is never filled with zero. A log line that
looks like the runtime's frame report but loses a core field is counted in
`unparsed_frame_lines` and named in the report, not treated as absent evidence; unrelated log
lines are ignored. A log with no frame report is refused with its counts.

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

- The interleaved profile A/B still needs five complete ten-minute runs per side. A run with
  fewer than 120 **raw** report windows or less than 600 s of wall clock cannot count. The raw
  count includes warm-up windows; the configurable exclusion removes windows from the summary,
  not from the protocol's sample count. The stored run keeps both counts, so a 600 s run with the
  default five-window warm-up is not falsely rejected for having 115 measured windows.
- **Configuration must be the full profile, not a single lever.** The profile A/B filters to the
  latest profile/switch set and refuses a candidate that names a single lever; the separate
  single-lever A/B enforces one lever and one environment switch. This prevents a bundle and a
  lever experiment from being pooled as one setting.
- **Scene must be recorded and equal** on both sides. An unrecorded scene is not gameplay.
- **Cache state must be recorded and equal, and the identity cache must have been active.**
  `cold`, `recorded`, `warm`, `partial` and `stale` are different workloads and are never pooled.
  A run whose per-identity cache was prepared but not applied is refused; it cannot masquerade as
  a warm run. This applies to profile A/B, single-lever A/B and the descriptive pair comparison.
- **Warm-up policy must match.** The excluded warm-up window count is recorded on each side; a
  pair with different exclusions is refused rather than pooled.
- **Draw workload must be recorded on both sides.** A missing/zero draw count is refused, not
  treated as a matching scene.
- **Manifest fingerprints are checked where recorded.** A profile or single-lever A/B refuses a
  missing fingerprint when any run has one, and refuses a changed fingerprint within a side. The
  descriptive pair prints a warning for a missing or different manifest because a checkout and an
  optimised profile legitimately use different prepared selections.
- Titles, runtime build markers, draw workload and switch sets remain gated exactly as before.
- Warm-up exclusion is configurable: the persisted default is five report windows (25 s), with
  panel choices for none, 12 (1 min) and 30 (2.5 min), and `performance frames --warmup <n>`. The
  report states the excluded count and the raw windows keep all reports.
- Single-lever A/B keeps its stricter one-switch attribution and also refuses a missing or mixed
  scene/cache state.
- `VXRunComparison` compares two individual runs descriptively. It shows p50/p95/p99/max,
  median FPS, 1%-low FPS, RSS, footprint and TTFF changes, scene and cache state, before/after
  duration, measured/raw report-window counts, and every reason the pair is not comparable. A pair
  with a missing/mismatched duration or window count, or a side below 600 s / 120 raw windows, is
  explicitly `under-sampled` and `inconclusive`. It is never claimable: one pair cannot separate a
  change from noise.
- The verdict labels deliberately say "descriptive improvement/regression", not "proven".

## Elvora surfaces

Settings → Performance lab:

- scene picker for the next run (unrecorded stays unrecorded);
- warm-up exclusion picker;
- latest-run row with p50/p95/p99/max, 1%-low, report CV, dropped counter, system summary, TTFF,
  cache/manifest, pipeline counters, enabled optimisations and versions;
- latest checkout-vs-optimised descriptive comparison and its reasons, merging archived CLI
  `--record` runs with the compact tuning history;
- **Export VORTEX evidence**, which writes the latest archived document.

CLI:

```sh
elvora performance list --vx [--detailed]
elvora performance inspect <run-id-or-prefix>
elvora performance compare <before-run-id> <after-run-id> --vx
elvora performance export <run-id-or-prefix> --file /tmp/run.json
elvora performance play <title-id> --scene <scene> [--seconds <n>] [--lever <name>] [--record] --yes
elvora performance frames <log> [--warmup <n>]
```

`performance play` is a bounded launch probe. Without `--record` it does not add a run to the
archive; with `--record` it writes the full evidence document for a clean bounded run, which can
be inspected, exported and compared like a GUI run. `performance list --vx` reports any corrupt
archive files as `corrupt_count`/`corrupt_files` instead of silently skipping them. `performance inspect` returns `schema_version`,
`format`, `exported_at`, `frame_time_basis`, the detailed run, raw frame samples and limitations.
`performance frames ... --scene <scene>` is explicitly frame-only evidence: it reads the runtime
build marker from the log, reports the supplied scene (or `unknown` when omitted), and lists the
missing cache/manifest association as limitations rather than claiming a full run.
`performance compare --vx` exits 1 for a regression or inconclusive pair and 0 otherwise, so a
script cannot mistake a descriptive change for a pass.

## Real example, 2026-12-07

A bounded VORTEX menu launch on the 8 GB M3, GTA VI Xbox dump, scene explicitly `menu`,
`elvora performance play XBXF944C --seconds 60 --scene menu --record --yes`, then
`elvora performance inspect <run-id>` and `performance export <run-id> --file /tmp/run.json`:

```json
{
  "scene": "menu",
  "cache_applied": true,
  "cache_state": "recorded",
  "report_windows": 4,
  "raw_frame_windows": 9,
  "skipped_warmup_frames": 5,
  "median_frame_time_ms": 33.8,
  "p95_frame_time_ms": 34.0,
  "p99_frame_time_ms": 34.0,
  "max_frame_time_ms": 34.0,
  "median_fps": 29.59,
  "dropped_draws_per_frame_median": 0,
  "dropped_frames": null,
  "unparsed_frame_lines": 0,
  "frame_time_basis": "runtime 5-second aggregate report windows"
}
```

The same launch recorded TTFF 10.99 s, peak RSS 971 MB, peak footprint 5,243 MB, peak system swap
2,315 MB and 1 pressure event. The exported document was 7,482 bytes with 9 raw windows and 6
limitations; inspecting and exporting it succeeded, and comparing the run with itself returned
`inconclusive`, `underSampled: true`, with the reasons `the two sides are the same run` and
`under-sampled pair`, and before/after samples `4/9 windows (61 s)`. It is a **menu** result, not
gameplay, and the title's 30 fps interval caps it. It is not an A/B and makes no improvement
claim. The standalone CLI has no app bundle, so `elvoraVersion` is absent; the runtime log build and
executable hash are present. `performance frames ... --scene menu` on the same log reports the
title's build marker, scene `menu`, and `evidence_scope: frame-only` with the missing cache/manifest
limitations.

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
