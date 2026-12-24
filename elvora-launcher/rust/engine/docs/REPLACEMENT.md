# Replacing the external engine

This document is the scope contract for the Rust engine. It exists so "replace the engine" means
something testable, rather than a collection of Rust shims around the old runtime.

## The target

Elvora must launch one signed, native arm64 Rust process that owns the entire PS5 runtime path:

```text
launcher (SwiftUI)
  │ image + game root + settings + session channel
  ▼
arcane (Rust)
  ├── container/image/module loader
  ├── guest CPU + memory + threads
  ├── HLE system libraries
  ├── AGC/PM4 + shader graphics path
  ├── CoreAudio + pad + filesystem
  └── diagnostics, compatibility probes, frame loop
```

The external toolkit was a relinker plus a native C++ runtime and HLE library set. The replacement
therefore cannot be only an ELF parser or a launcher patch. The complete ownership boundary is
listed below.

## Component map

| Domain | Required responsibility | Rust home | State |
| --- | --- | --- | --- |
| Container | SELF/fSELF unwrap, hashes, layout validation | `elvora-self` | unwrap + structural checks; launcher/runtime share it |
| Image | ELF64 program/dynamic headers, TLS, RELA/RELR | `arcane-elf`, `arcane-loader` | ELF + RELA/JMPREL import path |
| Modules | `.prx` loading, SONAME graph, exports/imports, initialization ordering | not yet | not started |
| Memory | reserved arena, page protection, aliases, write tracking, guest stacks/TLS | `arcane-mem` | arena + protections; aliases/watch not started |
| CPU | x86-64 decode, native arm64 translation, TSO/barriers, faults, TLS, threads | `arcane-cpu` | interpreter + tested JIT, optimizer, cache, interpreter fallback and opt-in adaptive profile-guided levels; not wired into `Engine::run` |
| HLE core | libkernel/libc, time, sync, threads, APR/AMM, error contracts | `arcane-hle` | registry + one host-call spine; libraries not started |
| HLE services | VideoOut, AudioOut, Pad, SaveData, Net, NP, dialogs, decoders | not yet | not started |
| Graphics | AGC packet builders, PM4 processor, RDNA shader translation, Metal/Vulkan resources | `arcane-platform::gpu`, `presenter` and `shader_cache` reference only | software clear/triangle; real Metal offscreen probe and reusable frame path (Part 9); shader identity/cache and translated-MSL persistence (Part 10); resizable `NSWindow`/`CAMetalLayer` presenter with reusable textures and `presentDrawable`; runtime software frames delivered through `run_with_frame_sink` and `arcane run --present`; Xbox `PresentX` frames delivered through `xbox-start --window`; AGC/PM4, general RDNA translation, guest command-list lowering and title-rendered game frames not started |
| Audio | CoreAudio callback, mixing, resampling, ATRAC9 | `arcane-platform::audio` reference only | bounded mixer; device backend not started |
| Input | DualSense/HID, keyboard mapping, remote pad merge | `arcane-platform::input` reference only | deterministic state/merge; HID not started |
| Filesystem | FIOS2/PFS, mounts, overlays, read-only game root, saves | `arcane-platform::fs` | contained read-only root; game filesystem shims not started |
| Diagnostics | traces, import coverage, crash envelope, replay/probe reports | runtime/protocol beginnings | protocol + explicit missing imports; Part 11 has synthetic frame/JIT profiles, Part 12 adds exact unsupported bytes/registers and a coverage matrix, and Part 13 adds adaptive profile/recompile diagnostics; no presented-game or Rosetta measurement |
| Launcher | child process, hello/initialize/job events, fd passing, cancellation | `arcane-protocol`, `arcane` | CLI protocol + runtime; Swift integration not started |

## What the current spine actually proves

1. A decrypted SELF/fSELF is unwrapped with bounds, layout and entropy checks; a bare ELF is
   accepted directly.
2. The session verifies the image SHA-256 from `Initialize`, loads exactly its image/game-root
   paths and rejects a mismatch before parsing.
3. A bounded ELF reader validates loadable segments and exposes PS5 import identities.
4. The loader maps `PT_LOAD`, zeroes BSS, validates entry and page-protects code/data.
5. `DT_JMPREL`/`DT_RELA` relocations are parsed, imports are extracted by symbol index, and
   `JUMP_SLOT`/`GLOB_DAT` slots are bound to HLE tokens after every slot is preflighted.
6. The HLE registry keys implementations by exact module/library/NID identity; an unknown import
   returns an error with that identity, and no slot is written on that failure.
7. The interpreter owns a checked guest stack, `call`/`ret`, `FF 15`/`FF 25` GOT calls and a
   reserved-token host boundary.
8. The runtime loads an image, binds HLE, executes, and produces deterministic software RGBA
   frames. The real Metal layer is an offscreen primitive probe; it does not present a game frame.
9. The protocol module emits a versioned hello and typed session/job messages.

That is a real engine spine. It is not commercial compatibility.

## Why the remaining work is large

The external architecture is dominated by two things that a loader rewrite does not remove:

- **HLE breadth and semantics**: hundreds of library groups and thousands of exports, with
  signatures and error ordering that must be established from public contracts and tests.
- **Graphics**: AGC/PM4 submission, resource/state tracking, image tables, and RDNA shader
  semantics. A Rust rewrite changes the implementation language, not the amount of GPU behavior
  that must be reproduced.

The CPU side adds x86-64 TSO, unsupported-instruction lowering, TLS, fibers/unwinding and
self-modifying code. The module graph adds cross-module symbol resolution and initialization
ordering. Each is a phase with its own tests.

## Migration gates

The launcher must not switch to the Rust engine until all of these are true:

1. The engine is embedded and signed in `Elvora.app`; no downloaded executable or dylib is run.
2. The image and module hashes are checked; game files are read through a contained root.
3. The engine owns the window, audio device and controller lifecycle behind its platform traits.
4. A homebrew or lawful fixture boots through the engine and renders a first frame.
5. A named title passes a recorded smoke test: boot, menu, one gameplay frame, clean exit.
6. Cancellation, crash envelope, missing-import coverage and a hang watchdog are tested.
7. Performance is measured on the same Mac/title/settings as the old engine.

Until then, the existing launcher path remains the shipping path and the Rust engine is the
replacement under construction. This is intentional: switching the product to an unverified
runtime would be worse than keeping the old one during bring-up.

## Clean-room policy

The engine may be informed by public architectural descriptions and public API names, but it must
not copy implementation code, NID tables, firmware, decrypted images, game data, saves or keys.
NIDs are computed from names with the public algorithm. Public claims are recorded with their
source in `docs/ARCHITECTURE.md`; unknown behaviors are marked unknown, not guessed.

## Milestones

| Gate | Deliverable | Exit criterion |
| --- | --- | --- |
| M0 | ELF/import inventory | Real image facts and exact missing-import report |
| M1 | relocation + HLE spine | Fixture calls a host import and returns through guest code |
| M2 | module graph | Real `sce_module` graph loads and initializes (container input is in place) |
| M3 | CPU backend | Native arm64 executes a homebrew fixture without Rosetta |
| M4 | first guest frame | Metal presenter (exists) + minimal AGC/PM4 + simple shader |
| M5 | first bootable title | Menu and one playable frame with tracked HLE coverage |
| M6 | playable release | Named title matrix, crash/cancel/perf gates, launcher switch |
