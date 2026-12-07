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
- the GPU host (`d3d12` or `metal`) and diagnostics setting the build targeted;
- Cargo target and relative executable path;
- executable size, SHA-256 and mtime;
- optional `d3d12.dll`/`dxgi.dll` hashes for `VICTORY_HOST=metal`.

The default source is the vendored checkout. To use that owned runtime from the launcher,
point `VICTORY_ROOT` at `third_party/victory-macos` (or update the external checkout's
`tools/macos/victory.sh` first). An older external checkout does not understand the skip
variables; `build-victory.sh` rejects it instead of running its launch path, so update that
checkout before setting `VICTORY_SOURCE` to it. The mouse input added to the vendored runtime
is available through the vendored `VICTORY_ROOT` path until the external checkout receives the
same source update; a normal external-first launch does not select it automatically. `VXRuntimeManager.inspect(root:)` verifies that record again before a launch,
including that its host matches the host the next launch would use. Only a verified
record sets `VICTORY_SKIP_BUILD=1` and `VICTORY_RUNTIME_TARGET_DIR`; otherwise `victory.sh`
builds normally. This avoids the runtime Cargo build invocation on every Play and falls back
after the source or binary changes described in the trust model below. It does not bypass the
separate `cargo xtask wide-stores` step when a fault-tracked title has no wide-store lists yet.

## Measured build-script overhead

On this checkout, a `VICTORY_BUILD_ONLY=1` no-op Cargo pass took **0.10–0.19 s** across three
runs; the verified skip path took **0.01–0.02 s** before the build-record check. The check
itself stats the dirty paths and the executable, so it is not free; this is launch overhead,
not a claim about frame times.

## Trust model

The launch check is an integrity cache, not a security boundary. A changed executable mtime
falls back to its SHA-256; an unchanged mtime/size is trusted so a Play does not read 100 MB.
Dirty source files are checked with a whole-second mtime/size stamp first and a content hash
only when that stamp changes. A same-second, same-size edit can therefore evade the cheap
check. If git is unavailable at launch, a record with a known source is stale; a record
explicitly written without git (`unknown` source fields) is the only unverified build accepted.
Target and executable paths are resolved through symlinks before containment is checked.

## Boundary

- No VIctory crate is in Elvora's Cargo workspace or `Package.swift`.
- The runtime is not copied into `Elvora.app`.
- The GPL source and complete corresponding source remain available beside the build.
- A true native Elvora engine (ARCANE) is a separate, multi-stage project; an in-process
  `victory.exe` is not possible without porting the Windows runtime.
