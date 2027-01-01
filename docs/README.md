# Documentation

Design notes, compatibility boundaries and investigations for Elvora. The [README](../README.md)
covers the project overview and build steps.

| Document | Contents |
| --- | --- |
| [gta6-4gb-runtime.md](gta6-4gb-runtime.md) | GTA VI on 4 GB cards: bundled VIctory runtime (`elvora-launcher/rust/victory/`), Windows Dathi v17 route, Elvora Xbox Play/VORTEX route, checkout lookup order and measured limits |
| [elvora-xbox-runtime.md](elvora-xbox-runtime.md) | Xbox host mapper, x86-64 interpreter subset, GDK HLE modules, D3D12.X command lowering, Metal shader emission and the exact remaining gaps |
| [elvora-custom-runtime.md](elvora-custom-runtime.md) | Custom runtime GPU page manager (64 KiB pages, buddy allocator, GPU VA aliasing, soft-budget logical residency) and RDNA decode-to-IR optimization passes with limits |
| [elvora-gpu-residency.md](elvora-gpu-residency.md) | GPU working-set budget, soft cap overflow telemetry and bounded exact-match idle cache |
| [elvora-external-gpu-spill.md](elvora-external-gpu-spill.md) | External GPU spill to the Samsung T7: store format, policy, Metal staging, ARCANE D3D12 hook, dashboard, measured self-test/benchmark and limits |
| [xbox-import-dispatch.md](xbox-import-dispatch.md) | Import token → host handler pipeline, coverage matrix and dispatch invariants |
| [xbox-support-dlls.md](xbox-support-dlls.md) | Support-DLL mapping, export-directory parsing, guest-export and dynamic resolution, measured import counts and limits |
| [elvora-xbox-memory.md](elvora-xbox-memory.md) | Xbox-to-Apple-silicon memory comparison, the implemented plan and the runtime boundary |
| [elvora-memory-review.md](elvora-memory-review.md) | Memory architecture investigation, option scores, the retain-and-harden decision and its evidence |
| [findings-macos-address-space.md](findings-macos-address-space.md) | Why some titles cannot map their heaps on macOS, with the experiments run |
| [launcher-fixes.md](launcher-fixes.md) | Three launcher fixes, with their tests |
| [windows-game-path-2026-12-09.md](windows-game-path-2026-12-09.md) | Scope and estimate for a third platform: owned Windows titles in the library, started through the user's own Wine |
| [vortex-engine-2026-12-07.md](vortex-engine-2026-12-07.md) | Historical VORTEX identity, the comparison with the external VIctory runtime, and evidence-based improvements for both layers; current runtime is the in-repository `elvora-launcher/rust/victory/` workspace member |
| [rank6-performance-evidence.md](rank6-performance-evidence.md) | Rank 6 unified frame/pipeline/system evidence, A/B gates, JSON format, panel/CLI surfaces and the real menu example |
| [vx-warmup-2026-12-07.md](vx-warmup-2026-12-07.md) | Rank 7 warm/prebuild guardrails: cache identity and fingerprints, scoped ledgers, locks, timeouts, failure recovery, commands and 8 GB limits |
| [theme-system.md](theme-system.md) | Theme model, appearance recipes, gallery previews, Studio, presets, persistence and accessibility |
| [astrix-rust-engine-2026-12-18.md](astrix-rust-engine-2026-12-18.md) | ASTRIX Vision moved to the native Rust Metal engine; C ABI boundary, removed Swift engine, defaults and verification |
| [elvora-overhaul-scorecard-2026-12.md](elvora-overhaul-scorecard-2026-12.md) | Compatibility scorecard and the work still outstanding |
| [victory-elvora-engineering-audit-2026-12-03.md](victory-elvora-engineering-audit-2026-12-03.md) | VIctory-macOS architecture and licensing audit, Elvora comparison, four-system map and the measured XMem/ASTRIX implementation |
| [xbox-architecture-alignment-2026-12-03.md](xbox-architecture-alignment-2026-12-03.md) | VIctory source status after the takedown, exact loader/runtime/GPU comparison, process-wide TLS registry, host-execution decision, licensing and current blockers |
| [releases/0.14.0-rc.1.md](releases/0.14.0-rc.1.md) | 0.14.0-rc.1 release notes: two-plane PresentX frames, window delivery, command-list and pipeline-state recording, native GFX10 stage decoding, GPU residency policy and PS5 pthread attributes |
| [releases/0.15.0-rc.1.md](releases/0.15.0-rc.1.md) | 0.15.0-rc.1 release notes: external GPU memory spill on the Samsung T7, Metal staging readback/upload, D3D12 idle-buffer spill and restore, GPU Memory dashboard, CLI and measured self-test/benchmark |
| [releases/0.16.0-rc.1.md](releases/0.16.0-rc.1.md) | 0.16.0-rc.1 release notes: launcher memory relief, swap-out tuning setting, Xbox Play through the bundled VIctory VORTEX runtime, and work-in-progress native GFX10 shader lowering |
| [releases/0.13.0-rc.1.md](releases/0.13.0-rc.1.md) | 0.13.0-rc.1 release notes: native ARCANE Xbox Play only, logical frame clock and fatal worker wake-up, clean-room PS5 path and canary page, and Xbox memory benchmarks |
| [releases/0.12.0-rc.1.md](releases/0.12.0-rc.1.md) | 0.12.0-rc.1 release notes: expanded VORTEX Rust ownership, persisted prebuild store, VODKA-inspired slow report-window diagnostics, safe cache-layout fallback, and an Open Road Clippy/MSRV cleanup |
| [releases/0.11.0-rc.1.md](releases/0.11.0-rc.1.md) | 0.11.0-rc.1 release notes: Rust backend and VORTEX crate migration, pure-Rust ATRAC9 theme songs, removal of the vendored VIctory tree and bridge, and ARCANE's Metal window presenter |
| [releases/0.10.0-rc.1.md](releases/0.10.0-rc.1.md) | 0.10.0-rc.1 release notes: Elvora: Open Road as the built-in original Rust showcase instead of the external Americas path, plus the pending ARCANE, KRYPTA and VORTEX changes |
| [releases/0.5.0.md](releases/0.5.0.md) | 0.5.0 release notes: the bounded native ARCANE Xbox start, its measured stop and zero frames |
| [releases/0.4.0.md](releases/0.4.0.md) | 0.4.0 release notes: the native ARCANE Xbox check gate and its measured blockers |
| [releases/0.3.0.md](releases/0.3.0.md) | 0.3.0 release notes: VIctory readiness, APFS symlink staging and the verified Account Picker frame |
| [releases/0.2.0.md](releases/0.2.0.md) | 0.2.0 release notes: the labelled Xbox play-through-VIctory action, its lifecycle and its limits |

The engine and Xbox documentation lives with the launcher's Rust workspace:

- [elvora-launcher/rust/titles/openroad/README.md](../elvora-launcher/rust/titles/openroad/README.md)
- [elvora-launcher/rust/engine/docs/ARCHITECTURE.md](../elvora-launcher/rust/engine/docs/ARCHITECTURE.md)
- [elvora-launcher/rust/engine/docs/REPLACEMENT.md](../elvora-launcher/rust/engine/docs/REPLACEMENT.md)
- [elvora-launcher/rust/xbox/docs/architecture.md](../elvora-launcher/rust/xbox/docs/architecture.md)
- [elvora-launcher/rust/xbox/docs/macos-compatibility.md](../elvora-launcher/rust/xbox/docs/macos-compatibility.md)
- [elvora-launcher/rust/xbox/docs/supported-formats.md](../elvora-launcher/rust/xbox/docs/supported-formats.md)
- [elvora-launcher/rust/victory/README.md](../elvora-launcher/rust/victory/README.md)
