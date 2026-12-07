# Elvora 0.9.0-rc.14 — Rank 6 unified VORTEX performance evidence

This development prerelease continues the 0.9 series. It is not a stable release and does not
replace the stable `v0.8.3`.

## Measurement, not a new optimisation claim

- Adds one structured evidence document for each VORTEX run: explicit scene, pre-launch cache
  state, pipeline-manifest fingerprint, frame distribution, pipeline counters, startup,
  system samples, exact runtime/build versions, enabled optimisation switches and limitations.
- Extends frame reporting with p99, min, mean, report-window standard deviation/CV, 1%-low FPS,
  dropped-draw counters and streaming copies/textures/copy-back. Every percentile states that it
  is over the runtime's five-second aggregate report windows, not per-frame samples.
- Parses the runtime's pipeline counters for host pipelines made/loaded/early/set-time, host
  library bytes/load/mapped/created/distinct, shader-cache hits/misses, warm/prebuild job results,
  ahead jobs started/completed/skipped and first-use stalls.
- Records peak RSS, footprint, swap, pressure, host CPU and memory sample counts. GPU utilisation
  stays unavailable rather than being invented; the runtime's per-window GPU time is separate.
- Makes warm-up exclusion configurable and persistent (none/5/12/30 report windows), and keeps all
  raw report windows in the evidence archive.
- Captures cache and manifest state **before** the runtime starts, so a cold run cannot be
  relabelled warm by the cache it just wrote. Warm/prebuild results attach only when their
  manifest fingerprint matches the run's exact manifest.
- Adds scene and cache-state gates to profile and single-lever A/B evaluation. Mixed or unrecorded
  states make the comparison invalid instead of pooling different workloads.
- Adds a descriptive two-run comparison (p50/p95/p99/max, 1%-low, RSS, footprint, TTFF, scene,
  cache state and every reason a pair is not comparable). It is explicitly not a statistical
  claim; the five-run protocol remains the only claimable A/B.
- Adds Settings → Performance lab rows for scene, warm-up, latest evidence, latest two-run
  comparison and JSON export.
- Adds `performance list --vx`, `performance inspect`, `performance compare --vx`,
  `performance export` and `performance play --scene`, retaining the existing default commands.

## Real example

A bounded menu launch on 2026-12-07, scene explicitly `menu`, produced ten post-warm-up report
windows: p50 33.30 ms, p95/p99/max 33.60 ms, 1%-low 29.76 fps, report CV 0.27%, 7.6 ms median GPU
time, 11 draws/frame and no dropped draws. The same launch recorded 8.54 s time-to-first-frame,
839 MB peak RSS, 5,457 MB peak footprint and pressure level 4. This is menu evidence, not gameplay,
and it is not an improvement claim. No five-run gameplay A/B was recorded.

## Verification

- Full Swift suite: **1,639 core tests (21 skipped)**, **248 app tests (8 skipped)**, **19 CLI
  tests**, **11 Vision tests**, **5 SharePlay tests**, **2 Online tests** and **2 MediaServer
  tests**, all with zero failures.
- Rust workspace: **620 tests**, zero failures; `cargo clippy --all-targets -- -D warnings`
  passed.
- The packaged app was built and launched; the bounded real VORTEX menu launch above was run from
  the CLI against the installed runtime and the runtime's own log was summarised by
  `performance frames`.
- The release is ad-hoc signed, not Developer ID signed or notarized. macOS may ask you to
  right-click Elvora.app and choose Open on first launch.

## Limits

- Frame percentiles are five-second report-window percentiles, not per-frame capture.
- GPU utilisation is unavailable on the current host path; CPU is the `ps` process tree.
- Warm/prebuild durations include process startup; no per-pipeline compile time is printed.
- The example is a menu scene on an 8 GB M3. No gameplay or cold/warm five-run comparison exists
  in this build, and the A/B UI says so rather than inferring a result.
