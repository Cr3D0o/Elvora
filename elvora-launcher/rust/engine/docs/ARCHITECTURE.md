# Elvora Engine architecture

## Scope

The engine is the native PS5 compatibility runtime for macOS on Apple silicon. It is not a
frontend and not a repackaging of AnyPS5. The launcher remains the UI and orchestrator; the engine
is built into it and runs as its own signed process that receives an image, a contained game root
and settings.

The full replacement target is described in [REPLACEMENT.md](REPLACEMENT.md). This document
records the architectural decisions and the current verified boundary.

## Current boundary

```text
SELF/ELF -> loader -> relocations -> HLE registry -> guest call -> native host -> guest return
                              |                              |
                              +-- exact missing-import error |
                                                             v
                                            software GPU / audio / input reference services
```

The engine does **not** invoke a downloaded C++ relinker, AnyPS5 library or MoltenVK dylib. The
existing Rust conversion backend and the engine share `elvora-self`; the backend still owns the
archive/PFS conversion path, which is packaging rather than guest runtime.

## Decisions

### One runtime process

The launcher spawns the engine rather than linking it. This isolates GPU device loss, JIT faults
and guest crashes from SwiftUI. The protocol is typed and versioned; a control-channel EOF becomes
a shutdown signal when fd transport lands.

### Own resolver, not the host dynamic linker

Guest imports are resolved by `(module code, library code, NID)`. The loader writes reserved host
tokens into the guest GOT and the CPU dispatches those tokens into the Rust HLE registry. Guest
code never executes a Mach-O address, and a missing import fails with its exact identity. This
avoids tying compatibility to `dlopen` and host symbol namespaces.

### Native arm64

Guest x86-64 is translated to AArch64. Rosetta is only an optional differential-test oracle, never
the shipping architecture. The correctness interpreter is the reference. The Part 4 JIT is an
opt-in layer beside it and does not replace the `CpuBackend` contract yet.

### Guest memory

One large `PROT_NONE` reservation, lazily committed in host pages. The loader maps `PT_LOAD`,
zeroes BSS, validates entry and applies page protections. Alias/MMIO tracking and guest stacks/TLS
are later layers. The engine never assumes a fixed macOS address is free; it reserves first.

### Platform services

`arcane-platform` owns the platform contracts:

- `fs::GameRoot`: read-only, canonical containment and symlink escape rejection.
- `gpu::GpuBackend`: reference software clear/triangle and a readable RGBA frame. On macOS,
  `MetalBackend` also owns the real `MTLDevice`; `MetalFrameRenderer` reuses one offscreen target,
  two buffers and one queue, and `MetalPresenter` presents RGBA8 frames to an `NSWindow` +
  `CAMetalLayer` drawable through the reusable Metal pipeline. There is no wgpu backend.
- `shader_cache`: versioned shader identity, SHA-256 key, atomic disk entries, integrity checking,
  eviction and corruption recovery. The Metal compute path uses it for translated MSL; persistent
  compiled binary archives are disabled because the writer crashes this host.
- `audio::AudioMixer`: bounded sample queue with drop accounting; CoreAudio callback later.
- `input::PadState`: deterministic button/stick/trigger merging and clamping; HID/remote backends
  later.

These reference implementations make the runtime testable without a display, sound device or
controller. They do not claim PS5 hardware semantics.

### Graphics and shaders

