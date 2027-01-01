# GTA VI on 4 GB cards — the in-repository VIctory runtime

Elvora carries the 4 GB VIctory runtime in this repository at
[`elvora-launcher/rust/victory/`](../elvora-launcher/rust/victory/). The former
`Cr3D0o/victory-4gb` fork and the old top-level `victory-4gb/` subtree are
historical; the canonical home for the runtime source and its guideline is
`Cr3D0o/Elvora`. The source is a member of Elvora's single Rust workspace
(`elvora-launcher/rust/Cargo.toml`, shared lockfile) and keeps its own
`LICENSE`, docs, scripts, `tools/macos/` switch sets and cross-build directory
`elvora-launcher/rust/victory/target/`. No game data, executables, Wine
prefixes, build output or user data are included.

VIctory is a separate **GPL-3.0-or-later** work. Its `LICENSE` stays in the
runtime tree and it runs as its own process, outside Elvora's Swift process; the
Elvora Source-Available Licence does not replace the runtime's GPL licence.
The proprietary GTA VI executable is never modified or reproduced.

## Two routes to GTA VI on a 4 GB card

### 1. Windows x64 with a 4 GB AMD/NVIDIA card (Dathi v17)

Requirements: Windows 11 x64, AVX2 CPU, Visual Studio C++ build tools, Windows
SDK, Rust via rustup, and a Direct3D 12 GPU with Shader Model 6.6 mesh shaders.
The pinned toolchain is Rust 1.98.1; omit `RUSTFLAGS` for a generic build.

```powershell
cd elvora-launcher/rust/victory
$env:RUSTFLAGS = '-C target-cpu=x86-64-v3'   # used on the Ryzen test machine
cargo build --release --locked -p victory
$Game = 'D:\Games\MyDump\game_scarlett_master.exe'
.\scripts\play-4gb.ps1 -Exe $Game -Quality dathi -Show
.\scripts\play-4gb.ps1 -Exe $Game -Quality dathi
```

`Launch-4GB.cmd` opens the launcher window for the same script. The **dathi**
profile targets 1280 × 720 output with 640 × 360 internal rendering, a 640 MiB
card buffer cap and 600 MiB texture admission.

Measured on an RTX 3050 Laptop 4 GB: **10.92 FPS** over 1,743 route frames
and **16.02 FPS** over 4,042 stationary boat frames; only 86 of those 4,042
stationary frames finished in 50 ms or less. The capture run measured 12.11
FPS route and 14.95 FPS stationary. **The 20 FPS sustained target is not
reached.** See [the runtime performance log](../elvora-launcher/rust/victory/docs/PERFORMANCE.md)
for the measured windows and limits.

### 2. Apple silicon through Elvora's Xbox Play (VORTEX)

Elvora's `XboxVXPlay.swift` starts an Xbox title through the VORTEX path, which
runs `elvora-launcher/rust/victory/tools/macos/victory.sh` as a separate Wine process under
Apple's D3DMetal (or VIctory's own D3D12-on-Metal host when installed). The
launcher gives back its own caches and allocator pages before and during the
run (`MemoryRelief`), confirms the one local player on the account picker, and
passes `VICTORY_SWAP_OUT=1` on the 8 GB ladder.

- On an 8 GB Mac the default switch set is `16gb`
  (`elvora-launcher/rust/victory/tools/macos/sets/16gb.txt`); the
  `elvora-launcher/rust/victory/tools/macos/sets/dathi4gb.txt` marker tells the launcher this
  checkout owns its Dathi tuning, so checkout mode is left in place unless
  another mode is requested.
- Requirements outside this source tree: a CrossOver Wine build at
  `target/wine-cx/bin/wine` (or the cached Wine), `D3DMetal.framework`, a Wine
  prefix, and a local `setup.sh` / Wine setup when available. The subtree has
  no prebuilt Wine, D3DMetal, prefix or game files; Elvora's readiness check
  reports missing pieces. Set `VICTORY_ROOT` to use an existing configured
  checkout.
- The runtime script builds `victory.exe` with Cargo on first launch unless a
  verified `VXRuntimeManager` build record sets `VICTORY_SKIP_BUILD`.

