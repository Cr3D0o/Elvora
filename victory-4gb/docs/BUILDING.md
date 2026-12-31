# Build and run

This page covers the source layout, the 4 GB build, the `dathi` preset and the
live monitor. For the short version, see the [README](../README.md).

## Pick the right source

You are reading the `victory-4gb/` subtree of Elvora's `main` branch. It includes the live monitor, the updated window title, adaptive memory (Part 6), adaptive GPU submission (Part 7), GPU synchronisation/recovery (Part 8) and the unreleased Part 9 working tree. The historical branch names below belong to the archived `Cr3D0o/victory-4gb` fork; use the Elvora tree unless you need older evidence. The game build and the companion dashboard have independent versions.

| Historical branch | Purpose |
| --- | --- |
| [`codex/fps20-4gb`](https://github.com/Cr3D0o/victory-4gb/tree/codex/fps20-4gb) | Dathi launcher profile, water and decal fixes, window title, performance monitor, adaptive memory and timing experiments. The name refers to the performance target. Imported as the Elvora subtree from commit `6660742`. |
| [`codex/watch-ranges-4gb`](https://github.com/Cr3D0o/victory-4gb/tree/codex/watch-ranges-4gb) | Measured 4 GB build used in the December comparison. |
| [`coolfox-4gb`](https://github.com/Cr3D0o/victory-4gb/tree/coolfox-4gb) | Launcher and renderer baseline. Includes the 4 December memory changes. |
| [`main`](https://github.com/Cr3D0o/victory-4gb/tree/main) | Separate fxceless-based line. For its build commands see [Running main](#running-main). |

The [30 November release](https://github.com/Dathinel/victory-4gb/releases/tag/4gb-2026-11-30) predates the December changes. Build from this source tree at `victory-4gb/`. See [Release status](RELEASE_STATUS.md) for the canonical Elvora state and the historical fork's publication and release details. The Rust package and executable are still named `victory` and `victory.exe` so existing scripts continue to work.

## Build and run the 4 GB version

Use Windows 11 x64, a CPU with AVX2, Visual Studio C++ build tools, a Windows SDK and Rust via rustup. The repository pins Rust 1.98.1; local verification used Rust 1.100.0 and locked dependencies. The optional x86-64-v3 flags below match the test CPU; omit the `RUSTFLAGS` line for a generic build. The GPU needs Direct3D 12, Shader Model 6.6 and mesh shaders.

```powershell
git clone https://github.com/Cr3D0o/Elvora.git
cd Elvora/victory-4gb
$env:RUSTFLAGS = '-C target-cpu=x86-64-v3'  # used on the Ryzen test machine
cargo build --release --locked -p victory
```

Choose **dathi** in `Launch-4GB.cmd` or pass the preset to PowerShell. Replace the example path with your own. The first command previews the options; the second starts the game. The existing medium preset remains the default.

```powershell
$Game = 'D:\Games\MyDump\game_scarlett_master.exe'
.\scripts\play-4gb.ps1 -Exe $Game -Quality dathi -Show
.\scripts\play-4gb.ps1 -Exe $Game -Quality dathi
```

Dathi uses 1280 × 720 output, 640 × 360 internal rendering, texture scale 0.25 per dimension and medium draw distance. It keeps water transmission lighting, starts card buffers at 1 MiB, limits them to 640 MiB total and sets fixed texture admission to 600 MiB; updating live textures can temporarily push usage above that budget. The separate low preset reduces draw distance and effects. First runs may be slow while shaders and pipelines compile. The launcher normally removes the early pipeline list before launch to avoid sky and lighting artifacts; `-KeepEarly` preserves it. To reproduce measurements, keep the shader cache warm, use a separate save copy and avoid concurrent GPU workloads.

### Live monitor

For diagnostics counters, build and run with the diagnostics feature, set `VICTORY_LOG=info` and redirect stderr to a log file. Use two PowerShell 7 windows; set `$Game` as above in the first, then start the reader in the second once the log exists.

```powershell
cargo build --release --locked -p victory --features diagnostics
$env:VICTORY_LOG = 'info'
.\scripts\play-4gb.ps1 -Exe $Game -Quality dathi 2> .\victory-session.log
```

```powershell
.\tools\monitor\Watch-VIctory.ps1 -Log .\victory-session.log
```

Use a fresh log filename for each run. If your shell wraps stderr lines, redirect the PowerShell process from a parent shell or capture native stderr directly. The dashboard reads the game log and optionally samples GPU 0 with `nvidia-smi` every two seconds; use `-NoGpu` to skip hardware sampling. Press Ctrl+C to stop the reader. The dashboard changes no clocks and launches no server. Diagnostic builds add overhead; rebuild without `--features diagnostics` for normal play.

### Running main

In a checkout of `main`, use its own launcher. Its `-Scale` argument and diagnostics build differ from the 4 GB launcher.

```powershell
cargo build --locked --profile diag -p victory --features diagnostics
.\scripts\play-4gb.ps1 -Exe 'D:\Games\MyDump\game_scarlett_master.exe' -Build diag -Scale 0.5
```
