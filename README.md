<div align="center">

<img src="elvora-launcher/Assets/ElvoraIcon.png" width="96" alt="Elvora icon" />

# Elvora

**A native macOS launcher, an original Rust game, and console compatibility work for Apple silicon.**

One app with the SwiftUI launcher, **Elvora: Open Road**, the clean-room **ARCANE** engine for PlayStation and Xbox work, **ASTRIX Vision** frame generation, and an optional **VORTEX** path through the in-repository **VIctory** runtime. No third-party game files are included.

[![Latest release](https://img.shields.io/github/v/release/Cr3D0o/Elvora?style=flat-square&label=release&color=111111)](https://github.com/Cr3D0o/Elvora/releases/latest)
[![License](https://img.shields.io/badge/license-source--available-111111?style=flat-square)](LICENSE)
[![macOS](https://img.shields.io/badge/macOS%2014%2B%20%C2%B7%20Apple%20silicon-111111?style=flat-square&logo=apple&logoColor=white)](https://github.com/Cr3D0o/Elvora/releases)
[![Rust](https://img.shields.io/badge/Rust-stable-B7410E?style=flat-square&logo=rust&logoColor=white)](elvora-launcher/rust)

[Download](https://github.com/Cr3D0o/Elvora/releases) · [Statistics](#statistics) · [Overview](#overview) · [Build from source](#build-from-source) · [Docs](docs/README.md) · [License](#license)

</div>

---

> **Status:** Elvora: Open Road is playable. ARCANE is early; full PS5 or Xbox compatibility and complete game frames are not claimed. The optional VORTEX path reaches `Prestream` for GTA VI but is not playable on this 8 GB Mac.

## Statistics

| Rust packages | Rust + Swift lines | Test cases in source | Markdown documents |
| :---: | :---: | :---: | :---: |
| **40** | **525,000** | **4,720** | **141** |

**63** release tags · **179** commits · **1,331** tracked files

*Snapshot of tracked files at commit `2df54fe` (1 January 2027). Test cases are static source counts, not test results. The 40 Rust packages span two Cargo workspaces; lines are 384,491 Rust and 140,509 Swift.*

## Overview

| Part | What it does |
| --- | --- |
| **Launcher** | Native SwiftUI home for the game library, updates, captures, parties, controllers and settings. |
| **Elvora: Open Road** | Original top-down city-driving game in Rust, bundled in `Elvora.app` with its own renderer, bitmap font and PNG writer. [Play and controls](elvora-launcher/rust/titles/openroad/README.md). |
| **ARCANE** | Clean-room Rust engine and native Xbox session launcher: loader, guest memory, x86-64 interpreter, HLE boundary, Metal-backed D3D12.X device, queues, fences and window presenter. General draw lowering and full GDK support are not complete. |
| **ASTRIX Vision** | Rust Metal frame-generation engine; off by default and needs Screen Recording permission. |
| **VORTEX / VIctory** | Optional Xbox Play path through the in-repository GPL-3.0-or-later VIctory runtime, a separate Wine/D3DMetal process. [Notes](docs/gta6-4gb-runtime.md). |

The packaged app does not ship Wine, D3DMetal or the VIctory runtime source; set `VICTORY_ROOT` to a configured checkout for VORTEX.

## Install

1. Download `Elvora-macOS.zip` from [Releases](https://github.com/Cr3D0o/Elvora/releases).
2. Unzip it and move `Elvora.app` to `/Applications`.
3. Requires **Apple silicon** and **macOS 14 (Sonoma)** or newer.

Builds are ad-hoc signed and not notarised. Release assets include `SHA256SUMS` and `SHA256SUMS.sig` where published. Launch **Elvora: Open Road** from the library; it needs no Wine or environment variables.

## Build from source

Requirements: macOS 14+ on Apple silicon, Xcode 15+ / Swift 5.9+, stable Rust, and Homebrew `llvm`, `lld` and `mingw-w64` plus the `x86_64-pc-windows-gnullvm` Rust target for the Windows VIctory runtime. Install `cmake` and `ninja` only for an external toolkit.

```sh
cd elvora-launcher
scripts/build-rust.sh
swift run Elvora
scripts/bundle.sh
```

```sh
cd elvora-launcher/rust
cargo check --workspace --locked
cargo test --workspace --locked
```

More commands and test rules are in [CONTRIBUTING.md](CONTRIBUTING.md).

## Repository layout

```text
elvora-launcher/          SwiftUI app and its main Rust workspace
  Sources/                launcher UI and ElvoraCore
  rust/                   ARCANE, ASTRIX, Elvora: Open Road, Xbox tools and VIctory
  rust/victory/           in-repository 4 GB VIctory runtime (GPL-3.0-or-later)
arcas/                    separate two-package Rust workspace
benchmarks/               runtime and performance measurements
docs/                     design notes, runtime boundaries and release notes
patches/                  game patch descriptors (data only)
```

## Documentation

- [Documentation index](docs/README.md) — every guide and release note
- [GTA VI on 4 GB cards](docs/gta6-4gb-runtime.md) — VIctory/VORTEX route and limits
- [Xbox runtime](docs/elvora-xbox-runtime.md) — ARCANE boundary and remaining gaps
- [External GPU memory spill](docs/elvora-external-gpu-spill.md) — T7 spill store and self-test
- [Elvora: Open Road](elvora-launcher/rust/titles/openroad/README.md) — controls and headless runs
- [0.16.0-rc.1 pre-release notes](docs/releases/0.16.0-rc.1.md) — launcher memory relief and bundled VIctory Part 10

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) for build, test and game-data rules. Report security problems privately as described in [SECURITY.md](SECURITY.md).

## License

Elvora is **source-available**, not open source. The proposed **Elvora Source-Available Licence 1.0** in [LICENSE](LICENSE) is a draft, has not been reviewed by a lawyer, and is not OSI-approved.

- You may inspect, modify and build Elvora for private use.
- You may not redistribute, repackage, sell or commercially distribute Elvora, or remove copyright or attribution notices, without written permission.
- Permitted published derivatives must credit Elvora, keep notices and identify changes.
- Third-party material keeps its own licence; see [THIRD_PARTY_NOTICES.md](elvora-launcher/THIRD_PARTY_NOTICES.md). Prior GPL-2.0 releases remain available under GPL-2.0.

Permission requests go through [the repository](https://github.com/Cr3D0o/Elvora). Have the terms reviewed by qualified counsel before relying on them.

---

<div align="center">
<sub>Made by <a href="https://github.com/Cr3D0o">Credo</a>. Not affiliated with Sony Interactive Entertainment or Microsoft.</sub>
</div>
