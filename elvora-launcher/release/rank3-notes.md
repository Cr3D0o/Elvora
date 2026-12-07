# Elvora 0.9.0-rc.3 — VX memory telemetry and single-lever controls

This is a development prerelease for the Rank 3 pass on the VX path. It does not replace the
stable 0.8.3 release, and it supersedes 0.9.0-rc.2 for testing. Rank 4 and Rank 5 are not part of
this release.

## What changed

- VX warm runs now sample the real process tree once a second for resident memory, physical
  footprint, system swap and macOS memory-pressure level. Only peaks and pressure transitions are
  retained, so a long warm cannot grow the evidence in memory.
- A warm has an explicit **4,096 MB process-tree budget** (CLI `--memory-limit`, 512–8,192 MB).
  Crossing it stops and reaps the warm tree; a survivor keeps the existing lock rule.
- Warm workers are pressure-aware: two at normal pressure, one when macOS already reports warning
  or critical pressure. A transition into pressure stops the warm instead of competing with the
  title. `--jobs` cannot override the pressure cap upward.
- Warm text logs use the same bounded two-week age policy as run logs. Old warm logs are removed,
  never caches or host pipeline libraries.
- The identity cache has a reported 2 GiB / 50,000-file retention ceiling. Crossing it is shown
  as a warning; there is no automatic deletion, eviction or relocation of an existing cache.
- A single-lever experiment selector is available in Settings → Performance lab and through
  `elvora performance play --lever <name>`. It applies exactly one documented runtime switch over
  the checkout base; the normal 8 GB bundle stays the default. `VXSingleLeverAB` rejects a
  comparison that changed more than one lever, mixed a title/build/cache, or regressed p50 by more
  than 2 %.
- The live VX host capture now records the same process-tree RSS and swap evidence into the
  settled A/B run, in addition to the runtime's own frame report.

## Real GTA VI evidence on the 8 GB M3

These are short startup/menu runs through `elvora-cli` and the real VX runtime, not gameplay
measurements. The two title runs used the same installed build and the same warm cache identity.

| 60 s prepared launch | Checkout baseline | `texture-heap` | `shader-arena` |
|---|---:|---:|---:|
| Peak process-tree RSS | 893,868 KB | 904,888 KB | **812,904 KB** |
| Peak RSS vs baseline | — | +1.2 % | **−9.1 %** |
| Time to first frame | 12.67 s | 11.36 s | **11.25 s** |
| Frame p50 / p95 (warm-up 2) | 33.3 / 33.7 ms | 33.3 / 33.7 ms | 33.3 / 33.8 ms |
| Highest pressure level seen | 2 | 4 | 4 |

The `texture-heap` lever is **rejected**: it raised peak RSS, touched critical pressure once, and
did not improve frame pacing. It was not made a default. `shader-arena` is the only measured
memory win and remains an opt-in single lever; one pair is screening evidence, not a three-pair
claim.

The baseline swap used rose from 652.50 MB to 2,237.56 MB over the run. The later runs started
from a different swap state (about 2 GB used), so their swap deltas are not a controlled
comparison. The baseline did not have a comparable physical-footprint capture; the shader-arena
run sampled **603.55 MB** and a texture-heap sample read **412.24 MB** at different moments, so no
baseline-minus-optimised footprint claim is made.

### Bounded warm experiment

A deliberate 200-key remake through the real runtime completed in 8.0 s:

- peak warm-tree RSS: 508.42 MB
- peak physical footprint: 343.11 MB
- samples: 12; worker limit: 2; pressure events: 0; budget: 4,096 MB
- result: 200 made, 0 bad; host pipeline library unchanged

This exercises the budget and sampler, but it is not a before/after claim against the 141 s,
771-key Rank 2 warm. Both are real runs with different limits and cache state.

## Verification

- Swift full suite: **1,596 tests, 20 skipped, 0 failures**. The separate CLI, SharePlay, online,
  media-server, Astrix and app targets also passed in the same run.
- Focused Rank 3 tests: 10 telemetry/lever tests, 12 warm tests and 46 VX Play tests passed.
- Rust workspace tests passed; `cargo clippy --workspace --all-targets -- -D warnings` passed.
- The packaged app is built and launched as part of the release check.

## Limits

- GTA VI was observed only at startup/menu; there is **no gameplay FPS claim**. The runs carry
  7–9 runtime frame-report lines each, so frame p50/p95 are weak evidence, not a protocol-sized
  comparison.
- Peak physical footprint and pressure were sampled externally for the title runs. The app now
  retains RSS/swap in settled runs and the warm path retains footprint/pressure, but a controlled
  three-pair footprint baseline was not completed.
- The warm budget is a stop condition, not an eviction policy. No existing cache, host pipeline
  library, game executable or game asset was deleted, rewritten or moved.
- The packaged GUI’s record/warm buttons were not clicked through; the same paths were exercised
  through the embedded CLI. Host PSO prebuilding, Rank 4 and Rank 5 were not started.