The AGC/PM4 command processor and RDNA shader translation are the long pole. The runtime currently
uses `SoftwareGpu`; the Metal layer is an offscreen primitive/probe path plus a windowed presenter.
Part 9 adds a reusable 1-target/2-buffer/1-queue frame path, safe submit/wait ownership and a
readback-free completion path. It also removes native Metal work from empty D3D12 submissions.
A Metal presenter (`arcane-platform::presenter`) now owns a resizable `NSWindow`/`CAMetalLayer`,
two reused RGBA8 source textures, a cached fullscreen pipeline, bounded in-flight frames and
`presentDrawable`; `arcane gpu-present` presents synthetic test frames, and `Engine::run_with_frame_sink`
feeds the runtime's software bring-up frames to the presenter through `arcane run --present`.
Xbox `xbox-start --window` publishes the latest successful guest `PresentX` frame to the same
presenter on the main thread (older unconsumed frames may be dropped). These paths report CPU timings only. General guest command-list lowering and
title-rendered game frames are still missing, as are
deterministic command/state tests; do not promise a playable commercial title before resource aliasing,
synchronization and shader numerics have tests. Vulkan/KosmicKrisp is a later backend option, not a
shortcut around the command processor.

### HLE

HLE libraries are normal Rust modules registered by exact import identity. Each implementation is
a contract with tests for arguments, sizes, error ordering and state transitions. Unknown
functions fail; no silent success stub is permitted in a compatibility path.

### Licensing and clean room

The Elvora Source-Available Licence (see the root `LICENSE`). Dependencies are licence-audited. No copied NID tables, compatibility-runtime source, SDK
headers, firmware, decrypted executables or game data. Public behavior claims are recorded with
sources; unknown behavior remains unknown.

## Current crates

| Crate | Responsibility |
| --- | --- |
| `arcane-nid` | clean-room NID encoding and debug name index |
| `arcane-abi` | addresses, import keys, host registry, alignment |
| `elvora-self` | SELF/fSELF unwrap and structural validation |
| `arcane-elf` | bounded ELF64, PS5 imports, RELA/JMPREL |
| `arcane-mem` | reserved guest arena and checked protections |
| `arcane-loader` | PT_LOAD/BSS, entry/protection validation, import extraction/binding |
| `arcane-cpu` | interpreter, decoder, ARM64 translator, opt-in JIT |
| `arcane-hle` | exact import registry and HLE installation |
| `arcane-platform` | filesystem, software GPU, Metal frame renderer and window presenter, audio, input |
| `arcane-runtime` | image/session orchestration and frame production |
| `arcane-protocol` | versioned launcher messages |
| `arcane-xbox` | read-only Xbox/GTA VI compatibility and memory-plan bridge |
| `arcane` | `ARCANE` executable |

The public x86-64 decoder and instruction IR live in `arcane-cpu::x86`. Coverage, diagnostics,
tests and the decoder baseline are in [x86-decoder.md](x86-decoder.md). It is not yet wired into
the interpreter's execution path.

The scalar x86-64 to ARM64 backend lives in `arcane-cpu::arm64`. It consumes that IR and emits
AAPCS64 basic blocks. Coverage and the generated-code ABI are in
[x86-to-arm64.md](x86-to-arm64.md).

