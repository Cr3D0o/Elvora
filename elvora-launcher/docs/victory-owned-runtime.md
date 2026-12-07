# Elvora-owned VIctory runtime build

Elvora owns the **build and verification** of the separate GPL VIctory runtime. It does not
link VIctory into `Elvora.app`: the game and the translator are x86-64 Windows PE code under
Wine, and VIctory is GPL-3.0-or-later.

## Build once

```sh
cd elvora-launcher
scripts/build-victory.sh
# optional: VICTORY_SOURCE=/path/to/VIctory-macOS scripts/build-victory.sh
```

This runs the updated `tools/macos/victory.sh` with `VICTORY_BUILD_ONLY=1`, then writes
`target/elvora-victory-runtime.json` with:

- source HEAD and a content/stat fingerprint of every dirty path;
- Cargo target and relative executable path;
- executable size, SHA-256 and mtime;
- optional `d3d12.dll`/`dxgi.dll` hashes for `VICTORY_HOST=metal`.

The default source is the vendored checkout. To use that owned runtime from the launcher,
point `VICTORY_ROOT` at `third_party/victory-macos` (or update the external checkout's
`tools/macos/victory.sh` first). An older external checkout does not understand the skip
variables. `VXRuntimeManager.inspect(root:)` verifies that record again before a launch. Only a verified
record sets `VICTORY_SKIP_BUILD=1` and `VICTORY_RUNTIME_TARGET_DIR`; otherwise `victory.sh`
builds normally. This avoids the runtime Cargo build invocation on every Play and falls back
safely after a source or binary change. It does not bypass the separate `cargo xtask
wide-stores` step when a fault-tracked title has no wide-store lists yet.

## Measured build-script overhead

On this checkout, a `VICTORY_BUILD_ONLY=1` no-op Cargo pass took **0.10–0.19 s** across three
runs; the verified skip path took **0.01–0.02 s** before the build-record check. The check
itself stats the dirty paths and the executable, so it is not free; this is launch overhead,
not a claim about frame times.

## Boundary

- No VIctory crate is in Elvora's Cargo workspace or `Package.swift`.
- The runtime is not copied into `Elvora.app`.
- The GPL source and complete corresponding source remain available beside the build.
- A true native Elvora engine (ARCANE) is a separate, multi-stage project; an in-process
  `victory.exe` is not possible without porting the Windows runtime.
