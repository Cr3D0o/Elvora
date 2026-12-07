# Elvora 0.9.0-rc.13 — VORTEX naming and engine comparison

This development prerelease continues the 0.9 series. It is not a stable release.

## The Xbox layer is now VORTEX

- **VX is now VORTEX** — **V**irtualized **O**rchestration **R**untime for **T**ranslated **EX**ecution.
- VORTEX is Elvora's Xbox orchestration, caching and evidence layer. It prepares and manages the
  separate VIctory session; it does not execute guest code, link VIctory code or ship a Windows
  runtime.
- **ARCANE** remains the native internal engine. **VIctory** remains the separate
  GPL-3.0-or-later runtime under Wine and Metal. No VIctory code is linked into Elvora.

## Compatibility

The rename is product-facing only. Persisted `.vx` values, `VX*` Swift types and file names, l10n
keys, panel IDs, `VX_PERFORMANCE_MODE`, `ELVORA_VX_*`, cache and log paths remain unchanged.
Upstream VIctory names, executables, `VICTORY_*` variables and GPL notices are untouched.

## Comparisons and improvement candidates

- Adds `docs/vortex-engine-2026-12-07.md`, which covers both useful readings of “internal engine”:
  **VORTEX vs VIctory** and **ARCANE vs VIctory**.
- VORTEX is assessed as the policy, orchestration and evidence layer: cache identity, bounded
  preparation, shared heavy-job locking and startup evidence.
- ARCANE is assessed as the native engine: it has a real loader, interpreter, HLE boundary and a
  Metal-backed D3D12.X device path, but still lacks a presenter/presented frame, full support-DLL
  coverage and an RPF9 table-of-contents mounter.
- VIctory is assessed as the mature external runtime, with proposed improvements to driver-aware
  warm fingerprints, `warm-bad` invalidation, ordered selection, runtime-side memory caps and the
  timestamp contract.
- These are engineering recommendations. No FPS, frame-time, memory, CPU or GPU improvement was
  measured or shipped in this release.

## Verification

- Full Swift suite: **1,920 tests**, 35 expected skips, **0 failures**.
- Rust workspace: **620 tests**, **0 failures**.
- `scripts/test-release-version.sh`, `scripts/build-rust.sh` and the release Swift build passed.

No FPS, frame-time, memory, CPU or GPU improvement is claimed. The release is ad-hoc signed,
not Developer ID signed or notarized.