**Part 9 measured status on this 8 GB M3 (Wine/D3DMetal):** the direct launch
reached world-load frame 3415 at 02:39:58 with **0 E5017/E5005** and **0
indirect drops**; two indirect pipeline waits were 1531/1539 ms with
`made=true`. It then logged Metal 4 `Insufficient Memory` at 02:40:05 at about
5.3 GB card use against the measured `maxWired` of 5461 MiB (5,726,633,984 B)
and was killed at the 420 s timeout. It is **not playable on this 8 GB Mac
yet**; Part 9 is not acceptance-complete. Part 9 Wine suites: 190 passed, 14
ignored, 0 failed.

**Part 10 measured status (bundled, Elvora v0.16.0-rc.1 preview):** per-value
fence-producer tracking, crash-register/mapping diagnostics with a title
filter re-entry guard, unified host+GPU admission held to the card target,
zero texture-pool spares near/over pressure, and the 14-check
`elvora-launcher/rust/victory/tools/macos/validate-part10.sh` Wine unit/bookkeeping suite were
added. The suite passes **15/15 checks, 0 failed**; it does not create a live
D3D12 device or submit a Metal command buffer, and WARP is unavailable so
WARP-assisted indirect tests early-return. A new GTA VI direct
launch reached `Prestream` (`fbk_stry000_FBK_STRY000_INTRO_min`), reproduced
the title's `0xc0000005` at unmapped generated-code address `0x2126bd453`
(reading `0x7feb6f800000`), then exited 5 after Metal 4 `Insufficient Memory`
at `currentWired 5315 MiB` against `maxWired 5461 MiB`. The final world-load
pulse had 1,208 draws, 1,048 dropped, 862 indirect, 3,348,352 KiB
(~3,270 MiB) live shadow buffers (peak 3,708,800 KiB ≈ 3,622 MiB) and
1,457 MB RAM short. **Part 10 does not progress beyond
`Prestream` and is not acceptance-complete.** Full table, reproduction,
metrics and limits are in
[the runtime release status](../elvora-launcher/rust/victory/docs/RELEASE_STATUS.md).

## Checkout lookup order

The Swift `VXPlay` resolver chooses the checkout it passes to the Rust
`vortex` backend in this order:

1. An explicit `externalCheckout` passed by the caller.
2. A runnable runtime checkout in this repository, found by walking the
   launcher source, executable, app-resource and current-directory ancestors
   for `elvora-launcher/rust/victory/tools/macos/victory.sh` (or the relative
   `victory/` candidate when walking from `elvora-launcher/rust`). App
   resources look for `Resources/victory/`; the old `victory-4gb/` and
   `Resources/victory-4gb/` names remain legacy fallbacks. Runnable means the
   script is executable **and** `target/x86_64-pc-windows-gnullvm/release/victory.exe`
   exists; the source-only tree must not shadow a configured checkout.
3. A runnable `~/Documents/victory-4gb`, then a runnable
   `~/Documents/VIctory-macOS` checkout.
4. If no checkout is built, the first bundled tree with an executable
   `victory.sh` is returned so readiness can name what is missing, then
   `~/Documents/victory-4gb`, then the legacy path.

Inside the Rust backend, a caller's explicit script path is used first, then
`VICTORY_ROOT` / `ELVORA_VICTORY_ROOT`, then an `ELVORA_VICTORY_SCRIPT` path,
then the checkout from the Swift resolver. Each environment path is checked
first and falls through only when its runtime script is not executable.

Development builds and a source clone find the in-repository tree directly
once it has a built runtime, or report its missing prerequisites when no
built checkout exists. A packaged `Elvora.app` does not include Wine,
D3DMetal, a configured prefix or the runtime source; set `VICTORY_ROOT` to an
existing configured checkout for the VORTEX route.

## Build, setup and more documentation

- [Bundled runtime README](../elvora-launcher/rust/victory/README.md) — quick start, profiles,
  live monitor and architecture links.
- [Runtime release status](../elvora-launcher/rust/victory/docs/RELEASE_STATUS.md) — Part 8–10
  release evidence and Part 9 limits.
- [Runtime performance](../elvora-launcher/rust/victory/docs/PERFORMANCE.md) — Dathi v17 and
  Parts 3–9 measurements.
- [macOS switch sets](../elvora-launcher/rust/victory/tools/macos/sets) — `16gb.txt`,
  `dathi4gb.txt` and other profiles.
- [Windows 4 GB launcher](../elvora-launcher/rust/victory/scripts/play-4gb.ps1) and
  [Launch-4GB.cmd](../elvora-launcher/rust/victory/Launch-4GB.cmd).

Build products stay under `elvora-launcher/rust/victory/target/` (ignored). Do not commit game
files, dumps, screenshots, captures, Wine prefixes or saves.
