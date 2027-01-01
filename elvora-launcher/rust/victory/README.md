<p align="center">
  <img src="docs/images/banner.svg" alt="VIctory 4 GB — adaptive memory, command submission and GPU synchronisation" width="100%">
</p>

<p align="center">
  <img src="docs/images/badge-version.svg" alt="version 0.6.1">
  <img src="docs/images/badge-target.svg" alt="target 20 FPS">
  <img src="docs/images/badge-tests.svg" alt="Part 8 suites: 163 passed">
  <img src="docs/images/badge-platform.svg" alt="Windows x64, Direct3D 12">
  <img src="docs/images/badge-source.svg" alt="source only, bring your own game files">
  <img src="docs/images/badge-license.svg" alt="GPL-3.0-or-later">
</p>

<h3 align="center">An Xbox Series title on Windows x64, fitted to a 4 GB laptop GPU.</h3>

<p align="center"><strong>Open code. Real measurements. Every design step toward 20 sustained FPS.</strong><br>
This directory is the bundled 4 GB VIctory runtime in the Elvora repository: adaptive memory, adaptive Metal command submission and a bounded GPU synchronisation layer.</p>

> [!NOTE]
> The canonical home is now [Cr3D0o/Elvora](https://github.com/Cr3D0o/Elvora), at `elvora-launcher/rust/victory/`.
> Its crates are members of Elvora's Rust workspace; build products stay in `elvora-launcher/rust/victory/target/`.
> The former `Cr3D0o/victory-4gb` fork is historical. See Elvora's
> [GTA VI on 4 GB cards guide](../../../docs/gta6-4gb-runtime.md) for the Windows 4 GB and
> Apple silicon launcher routes, checkout lookup and measured limits.

<p align="center">
  <a href="#status">Status</a> ·
  <a href="#what-is-inside">What is inside</a> ·
  <a href="#performance">Performance</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#documentation">Documentation</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

> [!IMPORTANT]
> **Source only. Bring your own game files.** No game data, executables, screenshots or textures are stored here. This independent project has no affiliation with the developer or publisher. The performance target is **20 FPS**; it is not reached yet.

## Status

| Item | Current value |
| --- | --- |
| Latest release | **v0.6.1 · Part 8** — GPU synchronisation, cross-queue reliability and crash recovery |
| Part 9 working tree | ExecuteIndirect wait/compile fixes, host-copy diagnostics and pressure eviction, measured Metal wired limits; world-load Metal OOM **still unresolved** |
| Part 10 working tree (Elvora v0.16.0-rc.1 preview) | Per-value fence producer tracking, crash mapping/register/re-entry diagnostics, unified host/GPU target admission, zero texture spares under pressure, 14-check Wine unit/bookkeeping validation suite; GTA VI still stops in `Prestream` with a title `0xc0000005` and Metal OOM |
| Performance target | **20 FPS sustained** — not reached |
| RTX 3050 Laptop 4 GB · Dathi v17 | **10.92 FPS** on the route · **16.02 FPS** with the boat stationary |
| Part 7 GTA VI final 240 s run | 26,836 requests · 39,337 parts · **0 failures** (startup screen, no playable world) |
| Part 8 GTA VI final 180 s run | 30.0 fps startup screen · 0 failed fences · no Metal error (no playable world) |
| Part 9 GTA VI direct launch (Apple M3 8 GB, Wine D3DMetal) | Reached world-load frame at 02:39:58: 0 E5017/E5005, 0 indirect drops; then Metal 4 `Insufficient Memory` at ~5.3 GB card use against measured maxWired 5461 MiB, process killed at timeout (rc -9; the original saved log ended with access violation, exit code 5) |
| Verified Part 10 validation | **15/15 Wine unit/bookkeeping checks passed · 0 failed** with `tools/macos/validate-part10.sh` (no live D3D12/Metal run; WARP unavailable); see [Release status](docs/RELEASE_STATUS.md#part-10-working-tree-bundled-acceptance-not-met) |
| Verified Part 9 Wine suites | **190 passed · 14 ignored · 0 failed** in the listed suites; see [Release status](docs/RELEASE_STATUS.md#part-9-working-tree-unreleased) |
| Codebase | 11 workspace packages · 233 Rust files · 216,709 lines · 1,281 `#[test]` attributes (v0.6.1 counts) |

The Part 7 and Part 8 long runs stayed on the startup screen under
Wine/D3DMetal and did not reach a playable world. Part 9 and Part 10 reach
the `Prestream` stage on this 8 GB Mac but still fail: Part 10 reproduced the
title's `0xc0000005` at unmapped generated-code address `0x2126bd453` and
D3DMetal's Metal 4 `Insufficient Memory` at 5,315 MiB of 5,461 MiB
`maxWired`. Acceptance criteria are **not** met. The full limits are in
[Release status](docs/RELEASE_STATUS.md). Badges and charts below describe
the published v0.6.1 release until a runtime release is cut.

## What is inside

| Pillar | What it does | Deep dive |
| --- | --- | --- |
| **Adaptive memory** · Part 6 | Four pressure states (NORMAL/ELEVATED/HIGH/CRITICAL) drive copy minimums, slot caps, window eviction, texture-pool trim and admission. Accounting separates host shadow, twins, textures, staging and GPU pools. | [Architecture](docs/architecture.md#adaptive-memory-management-part-6) |
| **Adaptive submission** · Part 7 | Splits title work by pressure, runs, lists, commands, refs and estimated payload. Keeps original order and sends **one queue with one fence `Signal`** after the last part. | [Architecture](docs/architecture.md#adaptive-command-submission-part-7) |
| **Safe synchronisation** · Part 8 | Unique submission and fence keys, cross-queue dependencies, soft/hard timeouts, L1–L4 recovery, crash snapshots and safe resource ownership when GPU completion is unknown. | [GPU synchronisation](docs/GPU_SYNCHRONISATION.md) |
| **World-load recovery** · Part 9 (unreleased) | Separate post-paid wait budget for ExecuteIndirect pipelines, exact rejection reasons, peak/largest shadow allocation counters, pressure eviction of idle whole host copies, periodic measured `maxWired`/`currentWired` limits and honest `descriptorBytes unavailable`. | [Architecture](docs/architecture.md#world-load-gpu-recovery-and-diagnostics-part-9-unreleased) |
| **World-load stabilisation · Part 10 (unreleased)** | Per-value fence producer queues and truthful stall failures, crash registers/mappings/re-entry guard, unified host+GPU card-target admission, zero spare caches near pressure, and `tools/macos/validate-part10.sh`. | [Architecture](docs/architecture.md#world-load-stabilisation-and-validation-part-10-unreleased) |
| **Measured data** | Every chart comes from committed CSV/JSON tables generated by our own scripts. Charts and raw rows are linked side by side. | [Statistics](docs/STATISTICS.md) |

![Memory pressure feeds the submission planner, then the synchronisation layer and one fence](docs/images/architecture.svg)

## Performance

![Frame rate benchmarks against the 20 FPS target](docs/images/fps-benchmarks.svg)

Dathi v17 on a 4 GB RTX 3050 Laptop at 1280 × 720 output (640 × 360 internal):
**10.92 FPS** over 1,743 route frames and **16.02 FPS** over 4,042 stationary
boat frames. Only **86 of 4,042** stationary frames finished in 50 ms or less.
The capture run measured 12.11 FPS on the route and 14.95 FPS stationary.
Different runs change cache state, instrumentation and settings, so compare
matched windows. Full tables: [`fps_benchmarks.csv`](docs/data/fps_benchmarks.csv)
and [`gpu_command_breakdown.csv`](docs/data/gpu_command_breakdown.csv).

More charts: [submission benchmark](docs/images/submission-benchmark.svg) ·
[GTA VI 240 s dashboard](docs/images/gta-vi-dashboard.svg) ·
[codebase dashboard](docs/images/codebase-dashboard.svg) ·
[roadmap](docs/images/roadmap.svg) · [full gallery](docs/STATISTICS.md#chart-gallery).

## Quick start

Use Windows 11 x64 with AVX2, Visual Studio C++ build tools, a Windows SDK,
Rust via rustup and a Direct3D 12 GPU with Shader Model 6.6 mesh shaders. The
`x86-64-v3` flags below match the Ryzen test machine. Omit the `RUSTFLAGS`
line for a generic build.

```powershell
git clone https://github.com/Cr3D0o/Elvora.git
cd Elvora/elvora-launcher/rust/victory
$env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
cargo build --release --locked -p victory
```

Choose **dathi** in `Launch-4GB.cmd`, or pass your own game path to the
launcher. The `-Show` call previews the options first.

```powershell
$Game = 'D:\Games\MyDump\game_scarlett_master.exe'
.\scripts\play-4gb.ps1 -Exe $Game -Quality dathi -Show
.\scripts\play-4gb.ps1 -Exe $Game -Quality dathi
```

Branch details, diagnostic builds, the live monitor and the separate `main`
line are in [Build and run](docs/BUILDING.md).

## Documentation

| Start here | What you will find |
| --- | --- |
| [Documentation hub](docs/README.md) | Every guide in one place, grouped by topic |
| [Statistics and chart gallery](docs/STATISTICS.md) | Dataset index, headline tables, chart sources and quoting caveats |
| [Architecture](docs/architecture.md) | Loader, shaders, memory, submission and synchronisation design |
| [GPU synchronisation](docs/GPU_SYNCHRONISATION.md) | Part 8 state model, fences, dependencies, timeouts, recovery and crash snapshot |
| [Performance log](docs/PERFORMANCE.md) | Full benchmark narrative for Dathi v9–v17, Monitor v16 and Parts 3–8 |
| [Build and run](docs/BUILDING.md) | Prerequisites, branch guide, `dathi` preset and live monitor |
| [Release status](docs/RELEASE_STATUS.md) | Version, commit, artifact hashes, verification notes and publication state |
| [Credits and license](docs/CREDITS.md) | Contributors, upstream projects and license notes |
| [Asset policy](docs/asset-policy.md) | Allowed file types and why game files stay outside the repository |

## Known limits

- Faces can still render black, some materials arrive late and interior lighting is incomplete. Loading and scene changes can cause long stalls.
- Oversized title command lists are split at recording time into ordered host segments with state replay. A single closed host list remains atomic at submission time.
- Part 8 adds no Metal device reset. D3DMetal does not return Metal queue OutOfMemory errors through D3D12, so that earlier crash path stays outside Elvora's control.
- Part 9 removes the ExecuteIndirect shader compilation failures and indirect pipeline drops, and adds measured Metal limit diagnostics and host-copy pressure eviction. GTA VI still hits Metal 4 `Insufficient Memory` on the 8 GB M3 under D3DMetal at about 5.3 GB card use against the measured 5461 MiB `maxWired`; the content plus runtime does not fit that limit, and Part 9 is not acceptance-complete.
- Part 10 adds no Metal device reset and does not mask access violations. The title `0xc0000005` at unmapped translated/generated-code addresses (`0x2126bd453` reproduced; `0x20e60a45f` and `0x2125f545f` in saved logs) remains unfixed; the runtime records registers, `rip`/`rflags`/`mxcsr`, memory regions, bounded stack frames and contains recursive WER/dbghelp filter faults. Unified host+GPU admission is held to the card target, but D3DMetal's Metal 4 command-queue OOM still bypasses D3D12. GTA VI does not progress beyond `Prestream`; Part 10 is not acceptance-complete.
- D3DMetal exposes no Metal `descriptorBytes`; it is reported as unavailable. In-place stage 2 is refused by this D3DMetal stack (`0x80004005`), so late wait/relay are disabled with a warning when `VICTORY_INPLACE=2`.
- The ambient stand-in's SHARE gather is not run on Wine by the tests (the device tests cover the non-SHARE gather), and missing-view or wrong-format refusals have no runtime tests.

The full list and test caveats are in [Release status](docs/RELEASE_STATUS.md) and [Statistics](docs/STATISTICS.md).

## Contributing

Report your commit, GPU and VRAM, driver, output size, scaling, cache state,
scene and timing window. Compare matched routes and disclose dropped work.
Keep original authors and source links when porting changes. Share text and
numbers only. Keep game files, captures, dumps, private logs and keys out of
issues and commits. For data or chart changes, update `docs/data/`, run
`python3 scripts/build-docs.py`, then run `cargo xtask policy`.

## Credits and license

Built on the work of [Dathinel](https://github.com/Dathinel) and many
contributors. Full credits and upstream links are in
[Credits and license](docs/CREDITS.md); the full benchmark and milestone
history is in [Performance](docs/PERFORMANCE.md). Code uses
[GPL-3.0-or-later](LICENSE). The [asset policy](docs/asset-policy.md) excludes
`crates/victory-formats/src/bcpack-tables.bin` from that license.

<p align="center"><sub>VIctory 4 GB · source only · bring your own game files · not affiliated with the game developer or publisher</sub></p>
