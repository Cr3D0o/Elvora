# VIctory 4 GB — statistics, data and charts

This page is the data index for the bundled `elvora-launcher/rust/victory/` subtree in Elvora,
imported from the historical `codex/fps20-4gb` branch at **v0.6.1**
(Part 8; previous tag `v0.6.0` at `c39f1bd`). Every number below
comes from our own measurements, committed logs or repository counts. No game
data, screenshots, textures, executables or binary images are stored here;
see [asset-policy.md](asset-policy.md).

The charts are SVG text files in [`docs/images/`](images/), generated or
written by [`scripts/build-docs.py`](../scripts/build-docs.py), with figures
taken from the CSV/JSON tables in [`docs/data/`](data/) and repository facts.
Read the caveats before quoting a number.

The tables, charts and code counts on this page remain the **v0.6.1 Part 8
release** dataset. Part 9 is an unreleased working-tree milestone; its verified
Wine suites (190 passed, 14 ignored, 0 failed) and GTA VI direct-launch
observations are recorded in [`docs/RELEASE_STATUS.md`](RELEASE_STATUS.md#part-9-working-tree-unreleased)
and are not mixed into the published v0.6.1 charts.

## Chart gallery

| Chart | What it shows | Data source |
| --- | --- | --- |
| [`banner.svg`](images/banner.svg) | Project header, latest version, headline metrics | `project_stats.json`, `fps_benchmarks.csv` |
| [`architecture.svg`](images/architecture.svg) | Part 6 memory pressure feeding the Part 7 planner and Part 8 sync layer, one fence and lifetime rules | `architecture.md` |
| [`fps-benchmarks.svg`](images/fps-benchmarks.svg) | Route and stationary boat FPS across Dathi v9/v13/v14/v17 and December builds against the 20 FPS target | `fps_benchmarks.csv` |
| [`submission-benchmark.svg`](images/submission-benchmark.svg) | Part 7 before/after sizing, estimated payload, commit time and wall time | `submission_benchmark.csv` |
| [`gta-vi-dashboard.svg`](images/gta-vi-dashboard.svg) | Final 240 s GTA VI Wine run: 222 logged windows over 228 s at real elapsed time, memory accounting and part-size estimate vs active cap | `gta_vi_part7_windows.csv`, `gta_vi_part7_memory.csv` |
| [`codebase-dashboard.svg`](images/codebase-dashboard.svg) | Rust lines by package and Part 8 verified test suites | `code_stats.csv`, `test_results.csv`, `project_stats.json` |
| [`roadmap.svg`](images/roadmap.svg) | Versions v0.2.1 to v0.6.1 (Parts 3–8) and their headline changes | `CHANGELOG.md`, `docs/architecture.md` |
| `badge-version.svg`, `badge-target.svg`, `badge-license.svg`, `badge-platform.svg`, `badge-tests.svg`, `badge-source.svg` | Small README badges generated from repository facts | `project_stats.json`, `LICENSE` |

## Data files

All files are plain text and pass `cargo xtask policy`. The policy accepts
CSV only under `docs/data/` and SVG only under `docs/images/`.

| File | Rows | Contents |
| --- | ---: | --- |
| [`project_stats.json`](data/project_stats.json) | 1 object | Version, workspace package/file/line counts, dataset/image counts, headline Part 8 test and benchmark metrics |
| [`code_stats.csv`](data/code_stats.csv) | 11 | Rust files, Rust lines and `#[test]` attribute counts for 9 library crates, the `victory` app and `xtask` |
| [`test_results.csv`](data/test_results.csv) | 13 | Passed, failed and ignored counts for each Part 8 verified Wine suite |
| [`fps_benchmarks.csv`](data/fps_benchmarks.csv) | 21 | Route, stationary-boat, capture and six-cycle A/B phase FPS benchmarks with frames, time, coverage and notes |
| [`gpu_command_breakdown.csv`](data/gpu_command_breakdown.csv) | 11 | GPU command timing components for Dathi v9, v14 and v17 in ms/frame or percent |
| [`submission_benchmark.csv`](data/submission_benchmark.csv) | 5 | Part 7 legacy/static, NORMAL, ELEVATED, HIGH and CRITICAL submission sizing and timing |
| [`pressure_policies.csv`](data/pressure_policies.csv) | 4 | Part 6/7 policy values per pressure state: copy minimum, slot cap, eviction and submission limits |
| [`adaptive_memory_benchmark.csv`](data/adaptive_memory_benchmark.csv) | 9 | Part 6 accounting, admission, window allocation and CRITICAL eviction benchmark values |
| [`gta_vi_runs.csv`](data/gta_vi_runs.csv) | 5 | Part 5–7 direct-launch summaries; `_note` fields identify final, last-logged and peak values |
| [`gta_vi_part7_windows.csv`](data/gta_vi_part7_windows.csv) | 222 | One row per logged Part 7 submission diagnostic window over a 228 s span (rate-limited; 6 multi-second gaps): `elapsed_s`, pressure, requests, parts, splits, maxima, timings, fences and limits |
| [`gta_vi_part7_memory.csv`](data/gta_vi_part7_memory.csv) | 29 | Logged Part 6 memory snapshots during the final Part 7 run with `elapsed_s`: pressure, accounted host/GPU MB, card in-use MB, RAM short MB, reclamation and events |

## Headline statistics

### Dathi Build v17 on RTX 3050 Laptop 4 GB

Measured commit `07b3fb6` on 14 December 2026: Series S, medium graphics,
Dathi preset, 1280 × 720 output, 640 × 360 internal, release executable
without captures. The target is 20 FPS.

| Window | Frames | Seconds | Average FPS | Interval range | Above 14 FPS | Frames <=50 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Route, first 30 intervals | 1,743 | 159.62 | 10.92 | 5.95–16.13 | 4/30 | 109/1,743 |
| Stationary boat, next 49 intervals | 4,042 | 252.24 | 16.02 | 14.84–16.77 | 49/49 | 86/4,042 |

The boat averaged 62.4 ms/frame: 49.4 ms preparation, 12.3 ms readback and
95.6 % queue occupancy. These overlap and include pauses. A capture and
diagnostics run of the same preset measured 1,908 frames in 157.51 s
(12.11 FPS) on the route and 774 in 51.78 s (14.95 FPS) over the next ten
intervals. Different runs change cache state, instrumentation and settings;
use matched windows when comparing builds. Full rows: `fps_benchmarks.csv`;
GPU timing components: `gpu_command_breakdown.csv`.

### Part 7 submission benchmark (Wine, Apple M3)

Ignored benchmark `submit::tests::measure_submission_splitting`: 32 host
lists, each with one real 4-byte copy and 100 counted commands added only to
exercise sizing. The original static row runs the legacy 16-list/4096-command
limits through the current code path, not a separately built old binary.
Tiny GPU work makes timings vary between runs.

| Policy | Parts | Max lists | Max commands | Max estimated payload | Total commit µs | Total wait µs | Wall µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Original static (16/4096) | 2 | 16 | 1,600 | 100.0 KiB | 5.9 | 456.7 | 510 |
| Adaptive NORMAL | 2 | 16 | 1,600 | 100.0 KiB | 6.4 | 449.5 | 483 |
| Adaptive ELEVATED | 4 | 8 | 800 | 50.0 KiB | 6.0 | 469.6 | 499 |
| Adaptive HIGH | 8 | 4 | 400 | 25.0 KiB | 13.1 | 627.1 | 695 |
| Adaptive CRITICAL | 32 | 1 | 100 | 6.2 KiB | 32.6 | 3,095.8 | 3,223 |

Planning cost 263 ns per 32-run request; host list creation about 29 µs each.
CRITICAL made 32 calls and added about 2.7 ms wall time in this run. Payload
is `commands × 64 B + refs × 16 B`: an **estimate**, never measured Metal
wired memory. Peak Metal wired memory is not measurable through
D3D12/D3DMetal. A synthetic plan from the six observed Part 5 baseline
submission shapes (assumed 64 refs each) gave 8/9/9/9 parts and 3/4/6/6
oversized atomic runs, with a maximum 22,656-command atomic part.

### Part 7 GTA VI direct launch (final 240 s Wine run)

Run `RUN_EXIT=124` (normal timeout). The title stayed on the startup screen
at a steady logged 30.0 fps, 13 draws/frame and 0 dropped frames; Prestream,
a scene change and a playable world were not reached. The run had 17 pressure transitions
(9 rises, 8 falls, ELEVATED/CRITICAL; final ELEVATED).

| Metric | Value |
| --- | ---: |
| Submission requests | 26,836 |
| Command lists | 53,269 |
| Recorded commands | 148,156 |
| Resource references | 412,093 |
| Parts / calls | 39,337 |
| Split requests / extra parts | 6,667 / 12,501 |
| Oversized atomic runs | 8 |
| Deferred late submissions | 9,236 |
| Fence signals / completed / failed | 26,836 / 26,835 / 0 (one flight in the air at timeout) |
| Requests by pressure NORMAL/ELEVATED/HIGH/CRITICAL | 4 / 14,506 / 0 / 12,326 |
| Max request lists/commands/refs/estimated | 5 / 757 / 669 / 56.2 KiB |
| Max part lists/commands/refs/estimated | 5 / 756 / 666 / 56.1 KiB |
| Max preparation / commit / GPU wait | 31.6 ms / 3.6 ms / 119.2 ms |
| Final accounted host / GPU / system card in use | 829 MB / 448 MB / 1,802 MB |
| Reclaimed / failed passes | 1,152 MB in 11 passes / 0 |

Counts are sums of the 222 logged diagnostic windows over the 228 s span
(rate-limited to changes; six multi-second gaps). Chart positions use
`elapsed_s`, not row index. The last flight was in the air when the timeout
killed the process. Accounting and system card counts are not wired-memory
measurements. The memory log contains 29 snapshots (rate-limited changes),
not 240 samples.

An earlier run of the same submission behaviour reached 2,855 frames, a
last logged 2.0 fps (not an average) and 267 host pipelines, then Metal 4
queue completion reported 20
`Insufficient Memory (kIOGPUCommandBufferCallbackErrorOutOfMemory)` errors
and the title crashed with unhandled `0xc0000005`. That run had 117
oversized atomic runs; its largest atomic part carried 23,397 commands,
19,306 refs and 1,764.0 KiB estimated payload under CRITICAL limits (32
KiB), because one closed command list cannot be split at submission time.
At the last memory line: host 2,025 MB (textures 1,913 MB, shadow 48 MB,
staging 64 MB), GPU texture pool 1,472 MB, RAM short 738 MB, card use 57 %
of budget. Neither run logged `IOGPUCommandDescriptor` or `required > max`.
That run predates recording-time splitting, which now divides oversized
closed title lists into ordered host segments with state replay; splitting
did not fix world loading, and remaining blockers are the atomic closed host
list plus memory exhaustion from host textures and the texture pool.

### Part 6 adaptive memory benchmark

From `adaptive_memory_benchmark.csv`: accounting 21 ns per call, admission
core 7 ns, real reserve plus release 2.48 µs, 16 fresh windows 743 µs each,
cached window hit 0.036 µs. Under CRITICAL, 14 of 16 fresh windows were
evicted (57,344 KiB), two held windows stayed, one window rematerialised
(4 MiB churn) and one reclaim pass released 8 pooled buffers (32 MiB).
Default pressure thresholds are 65/78/88 % with 5 points hysteresis; RAM
critical is 256 MiB and the reserve is total/8 (256 MiB–2 GiB). Policy rows
are in `pressure_policies.csv`. The final Part 6 GTA VI run stayed on the
startup screen at 30 fps for 240 s with one NORMAL→ELEVATED transition, 8/8
admissions, 0 evictions and 987 MB host / 640 MB GPU accounted memory; an
alternate Part 6 run entered CRITICAL (3 transitions, 448 MB reclaimed in 3
passes) and returned to ELEVATED. Neither reached the world scene.

### Repository and verification data

`code_stats.csv` was counted from the v0.6.1 tree:
11 workspace packages (9 library crates, the `victory` app and `xtask`),
233 Rust files, 216,709 lines of Rust and 1,281 `#[test]` attributes.
`victory-gpu` is the largest package (102 files, 120,105 lines, 601 test
attributes), followed by `victory-shader` (44 files, 52,048 lines) and
`victory-hle` (36 files, 23,978 lines).

`test_results.csv` lists the Part 8 Wine suites run for this milestone:
163 passed, 5 ignored and 0 failed across the listed suites. The ignored
tests are the measurement tests (`submit::tests::measure_submission_splitting`,
`mem::tests::measure_adaptive_memory`, `shadow::runs_of_equal_pages` and
`shadow::measure_shadow_memory`) plus the pre-existing ignored
`indirect::tests::host_list_budget_starts_empty_at_each_submission`. The
`shadow::` suite was run with `--test-threads=1` because its global memory
counters flake under parallel execution. `sync::tests` (20 tests) is
simulated tracker testing, not hardware fault injection. A full parallel
library run also hit pre-existing failures in `descriptor::host::tests` (2),
`pipeline::library` rejected-blob, `resource` depth-twin root signature and
`root::tests::malformed_blobs_are_rejected_by_the_host`, and stalled in
unrelated virtual-memory/watch tests; those modules are untouched by Part 8.
Compilation and clippy for the `victory-gpu` library pass with 0 warnings.
Part 8 tracking overhead in its Wine debug unit test: 20,000 submissions in
359.94 ms (18.00 µs each, bookkeeping only).

Version history measured in this branch:

| Version | Part | Change | Key data |
| --- | --- | --- | --- |
| v0.2.1 | Part 3 | Ambient shader recovery | Wine compile fixes; shader model 5.1 checks |
| v0.3.0 | Part 4 | Shadow memory architecture | 4 MiB cells; no whole copies at ≥16 MiB |
| v0.4.0 | Part 5 | Windowed shadow memory | demand-driven windows; 240 s run to scene change at end |
| v0.5.0 | Part 6 | Adaptive memory management | 4 pressure states; 8/8 admissions in final run |
| v0.6.0 | Part 7 | Adaptive Metal submission | 26,836 requests, 0 failed fences in final run |
| v0.6.1 | Part 8 | GPU synchronisation and crash recovery | 20 sync tests; 163 relevant tests passed; 18.00 µs tracking cost |

## Measurement rules

1. **Measured** means recorded by a benchmark, test or diagnostic counter in
   a stated run. Timings vary; single runs are not proof of a speedup.
2. **Accounting** bytes (`accounted host`, `GPU`, `texture pool`, system card
   count) are our own counters or the system count. They are not wired
   memory.
3. **Estimated payload** is `commands × 64 B + refs × 16 B` (or copied
   benchmark values). It is a sizing estimate, never a Metal memory
   measurement. Metal descriptor and wired-memory values are unavailable
   through D3D12/D3DMetal.
4. **Old vs new FPS runs** used different instrumentation, caches, settings
   or captures where noted. Compare matched windows only.
5. **GTA VI runs** are on the Apple M3/8 GB Wine target. The final run never
   left the startup screen; the earlier run crashed before a playable world.
   Do not read either as proof of world loading.
6. **Tests**: 2 pre-existing Wine descriptor failures (and 3 other pre-existing
   full-library Wine/D3DMetal failures) are kept visible and are not hidden
   by the 163 passed count. `sync::tests` failures are simulated.

## Codebase and verification

![Repository at a glance: Rust lines by crate and Part 8 test suites](images/codebase-dashboard.svg)

Measured from the v0.6.1 tree with the docs refresh: 11 workspace packages (9 library crates, the `victory` app and `xtask`), 233 Rust files, 216,709 lines of Rust and 1,281 `#[test]` attributes. `victory-gpu` is the largest package (102 files, 120,105 lines, 601 test attributes), followed by `victory-shader` (44 files, 52,048 lines) and `victory-hle` (36 files, 23,978 lines). Full counts: [`code_stats.csv`](data/code_stats.csv).

Part 8 verification under Wine (`test_results.csv`): **163 passed, 5 ignored, 0 failed** across the listed suites: `sync::tests` 20, `fence::tests` 3, `queue::tests` 5, `queue::behind::tests` 4, `submit::tests` 21/1 ignored, `host::submit_tests` 7, `host::late_tests` 4, `host::relay_tests` 4, `host::tests` 13 with descriptor tests skipped, `mem::tests` 16/1 ignored, `indirect::tests::host_*` 9/1 pre-existing ignored, `list::tests` 2, `shadow::` 55/2 ignored with `--test-threads=1`. Library compilation and clippy pass with 0 warnings. The full parallel library run additionally hit pre-existing Wine/D3DMetal failures in `descriptor::host::tests` (2), `pipeline::library` rejected-blob, `resource` depth-twin root signature and `root::tests::malformed_blobs_are_rejected_by_the_host`; those modules are untouched by Part 8 and reproduce individually. It also stalled in unrelated virtual-memory/watch tests; those pass individually. `sync::tests` uses simulated queues/fences/failures, not hardware fault injection.

## Updating the data

When a new measurement lands, update the matching CSV/JSON in `docs/data/`,
recheck the sums and ranges, regenerate the SVG charts in `docs/images/`
from those files, and update the README/statistics tables that quote them.
Keep the files small, plain text and free of game data. Run:

```sh
python3 scripts/build-docs.py
cargo test -p xtask repository_passes_policy
cargo xtask policy
```

All three must pass before a commit. `scripts/build-docs.py` uses only the
Python 3 standard library and writes 13 SVG files. The policy accepts CSV
only under `docs/data/`, SVG only under `docs/images/`, Python only under
`scripts/`, and JS/HTML/CSS/Swift helpers only under `tools/`; binary images
stay forbidden. Estimated payloads must stay labelled as estimates, separate
from measured timings and accounting bytes.
