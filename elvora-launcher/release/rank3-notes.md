# Elvora 0.9.0-rc.6 — VX memory telemetry and single-lever controls

This is a development prerelease for the Rank 3 pass on the VX path. It does not replace the
stable 0.8.3 release, and it supersedes 0.9.0-rc.2 through rc.5 for testing. Rank 4 and Rank 5 are
not part of this release.

## What changed

- VX warm runs now sample the real process tree once a second for resident memory, physical
  footprint, system swap and macOS memory-pressure level. One immediate sample is taken at launch,
  and completion requires at least one real memory sample; a warm that exits before any
  measurement cannot report success. Only peaks and pressure transitions are retained, so a long
  warm cannot grow the evidence in memory.
- A warm has an explicit **4,096 MB process-tree budget** (CLI `--memory-limit`, 512–8,192 MB).
  Crossing it stops and reaps the warm tree; a survivor keeps the existing lock rule.
- Warm workers are pressure-aware: two at normal pressure, one when macOS already reports warning
  or critical pressure. A transition into pressure stops the warm instead of competing with the
  title. `--jobs` cannot override the pressure cap upward.
- Warm text logs use the same bounded two-week age policy as run logs. Old warm logs are removed,
  never caches or host pipeline libraries.
- The identity cache has a reported 2 GiB / 50,000-file retention watch. Crossing it is shown
  as a warning; there is no automatic deletion, eviction or relocation of an existing cache.
- The explicit warm limit is also capped at half physical RAM (4,096 MB on the 8 GB target), so
  the option cannot hand an 8 GB machine an 8 GB warm budget.
- A single-lever experiment selector is available in Settings → Performance lab and through
  `elvora performance play --lever <name>`. Only `written-cache`, `idle-release` and
  `pipeline-ahead` are selectable; each sets exactly one runtime switch over the checkout base.
  The rejected `texture-heap`, pressure-regressing `shader-arena`, and visual
  `render-scale`/`low-detail` experiments are not offered. The normal 8 GB bundle stays the
  default. `VXSingleLeverAB` requires every candidate run to carry the same single
  `key=value` environment switch (a key name alone cannot prove its value), and rejects a
  comparison that changed more than one switch, mixed a title/build/cache, used a short or
  unmatched run, regressed p50 by more than 2 %, or increased pressure.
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
did not improve frame pacing. It was not made a default and is not selectable. `shader-arena`
lowered peak RSS and TTFF in this pair, but it also reached critical pressure; it is therefore
**withdrawn from the selectable levers** under the request's pressure rule. Its automatic-bundle
presence is pre-existing Rank 2 behaviour, not a Rank 3 acceptance. One pair is screening evidence,
not a three-pair claim.

### Operation-level audit from the runtime log

The runtime's own startup/menu summary gives one real snapshot of the heavy operations on this
title (the automatic bundle; not a gameplay trace):

- title memory committed **3,068 MB**, with zero-copy aliasing off — the dominant commitment;
- host textures: **7 (119 MB)**, with **0** texture heaps, 0 MB shared and 0 replaced;
- host copies: **0.2 MB** tracked, **0.0 MB** of title copies per frame, 0.2 MB refreshed;
- pipeline library: **774 loaded**, 0 made in this run, 60,688 started early, 60,616 distinct;
- shader cache: **947 hits, 0 misses**; alias and texture heaps were not used.

That points at the 3 GB title commitment as the real memory weight; the 119 MB host texture set is
too small for a texture-heap reduction to matter, which is consistent with that lever's rejection.
The pipeline library is large but prebuilt and loaded, not re-created. No in-repo allocation-reuse
change could safely target those runtime-owned buffers without modifying the external runtime or
the game, both outside Rank 3's restrictions. The code change therefore bounds the work Elvora
owns instead of claiming an external allocation refactor.

The baseline swap used rose from 652.50 MB to 2,237.56 MB over the run. The later runs started
from a different swap state (about 2 GB used), so their swap deltas are not a controlled
comparison. The baseline did not have a comparable physical-footprint capture; the shader-arena
run sampled **603.55 MB** and a texture-heap sample read **412.24 MB** at different moments, so no
baseline-minus-optimised footprint claim is made. The warm path reports the larger RSS/footprint
as its budget signal; its `peak_system_swap_used_mb` field is deliberately labelled system-wide.

### Bounded warm experiment

A deliberate 200-key remake through the real runtime completed in 8.0 s (before the final
pressure-escalation and hard-budget checks were added):

- peak warm-tree RSS: 508.42 MB
- peak physical footprint: 343.11 MB
- samples: 12; worker limit: 2; pressure events: 0; budget: 4,096 MB
- result: 200 made, 0 bad; host pipeline library unchanged

This exercises the budget and sampler, but it is not a before/after claim against the 141 s,
771-key Rank 2 warm. Both are real runs with different limits and cache state.

## Verification

- Swift full suite: **1,596 tests, 20 skipped, 0 failures**. The separate CLI, SharePlay, online,
  media-server, Astrix and app targets also passed in the same run.
- Focused Rank 3 tests: 13 telemetry/lever tests, 12 warm tests, 46 VX Play tests and the
  Performance lab tests passed.
- Rust workspace tests passed; `cargo clippy --workspace --all-targets -- -D warnings` passed.
- The packaged app is built and launched as part of the release check. The final rerun is after
  the pressure-escalation, hard-budget, selector, strict switch-evidence and duplicate-sampler fixes.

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
