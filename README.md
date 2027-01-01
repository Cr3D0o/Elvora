<div align="center">

<img src="elvora-launcher/Assets/ElvoraIcon.png" width="112" alt="Elvora icon" />

# Elvora

**An original Rust game, plus PS5 and Xbox compatibility work for Apple silicon.**

One native macOS launcher with its own original Rust title, **Elvora: Open Road**, its clean-room Rust ARCANE engine (including the native Rust Xbox session launcher), and its Rust ASTRIX Vision frame-generation engine.

[![Latest release](https://img.shields.io/github/v/release/Cr3D0o/Elvora?style=flat-square&label=release&color=6D28D9)](https://github.com/Cr3D0o/Elvora/releases/latest)
[![License](https://img.shields.io/badge/license-source--available-2563EB?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Apple%20silicon-111111?style=flat-square&logo=apple)](https://github.com/Cr3D0o/Elvora/releases/latest)
[![macOS](https://img.shields.io/badge/macOS-14%2B-111111?style=flat-square)](https://github.com/Cr3D0o/Elvora/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-stable-B7410E?style=flat-square&logo=rust&logoColor=white)](elvora-launcher/rust)

[Download](https://github.com/Cr3D0o/Elvora/releases/latest) · [Elvora: Open Road](#elvora-open-road) · [Build from source](#build-from-source) · [ARCANE engine](#arcane) · [Xbox runtime](docs/elvora-xbox-runtime.md) · [GTA VI on 4 GB cards](docs/gta6-4gb-runtime.md) · [Documentation](#documentation)

</div>

---

> [!IMPORTANT]
> **Elvora includes its own playable game.** **Elvora: Open Road** is an original native Rust
> title built from this repository and bundled in `Elvora.app`; it needs no external game files
> or runtime. **Elvora does not run PS5 titles end to end yet.** ARCANE, its built-in engine, is
> an execution spine under active construction. Nothing in this repository claims full
> compatibility, and no third-party game files are included.

## What is Elvora?

Elvora is one macOS app. It ships **Elvora: Open Road**, an original top-down city-driving game
written in Rust, and carries two console identities: **ARCANE** for PlayStation titles and
**ARCANE · Xbox** for Xbox titles. ARCANE is the built-in native Rust engine and the custom built
Rust Xbox launcher. Xbox Play also offers the VORTEX path, which runs the in-repository VIctory
runtime as a separate GPL process under Wine/D3DMetal; [`elvora-launcher/rust/victory/`](elvora-launcher/rust/victory/)
is part of this source repository and its Rust workspace, not an external checkout. See
[GTA VI on 4 GB cards](docs/gta6-4gb-runtime.md).
(`VX` remains the internal code prefix and persisted key for the VORTEX path.)

| | Part | What it does |
| --- | --- | --- |
| 🖥 | **[Launcher](elvora-launcher)** | A SwiftUI launcher with a PS5-style home screen: game library, updates, captures, parties, share play, controllers and settings. |
| 🏎 | **[Elvora: Open Road](#elvora-open-road)**, built in | An original native Rust title: a procedural neon city, arcade car physics, 12 beacons, HUD and minimap, all drawn by its own renderer, bitmap font and PNG writer. No third-party game assets or engines. It is first in the library and launches natively with Play, as Elvora's own built-in showcase instead of the external GTA VI / Americas path. |
| ⚙️ | **ARCANE · PlayStation**, built in | *Advanced Runtime for Compatibility And Native Execution* — a clean-room Rust engine: loader, guest memory, x86-64 interpreter, HLE boundary, filesystem, audio, input and launcher protocol. ARCANE has its own tested Metal window presenter and frame path for its own frames, but the current PlayStation play path still uses the relinker/MoltenVK bundle. |
| 🎮 | **ARCANE · Xbox**, native Rust session launcher | The custom built Rust Xbox launcher. Play starts `arcane xbox-start <title> --execute 1000000 --session --window`, resumes guest state in 1,000,000-instruction slices, stops on request and shows the latest `PresentX` frame in a Metal window (older unconsumed frames may be dropped). A bounded `arcane xbox-start` check without `--window` stays headless and reports `F ENTRY`/`H GFX`/`J RENDER`/`K START` with 0 frames. Elvora's launch exception permits this native session while compatibility is partial and the title may present no frame; it does not claim playability. Xbox Play also offers the in-repository VIctory VORTEX path (`elvora-launcher/rust/victory/`) under Wine/D3DMetal, a separate GPL process; see [GTA VI on 4 GB cards](docs/gta6-4gb-runtime.md). |
| ✨ | **ASTRIX Vision**, Rust frame generation | A native Rust Metal engine (`elvora-astrix`) owns the optical-flow and interpolation shaders, bounded texture pool, frame scheduling, GPU timing and scene/duplicate analysis. The Swift `AstrixVision` target keeps only the ScreenCaptureKit capture source and the Metal preview/controller UI. It is opt-in and off by default because it needs Screen Recording permission. |

Everything in the launcher, Elvora: Open Road, ARCANE and the native Xbox session path is native:
no Electron and no bundled Windows runtime binary. The optional VORTEX Xbox Play path drives the in-repository GPL VIctory source (`elvora-launcher/rust/victory/`) as a separate Wine process; it is not part of the native ARCANE
process. ARCANE has a genuine
Metal-backed D3D12.X device, real buffer/texture resources,
real DIRECT/COMPUTE/COPY command queues and genuine `MTLSharedEvent`-backed fences; the app-level
queue probe submits completed Metal command buffers and a verified blit fill, and the fence probe
waits on a real guest event after Metal completion. A real Metal window presenter (`arcane gpu-present`) presents synthetic test frames, `arcane run <elf> --present` presents the runtime's
software bring-up frames, and `arcane xbox-start --window` shows the latest `PresentX` frame in a
Metal window. General guest command-list lowering, title-produced game frames and gameplay remain
unimplemented, so no complete game frame is claimed.

## Current status

| Area | State |
| --- | --- |
| Launcher | **Usable.** Library, unlock pipeline, overlays, captures, parties and settings build and run on macOS 14+. |
| Built-in title | **Playable.** **Elvora: Open Road** ships inside `Elvora.app` as a native Rust app bundle and works with no game files, Wine or VIctory. |
| ARCANE engine | **Early.** ELF/PE loading, relocations, IAT/NID binding, host import dispatch (GDK and kernel32), TLS lifecycle, guest-created host threads with per-thread TEBs, a unified guest heap and a growing x86-64 interpreter run under tests. The D3D12.X device, Metal-backed buffer/texture resources, DIRECT/COMPUTE/COPY command queues and `MTLSharedEvent`-backed fences exist; general command-list draw lowering, GFX10 shader translation, general RDNA decoding, parts of AVX-256 arithmetic and the full GDK surface are not implemented. |
| ARCANE Xbox session | **Native Rust launcher, early.** Play starts `arcane xbox-start <title> --execute 1000000 --session --window`; the launcher owns start, streaming status, stop and quit, and the engine shows the latest `PresentX` frame in a Metal window. Elvora's native launch exception allows Play while compatibility is partial and the title may present no frame, so the session reports its exact stop instead of failing to launch. A separate bounded `xbox-start` check without `--window` stays headless and reports `F ENTRY`/`H GFX`/`J RENDER`/`K START` with 0 frames. Xbox Play also offers the VORTEX path using the in-repository VIctory runtime (`elvora-launcher/rust/victory/`, GPL-3.0-or-later) as a separate Wine process; Parts 9–10 reach the `Prestream` stage but still hit a title-generated-code access violation and Metal out-of-memory on this 8 GB Mac, so GTA VI is not playable there yet. See [GTA VI on 4 GB cards](docs/gta6-4gb-runtime.md). |
| ASTRIX Vision | **Rust engine, opt-in.** `elvora-astrix` compiles the Metal kernels and runs the bounded frame-generation pipeline in Rust; its Swift host only captures a real game window and presents the returned textures. Off by default; no synthetic frames when capture is absent. |
| Game compatibility | **Not claimed.** A real title still stops at an unsupported instruction, a guest breakpoint or an unbound library. |

The launcher's unlock pipeline uses a relinker/kernel toolkit that is not bundled in this
repository. `Settings → Engine` lists **ARCANE · PlayStation**, **ARCANE · Xbox** and the unlock
toolkit's version, or says when the toolkit is missing; there is no engine picker or download.
ARCANE is built and shipped with the app, but its native renderer is not yet wired into the
PlayStation unlock/play path. Performance work is tracked in
[docs/performance-lab.md](docs/performance-lab.md); this build has no measured GTA VI A/B run.
Elvora: Open Road is now the built-in showcase instead of the external GTA VI / Americas
path. User-supplied Xbox dumps are detected read-only. Xbox Play uses the VORTEX path with the
in-repository VIctory runtime (`elvora-launcher/rust/victory/`) as a separate Wine/D3DMetal process (or a configured checkout
set with `VICTORY_ROOT`); the native Rust ARCANE session remains the early native launch path.
No complete game frame or full compatibility is claimed yet. See
[GTA VI on 4 GB cards](docs/gta6-4gb-runtime.md).

## Install

1. Download **`Elvora-macOS.zip`** from the [latest release](https://github.com/Cr3D0o/Elvora/releases/latest).
2. Unzip and move `Elvora.app` to `/Applications`.
3. Requires **Apple silicon** and **macOS 14 (Sonoma)** or newer.

Releases are ad-hoc signed and ship `SHA256SUMS` plus `SHA256SUMS.sig`; the app is not Developer ID signed or notarized.

After installing, launch Elvora and choose **Elvora: Open Road** in the library. No game files,
Wine, VIctory or environment variables are needed for it.

## Elvora: Open Road

**Elvora: Open Road** is Elvora's own playable title and built-in showcase, replacing the external
GTA VI / Americas showcase path. It is built from `elvora-launcher/rust/titles/openroad` and carries no
third-party game files, images, fonts or engines. Drive with **WASD** or the **arrow keys**,
use **Space** for the handbrake, **R** to restart and **Esc** to quit. Collect all 12 beacons in a
procedural neon city; every run can use a new `--seed`.

The title runs as its own small app bundle beside the other bundled Rust programs. Its
simulation, software renderer, 5x7 bitmap font and RGBA PNG encoder are in Rust; only the macOS
window shell uses the system AppKit and QuartzCore frameworks through the `objc` binding already
in the workspace.

```sh
cd elvora-launcher/rust
cargo run --release -p elvora-openroad
cargo run --release -p elvora-openroad -- --headless 120 --seed 7 --dump /tmp/openroad.png
```

## Xbox Play (ARCANE session)

Xbox Play uses the custom built Rust ARCANE launcher. It needs no Wine, VIctory checkout or
environment variable. `Play in ARCANE` starts
`arcane xbox-start <title> --execute 1000000 --session --window`; the launcher streams status,
sends `stop` on standard input to end a session (standard-input EOF also ends it), and cancels the
child when Elvora quits. It waits up to 15 seconds for the current slice's exact stop report before
terminating the child. The session executes the mapped title in resumable instruction slices and
prints the exact compatibility report. The Metal window opens at 1280x720 and shows the latest
frame the title presents through `PresentX`, resizing its source textures to the frame; older
unconsumed frames may be dropped and are counted. A separate bounded check (`xbox-start` without
`--session`) stays headless by default and available in the Xbox panel as a short diagnostic.

Elvora has one explicit native launch exception for this path
(`ArcanePlay.allowsNativeLaunchWithoutFullCompatibility`): Play is allowed while compatibility is
partial and the title may present no frame. The exception never changes the compatibility report;
`Report.isPlayable` stays strict, and no gameplay, complete game frame or full boot is claimed. The
title is rewritten only where clean-room Rust code exists; the proprietary GTA VI executable is
never modified or reproduced, and unsupported code or imports stop with an exact report.

## VORTEX Xbox Play (in-repository VIctory runtime)

Elvora also offers Xbox Play through the VORTEX path: a separate Wine/D3DMetal process running
the 4 GB runtime at [`elvora-launcher/rust/victory/`](elvora-launcher/rust/victory/). The launcher passes its profile and
tuning, confirms the one local player, and stops the process cleanly. The runtime source, switch
sets and measurements are in this repository; a built in-repository checkout is preferred, and
an existing configured checkout still works. A packaged `Elvora.app` does not ship Wine,
D3DMetal or the runtime source, so set `VICTORY_ROOT` to a configured checkout for the VORTEX
route. [GTA VI on 4 GB cards](docs/gta6-4gb-runtime.md) explains the Windows 4 GB route, the
Apple silicon route, checkout lookup and the remaining world-load limit.

## Build from source

### Requirements

- macOS 14+ on Apple silicon
- Xcode 15+ / Swift 5.9+
- Stable Rust (`rustup`)
- Homebrew `llvm`, `lld` and `mingw-w64`, plus the `x86_64-pc-windows-gnullvm` Rust target, for the Windows VIctory runtime that `scripts/build-rust.sh` builds
- `cmake` and `ninja` only if you build an external toolkit

### Launcher

```sh
cd elvora-launcher
scripts/build-rust.sh         # build the Rust programs and ASTRIX engine library
swift run Elvora              # run in development
scripts/bundle.sh             # build dist/Elvora.app
```

### The launcher's Rust workspace

The ARCANE engine, the ASTRIX Vision engine (`elvora-astrix`), Elvora: Open Road, the read-only
Xbox tools, the conversion backend, the unlock supervisor and the separate GPL VIctory runtime
crates are members of one workspace under `elvora-launcher/rust`. The runtime keeps its own
GPL-3.0-or-later metadata and cross-build directory `victory/target/`. `scripts/build-rust.sh`
builds the programs the app carries, including ASTRIX's static library and the original title,
and builds the Windows `victory.exe` runtime.

```sh
cd elvora-launcher/rust
cargo test --workspace --locked
cargo check --workspace --locked
cargo run -q -p arcane -- hello
cargo run -q -p arcane -- selftest
cargo run --release -p xbox-detect --bin xbox-compat -- /path/to/dump
```

## ARCANE

ARCANE is the launcher's built-in engine and the native replacement for an external relinker/C++
runtime. It owns its loader, guest execution, import boundary and platform services; it does not
invoke a downloaded relinker or a Vulkan dylib. These commands run from `elvora-launcher/rust`:

```sh
cargo run -q -p arcane -- hello
cargo run -q -p arcane -- inspect <elf>
cargo run -q -p arcane -- xbox <dump-folder-or-image>
cargo run -q -p arcane -- xbox-map <dump> [--execute <n>]
cargo run -q -p arcane -- xbox-load <dump> [--execute <n>]
cargo run -q -p arcane -- xbox-stages <dump-folder-or-image>
cargo run -q -p arcane -- xbox-start <dump-folder-or-image> [--execute <n>] [--session] [--window]
cargo run -q -p arcane -- run <elf> [--root <game-root>] [--frames <n>]
```

Implemented and tested:

- Guest memory: one reserved space, labelled regions, `map`/`unmap`/`protect`, guest↔host translation, per-host-page protection union with W^X conflicts recorded.
- Loader: sections, BSS zero-fill, HIGHLOW and DIR64 relocations, IAT binding with resolved/unresolved reasons, TLS template and index.
- Host dispatch: every bound import token reaches a registered handler with guest memory access and the Microsoft x64 calling convention ([coverage matrix](docs/xbox-import-dispatch.md)); GDK and kernel32 thread exports are covered.
- Guest threads: `CreateThread` starts a real host thread with a stack and return sentinel allocated in the guest space, the start routine receives its parameter in `RCX`, and `WaitForSingleObject`/`CloseHandle` join and release handles.
- Unified heap: `XMemVirtualAlloc` allocates inside the loaded image's guest space, so the pointer it returns is directly readable and writable by guest code under the space's bounds and protections.
- TLS: callbacks run in order before entry with `DLL_PROCESS_ATTACH`; the main thread and `CreateThread` workers get their own TEB and zero-filled TLS block from the template.
- CPU: CMOVcc, SETcc, SHLD/SHRD, BSWAP, a verified SSE/SSE2 subset (`movups`, `movaps`, `movdqa`, `xorps`/`pxor`, `addps`, `ucomiss`/`comiss`), string operations with REP/REPE/REPNE and DF, `CPUID`, `RDTSC`, and the earlier interpreter subset.

Not implemented yet: general command-list draw lowering, GFX10 shader translation, general RDNA decoding, parts of AVX-256 arithmetic and SSE3+, x87, and a title-rendered game frame in the window. The D3D12.X device, its Metal buffer/texture backend, DIRECT/COMPUTE/COPY command queues, `MTLSharedEvent`-backed fences, the window presenter, command-list state recording and render-target clears, pipeline-state creation with native GFX10 stage decoding, and two-plane `PresentX` presentation are implemented. See [docs/elvora-xbox-runtime.md](docs/elvora-xbox-runtime.md) for the exact boundary.

## Architecture

```mermaid
flowchart LR
    L["Elvora Launcher<br/>SwiftUI"] --> U["Unlock pipeline<br/>Rust supervisor"]
    U --> B["Relinked game bundle"]
    L --> E["ARCANE engine<br/>built in"]
    L --> G["Elvora: Open Road<br/>Rust title built in"]
    E --> M["Guest memory · threads"]
    E --> H["ELF / PE loader · HLE"]
    L --> R["Xbox tools<br/>built in, read-only"]
    R --> P["Reports · memory plans"]
```

## Repository layout

```text
elvora-launcher/        the product: SwiftUI app and its one Rust workspace
  Sources/              launcher UI and ElvoraCore
  rust/Cargo.toml       the workspace that builds every Rust program the app ships
  rust/core/            SELF → ELF conversion backend and launcher decoding commands
  rust/codecs/          Rust game codecs (UnrealPak, ATRAC9 theme songs)
  rust/vortex/          VORTEX cache identity, hashing and quarantine
  rust/unlocker/        relink supervisor
  rust/engine/          ARCANE engine crates (arcane-*, elvora-self) and ASTRIX Vision (elvora-astrix)
  rust/titles/openroad/ original Rust title: Elvora: Open Road
  rust/krypta/          read-only game-processing toolkit
  rust/xbox/            read-only Xbox crates and tools (xbox-compat, xbox-stream, …)
  rust/victory/         in-repository 4 GB VIctory runtime source (GPL-3.0-or-later, separate process;
                        workspace member, cross-build in rust/victory/target/)
  scripts/              build, bundle and release
patches/                game patch descriptors (data only)
docs/                   design notes, runtime boundaries and investigations
```

## Documentation

| Document | Contents |
| --- | --- |
| [docs/elvora-xbox-runtime.md](docs/elvora-xbox-runtime.md) | Host mapper, interpreter subset, GDK modules, D3D12.X lowering, shaders and the remaining gaps |
| [docs/xbox-import-dispatch.md](docs/xbox-import-dispatch.md) | Import token → host handler pipeline, coverage matrix and dispatch invariants |
| [docs/elvora-memory-review.md](docs/elvora-memory-review.md) | Memory architecture review, allocator changes and the retain-and-harden decision |
| [docs/elvora-xbox-memory.md](docs/elvora-xbox-memory.md) | Xbox-to-Apple-silicon memory plan and runtime boundary |
| [docs/findings-macos-address-space.md](docs/findings-macos-address-space.md) | Why some titles cannot map their heaps on macOS |
| [docs/launcher-fixes.md](docs/launcher-fixes.md) | Launcher fixes and their tests |
| [docs/gta6-4gb-runtime.md](docs/gta6-4gb-runtime.md) | GTA VI on 4 GB cards: Windows Dathi v17 route, Elvora Xbox Play through the in-repository VIctory runtime (`elvora-launcher/rust/victory/`), checkout lookup order and measured limits |
| [docs/vortex-engine-2026-12-07.md](docs/vortex-engine-2026-12-07.md) | Historical VORTEX identity, the external VIctory comparison and performance evidence; current VORTEX Xbox Play uses the in-repository VIctory runtime (`elvora-launcher/rust/victory/`) |
| [elvora-launcher/rust/titles/openroad/README.md](elvora-launcher/rust/titles/openroad/README.md) | Elvora: Open Road: controls, headless rendering, PNG output and the original Rust title layout |
| [docs/releases/0.14.0-rc.1.md](docs/releases/0.14.0-rc.1.md) | 0.14.0-rc.1 release notes: two-plane PresentX frames, window delivery, command-list and pipeline-state recording, native GFX10 stage decoding, GPU residency policy and PS5 pthread attributes |
| [docs/releases/0.13.0-rc.1.md](docs/releases/0.13.0-rc.1.md) | 0.13.0-rc.1 release notes: native ARCANE Xbox Play only, logical frame clock and fatal worker wake-up, clean-room PS5 path and canary page, and Xbox memory benchmarks |
| [docs/releases/0.12.0-rc.1.md](docs/releases/0.12.0-rc.1.md) | 0.12.0-rc.1 release notes: expanded VORTEX Rust ownership, persisted prebuild store, VODKA-inspired slow report-window diagnostics, safe cache-layout fallback, and an Open Road Clippy/MSRV cleanup |
| [docs/releases/0.11.0-rc.1.md](docs/releases/0.11.0-rc.1.md) | 0.11.0-rc.1 release notes: Rust backend and VORTEX crate migration, pure-Rust ATRAC9 theme songs, removal of the vendored VIctory tree and bridge, and ARCANE's Metal window presenter |
| [docs/releases/0.10.0-rc.1.md](docs/releases/0.10.0-rc.1.md) | 0.10.0-rc.1 release notes: Elvora: Open Road as the built-in Rust showcase instead of the external Americas path, plus the pending ARCANE, KRYPTA and VORTEX changes |
| [docs/releases/0.8.3.md](docs/releases/0.8.3.md) | 0.8.3 release notes: ARCANE's offscreen Metal render pass and VX's per-title cache identity and non-destructive quarantine |
| [docs/releases/0.8.2.md](docs/releases/0.8.2.md) | 0.8.2 release notes: the runtime's GPU backend stays visible after exit, and the CPU/GPU split stated precisely |
| [docs/releases/0.8.1.md](docs/releases/0.8.1.md) | 0.8.1 release notes: Play after the first staging fixed, pre-start failures logged, and the runtime's GPU backend shown in the panel |
| [docs/releases/0.8.0.md](docs/releases/0.8.0.md) | 0.8.0 release notes: the reproducible VX frame measurement command, ARCANE's measured start throughput and the next-step plan |
| [docs/releases/0.7.1.md](docs/releases/0.7.1.md) | 0.7.1 release notes: the restored E2EE wire tag, relinker `Input:` paths relative to the dump, and a green full test suite |
| [docs/releases/0.7.0.md](docs/releases/0.7.0.md) | 0.7.0 release notes: ARCANE/VX engine identities, VX checkout default and the measurement-first performance lab |
| [docs/releases/0.6.1.md](docs/releases/0.6.1.md) | 0.6.1 release notes: ARCANE window, UCRT, virtual-memory and interpreter compatibility, and the exact D3D12.X device stop |
| [docs/releases/0.6.3-part-03-metal-resources.md](docs/releases/0.6.3-part-03-metal-resources.md) | 0.6.3 Part 3 release notes: genuine Metal buffers/textures, resource lifetime and the command-queue boundary |
| [docs/releases/0.6.4-part-04-metal-queues.md](docs/releases/0.6.4-part-04-metal-queues.md) | 0.6.4 Part 4 release notes: real Metal command queues and submission diagnostics |
| [docs/releases/0.6.5-part-05-metal-sync.md](docs/releases/0.6.5-part-05-metal-sync.md) | 0.6.5 Part 5 release notes: real Metal fences, queue signal/wait, guest event notification and the command-allocator boundary |
| [docs/releases/0.6.6-part-06-rdna2-shader.md](docs/releases/0.6.6-part-06-rdna2-shader.md) | 0.6.6 Part 6 release notes: a real GTA VI RDNA image-copy shader translated to MSL and dispatched through a genuine Metal compute pipeline |
| [docs/releases/0.6.7-part-07-command-allocator-command-list.md](docs/releases/0.6.7-part-07-command-allocator-command-list.md) | 0.6.7 Part 7 release notes: real D3D12.X command allocators, 133-slot command-list lifecycle and the next GTA VI command-list boundary |
| [docs/releases/0.6.0.md](docs/releases/0.6.0.md) | 0.6.0 release notes: ASTRIX Vision experimental Metal frame generation and the exact ARCANE qsort stop |
| [docs/releases/0.5.0.md](docs/releases/0.5.0.md) | 0.5.0 release notes: the bounded native ARCANE Xbox start and its measured stop |
| [docs/releases/0.4.0.md](docs/releases/0.4.0.md) | 0.4.0 release notes: the native ARCANE Xbox check gate and its measured blockers |
| [docs/releases/0.3.0.md](docs/releases/0.3.0.md) | 0.3.0 release notes: VIctory readiness, APFS symlink staging and the verified Account Picker frame |
| [docs/releases/0.2.0.md](docs/releases/0.2.0.md) | 0.2.0 release notes: the labelled Xbox play-through-VIctory action and its limits |
| [rust/engine/docs/ARCHITECTURE.md](elvora-launcher/rust/engine/docs/ARCHITECTURE.md) | ARCANE crate map and runtime design |
| [rust/engine/docs/REPLACEMENT.md](elvora-launcher/rust/engine/docs/REPLACEMENT.md) | What the native engine replaces, and what is still missing |
| [rust/xbox/docs/macos-compatibility.md](elvora-launcher/rust/xbox/docs/macos-compatibility.md) | Read-only compatibility preflight for Xbox dumps |

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first — it covers the build, the test commands and the rules for game data.

Please report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

Elvora is **source-available**, not open source. The proposed **Elvora Source-Available Licence 1.0** is in [LICENSE](LICENSE). It is a draft that has not been reviewed by an Australian intellectual-property lawyer, and it is not OSI-approved.

- **You may** inspect and learn from the source, modify it, build modified versions, and use them privately.
- **You may not** redistribute the original or a modified version, repackage or republish Elvora under another name, sell or commercially distribute it, or remove copyright and attribution notices without prior written permission.
- **Attribution** is required for any permitted published derivative: identify Elvora as the original project, preserve notices, identify your changes and do not imply endorsement.
- **Third-party material** keeps its own licence. See [THIRD_PARTY_NOTICES.md](elvora-launcher/THIRD_PARTY_NOTICES.md) and the licence texts under `elvora-launcher/THIRD_PARTY_LICENSES/`.
- **Prior releases** distributed under GPL-2.0 remain available under that licence. The new licence does not revoke rights already granted for those releases.

Permission requests go through the project's repository: [github.com/Cr3D0o/Elvora](https://github.com/Cr3D0o/Elvora). No private contact address is published here. Have the terms reviewed by qualified counsel before relying on them.

---

<div align="center">
<sub>Made by <a href="https://github.com/Cr3D0o">Credo</a>. Not affiliated with Sony Interactive Entertainment or Microsoft. Elvora ships no third-party game files; Elvora: Open Road is an original title built from this repository.</sub>
</div>

## External GPU memory spill

Elvora 0.15.0-rc.1 adds a disk-backed spill store on the Samsung T7 Shield (`/Volumes/T7 Shield/PS5/elvora_gpu_spill.bin`) for idle GPU resources Elvora owns. See [docs/elvora-external-gpu-spill.md](docs/elvora-external-gpu-spill.md). Run the in-app self-test from Settings -> Engine -> GPU Memory, or `elvora gpu-memory self-test`.

## Launcher memory relief and swap-out tuning

Elvora 0.16.0-rc.1 gives the launcher's own memory back to the Mac before and during an Xbox game
(`MemoryRelief.swift`: URL cache, decoded artwork and allocator pages), carries the bundled
bundled VIctory Part 10 runtime work (`elvora-launcher/rust/victory/`; per-value fence producers, crash mapping/register diagnostics,
unified host+GPU card-target admission, Wine unit/bookkeeping validation suite), and passes `VICTORY_SWAP_OUT=1` on the
8 GB ladder. GTA VI still stops in `Prestream` with a title `0xc0000005` and Metal OOM, so it is
not playable on this 8 GB Mac. See [GTA VI on 4 GB cards](docs/gta6-4gb-runtime.md) and
[docs/releases/0.16.0-rc.1.md](docs/releases/0.16.0-rc.1.md).
