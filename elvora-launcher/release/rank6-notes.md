# Elvora 0.9.0-rc.15 — Rank 6 unified VORTEX performance evidence

This development prerelease continues the 0.9 series. It is not a stable release and does not
replace stable `v0.8.3`. It supersedes `v0.9.0-rc.14` with measurement-contract fixes found in
independent review; the older prerelease remains available.

## Measurement, not a new optimisation claim

- Adds one structured evidence document for each VORTEX run: explicit scene, pre-launch cache
  state and active-cache marker, pipeline-manifest fingerprint, frame distribution, pipeline
  counters, startup, system samples, exact runtime/build identity, enabled optimisation switches
  and limitations.
- Extends frame reporting with p99, min, mean, report-window standard deviation/CV, 1%-low FPS,
  dropped-draw counters and streaming copies/textures/copy-back. Every percentile states that it
  is over the runtime's five-second aggregate report windows, not per-frame samples.
- Corrects the dropped-work label: the runtime reports **dropped draw calls/dispatches per
  frame**, not dropped presented frames. The compact fields are `dropped_draws_*`, the report says
  `dropped frames: not reported`, and no dropped-frame total is derived.
- Parses the runtime's pipeline counters for host pipelines made/loaded/early/set-time, host
  library bytes/load/mapped/created/distinct, shader-cache hits/misses, warm/prebuild job results,
  ahead jobs started/completed/skipped and first-use stalls.
- Records peak RSS, footprint, swap, pressure, host CPU and memory sample counts. A metric with no
  sample is nil, not a measured zero. GPU utilisation stays unavailable rather than being
  invented; the runtime's per-window GPU time is separate.
- Makes warm-up exclusion configurable and persistent (none/5/12/30 report windows), and keeps all
  raw report windows in the evidence archive. The A/B sample gate counts **raw** windows, so a
  600 s run with the default five-window warm-up is not falsely rejected for having 115 measured
  windows.
- Captures cache and manifest state **before** the runtime starts, so a cold run cannot be
  relabelled warm by the cache it just wrote. A run whose identity cache was prepared but not
  applied is refused. Warm/prebuild results attach only when their manifest fingerprint matches
  the run's exact manifest.
- Separates the A/B models. The full-profile A/B filters to one profile/switch set and rejects
  single-lever candidates; the single-lever A/B still requires exactly one lever and one switch;
  scene, cache state, active cache, cache identity, draw workload and warm-up policy are gated
  independently. Missing/zero draw counts are refused rather than treated as a matching scene.
  Recorded manifest changes within a side are refused.
- Adds a descriptive two-run comparison (p50/p95/p99/max, 1%-low, RSS, footprint, TTFF, scene,
  cache state, configuration, before/after duration, measured/raw report-window counts and every
  reason a pair is not comparable). A pair with a missing or mismatched duration/window count, or
  a side below 600 s / 120 raw windows, is explicitly `underSampled` and `inconclusive`. It is
  explicitly not a statistical claim; the five-run protocol remains the only claimable A/B.
- Adds Settings → Performance lab rows for scene, warm-up, latest evidence, latest
  checkout-vs-optimised comparison and JSON export. The panel merges archived CLI `--record` runs
  with the compact tuning history.
- Adds `performance list --vx`, `performance inspect`, `performance compare --vx`,
  `performance export` and `performance play --scene`, retaining the existing default commands.
  `performance play --record` archives the full document for a clean bounded launch; without it
  the probe records nothing. `performance list --vx` reports corrupt archive files instead of
  silently skipping them.
- Malformed runtime-looking frame lines are counted as `unparsed_frame_lines` and named in the
  report; a log containing only malformed frame lines is refused with its count. Raw exports that
  lack samples say the summary cannot be recomputed. `performance frames --scene` reports the
  runtime's log build marker and scene, and labels itself frame-only evidence with the missing
  cache/manifest limitations.
- GUI and CLI now build the compact run and full context through one `VXEvidenceCollector.makeRun`
  path, so compact pressure and context pressure cannot disagree.

## Real example

A bounded menu launch on 2026-12-07, scene explicitly `menu`, produced 9 raw report windows and 4
after the default five-window warm-up: p50 33.80 ms, p95/p99/max 34.00 ms, 7.5 ms median GPU time,
11 draws/frame and no dropped draws. The same launch recorded 10.99 s time-to-first-frame, 971 MB
peak RSS, 5,243 MB peak footprint, 2,315 MB peak system swap and 1 pressure event. `inspect` and
`export` succeeded on the 7,482-byte document; a self-comparison returned `inconclusive` with the
reason `the two sides are the same run`. This is menu evidence, not gameplay, and it is not an
improvement claim. No five-run gameplay A/B was recorded.

## Verification

- Full Swift suite: **1,646 core tests (21 skipped)**, **248 app tests (8 skipped)**, **19 CLI
  tests**, **11 Vision tests**, **5 SharePlay tests (1 skipped)**, **5 Online tests (3 skipped)**
  and **2 MediaServer tests (2 skipped)**, all with zero failures.
- Rust workspace: **620 tests**, zero failures; `cargo clippy --all-targets -- -D warnings`
  passed.
- The packaged app is built, signed ad hoc, launched and quit; the bounded real VORTEX menu launch
  above was run from the CLI against the installed runtime, and the runtime's own log was archived,
  inspected, exported and compared.
- The release is ad-hoc signed, not Developer ID signed or notarized. macOS may ask you to
  right-click Elvora.app and choose Open on first launch.

## Limits

- Frame percentiles are five-second report-window percentiles, not per-frame capture. Frame pacing
  consistency is the CV of those windows, not a per-frame pacing histogram.
- GPU utilisation is unavailable on the current host path; CPU is the `ps` process tree, not the
  title's internal accounting. GPU time per report window is separate evidence.
- Warm/prebuild durations include process startup; no per-pipeline compile time is printed.
- A standalone CLI has no app bundle, so `elvoraVersion` may be absent; the runtime log build and
  executable SHA-256 are recorded. The game build marker is `unknown` when the dump does not expose
  one.
- The example is a menu scene on an 8 GB M3. No gameplay or cold/warm five-run comparison exists
  in this build, and the A/B UI says so rather than inferring a result.