The Part 4 dynamic JIT lives in `arcane-cpu::jit`. It decodes blocks with Part 2, executes cold
blocks in the interpreter until a hotness threshold, translates hot blocks with Part 3 and the
Part 6 optimiser, publishes immutable RX pages, and dispatches Next/Jump/Call/Return with budgets.
The Part 5 persistent cache stores only verified translations in a bounded, versioned on-disk
namespace and restores them before decode/translation on a later launch. The cache still publishes
through the RX page path; it never executes file bytes directly. All layers are opt-in and are
**not** wired into `Engine::run`; the existing compatibility pipeline is unchanged. Part 6 adds safe
local peepholes, liveness-based prologue/epilogue and direct guest-register lowering; the
unoptimised `translate` path remains the differential reference. Executable-memory rules,
validation, measurements and limitations are in [jit.md](jit.md); cache format, identity, eviction
and integrity rules are in [jit-cache.md](jit-cache.md); optimisation coverage and before/after
numbers are in [part6-optimisation.md](part6-optimisation.md); the Part 7 fixed translation pool,
parallel batch publication and executable-page leases are in
[part7-concurrency.md](part7-concurrency.md). Part 8 adds the tested SSE/SSE2 and AVX subset, the
q8..q23 vector mapping, lazy vector-register caching and SIMD benchmark evidence in
[part8-simd.md](part8-simd.md). Part 9 audits the graphics boundary, reuses the offscreen Metal
frame resources, removes empty D3D12 submissions and measures synthetic frame latency in
[part9-graphics.md](part9-graphics.md). Part 10 adds the shader identity/cache layer, per-key
compile deduplication, bounded async compilation and translated-MSL persistence in
[part10-shaders.md](part10-shaders.md). The Metal binary-archive writer is disabled because it
crashes this host. Part 11 adds labelled frame-time statistics, evidence-based bottleneck diagnosis,
opt-in JIT phase timing, null-by-default unavailable GPU metrics and the `arcane profile` JSON/human
report family in [part11-performance.md](part11-performance.md). Its frame and JIT suites are
synthetic; it does not measure a presented game frame or a Rosetta-equivalent run. Part 12 adds native
`BSWAP` lowering, a default interpreter fallback for hot blocks that the ARM64 backend rejects,
exact unsupported-instruction context, and the family-level `arcane cpu-coverage` matrix in
[part12-compatibility.md](part12-compatibility.md). Part 13 adds an opt-in adaptive
profile-guided JIT layer with bounded hot-path profiles, Levels 0–3, a straight-line Level 3
superblock, staged page replacement, cooldowns and maintenance budgets in
[part13-adaptive.md](part13-adaptive.md). It has no game dump or trace. The JIT is still not wired
into a graphics submission or game path, and full SSE3/SSE4/AVX2 parity, a presented game frame and
game measurements remain outside the current boundary.

## Milestones and exit criteria

See [REPLACEMENT.md](REPLACEMENT.md#milestones). The next gate is M2: load a real `sce_module`
graph. SELF handling moved into `elvora-self`; M1's relocation/HLE spine is present and tested.

The Xbox path is intentionally separate from the PS5 loader. `arcane xbox <dump>` runs
`xbox-detect` read-only and reports the PE image's preferred base, entry, protections, TLS and
relocations. It does not map a PE, execute x86-64, or provide GDK/D3D12.X services. See
[`docs/elvora-xbox-memory.md`](../../../../docs/elvora-xbox-memory.md).

## Risks

1. **HLE breadth and signature archaeology.** Largest long-term effort; coverage must be driven
   by exact imports and contract tests.
2. **Graphics/shader fidelity.** AGC/PM4, resource aliasing, synchronization and RDNA numeric
   behavior dominate.
3. **CPU translation correctness.** TSO, SSE/AVX, x87, faults, TLS, fibers and self-modifying code.
4. **macOS address space and JIT entitlements.** Reserve, probe and sign deliberately. The Part 4
   JIT uses anonymous RX pages in tests; a hardened signed launcher still needs an entitlement
   probe and an interpreter fallback (`docs/jit.md`). The Part 5 cache is not a substitute for that
   probe: it supplies verified bytes, and publication can still fail (`docs/jit-cache.md`). The
   Part 7 page lease prevents reclamation during a call, but it does not grant a JIT entitlement.
5. **Rosetta is temporary.** Keep it out of the shipping path.
6. **Performance is unproven.** Measure against the old engine on identical hardware/title. The
   Part 5 cache has synthetic block measurements only. Part 9 has synthetic offscreen Metal probe
   measurements, and `gpu-present` reports CPU upload/encode/wait timings for synthetic presented
   frames, not GPU time. Part 10 has synthetic compute-shader compile and cache measurements only;
   there is no guest-rendered game frame, game FPS, 1%-low, shader-stutter or GPU-utilisation
   measurement yet. Part 11 has synthetic offscreen frame and JIT profiles only; Part 13 has a
   synthetic adaptive level benchmark only. Neither reports game FPS, per-frame game lows or a
   Rosetta comparison.
