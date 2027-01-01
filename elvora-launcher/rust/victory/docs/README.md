# VIctory 4 GB documentation

Start here to find the design notes, measurements and operating guides for
the bundled `elvora-launcher/rust/victory/` subtree in Elvora's `main` branch. It was imported
from the historical `codex/fps20-4gb` branch; the published evidence is
**v0.6.1** (Part 8), plus the unreleased Part 9 and Part 10 working trees.

## Overview and status

| Page | Read it for |
| --- | --- |
| [README](../README.md) | Project landing page, current numbers and quick start |
| [STATISTICS](STATISTICS.md) | Chart gallery, dataset index, headline figures and quoting caveats |
| [RELEASE_STATUS](RELEASE_STATUS.md) | Release metadata, artifact hashes, known limits and publication state |
| [PERFORMANCE](PERFORMANCE.md) | Full benchmark log: Dathi v9–v17, Monitor v16, Part 6–8 run notes and earlier milestones |
| [CHANGELOG](../CHANGELOG.md) | Version history and test results for every part |

## Design deep dives

| Page | Read it for |
| --- | --- |
| [Architecture](architecture.md) | Main subsystems: loader, shaders, shadow memory, adaptive memory, command submission and synchronisation |
| [GPU synchronisation](GPU_SYNCHRONISATION.md) | Part 8–10 submission states, cross-queue fences/producers, dependencies, timeouts, recovery levels and crash snapshots |
| [Indirect execution path](architecture.md#indirect-execution-path) | ExecuteIndirect clamps, batching and measurements |
| [Ambient stand-in](architecture.md#ambient-stand-in) | Shader recovery for vkd3d/D3DMetal limitations |
| [Shadow memory](architecture.md#shadow-memory) | Part 4–5 shadow buffer cells and windows |
| [Adaptive command submission](architecture.md#adaptive-command-submission-part-7) | Part 7 pressure-aware splitting, one fence and limits |
| [Adaptive memory management](architecture.md#adaptive-memory-management-part-6) | Part 6 pressure states, accounting, reservations and eviction |

## Build, run and contribute

| Page | Read it for |
| --- | --- |
| [Build and run](BUILDING.md) | Branch guide, Windows prerequisites, build commands, `dathi` preset, the live monitor and the Part 10 validation suite |
| [Asset policy](asset-policy.md) | Allowed file types, why game files stay outside the repository and the one format-table exception |
| [Credits and license](CREDITS.md) | Contributors, upstream projects and license notes |
| [Bug journal](bug-journal.md) · [Findings](findings.md) · [Fork ray tracing](fork-ray-tracing.md) · [Replay](replay.md) | Research notes kept with the branch |
| [Main-branch README](README-fxceless.md) | Instructions for the separate `main` line |

## Charts and data

| Page | Read it for |
| --- | --- |
| [Data directory](data/) | CSV and JSON tables for code size, tests, FPS, memory, pressure policy, submission and GTA VI runs |
| [Image directory](images/) | Generated SVG banner, badges, architecture diagram, dashboards and roadmap |
| [build-docs.py](../scripts/build-docs.py) | The Python standard-library script that regenerates every SVG from `docs/data/` |

All measurements come from this project's own runs or repository counts. No
game data, screenshots or binary images are stored here. Regenerate charts
and check the policy before committing:

```sh
python3 scripts/build-docs.py
cargo xtask policy
```
