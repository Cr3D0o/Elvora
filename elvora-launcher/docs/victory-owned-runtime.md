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

- the last commit touching the runtime checkout, plus a content/stat fingerprint of every
dirty path inside it;
- the GPU host (`d3d12` or `metal`) and diagnostics setting the build targeted;
- Cargo target and relative executable path;
- executable size, SHA-256 and mtime;
- optional `d3d12.dll`/`dxgi.dll` hashes for `VICTORY_HOST=metal`.

The default source is the vendored checkout. A normal Play from a source checkout keeps the
external checkout as the **launch root** — its `victory.sh`, Wine, `WINEPREFIX`, profiles and
saves stay authoritative — but selects the verified vendored target as the **runtime root**
when the external source predates the keyboard/mouse input. The launcher passes
`VICTORY_SKIP_BUILD=1`, `VICTORY_RUNTIME_TARGET_DIR` and `VICTORY_RUNTIME_MANIFEST` to the
external script; it never copies a binary or source file into that checkout. Build the target
once with the command above; a source checkout that has not built it falls back to the
external runtime with a warning. The record is host-specific: on a Wine installation that
resolves to the Metal host, build it with `VICTORY_HOST=metal scripts/build-victory.sh`, or
the normal launch will reject the d3d12 record and show the same fallback warning.

An explicit `VICTORY_ROOT`, `ELVORA_VICTORY_ROOT`, `ELVORA_VICTORY_SCRIPT` or `script:` argument
disables the automatic overlay, so an explicitly selected checkout is always used as-is. The
external script must advertise `VICTORY_RUNTIME_TARGET_DIR`; an older script that does not
falls back instead of receiving variables it cannot honor. `VXRuntimeManager.inspect(root:)`
verifies the record again before a launch, including that its host matches the host the next
launch would use and that the target is inside the vendored checkout. Only a verified record
sets the skip/target variables; otherwise `victory.sh` builds or runs normally. This avoids
the runtime Cargo build invocation on every Play and falls back after the runtime source or
binary changes described in the trust model below. If the overlay is unavailable, readiness
keeps the older runtime ready but shows the fallback warning in the Play panel instead of
silently presenting the old runtime as the new one. It does not bypass the separate
`cargo xtask wide-stores` step when a fault-tracked title has no wide-store lists yet.

This automatic overlay reaches source checkouts, where the vendored tree exists beside the
package. A packaged `Elvora.app` does not carry the GPL runtime or its target (see Boundary),
so an installed app still needs an explicit `VICTORY_ROOT` at a built runtime until a separate
managed-runtime installer is added.

## Measured build-script overhead

On this checkout, a `VICTORY_BUILD_ONLY=1` no-op Cargo pass took **0.10–0.19 s** across three
runs; the verified skip path took **0.01–0.02 s** before the build-record check. The check
itself stats the dirty paths and the executable, so it is not free; this is launch overhead,
not a claim about frame times.

## Trust model

The launch check is an integrity cache, not a security boundary. A changed executable mtime
falls back to its SHA-256; an unchanged mtime/size is trusted so a Play does not read 100 MB.
The source identity and dirty-file check are scoped to the runtime checkout itself. An
unrelated launcher commit or dirty file outside a nested vendored checkout does not invalidate
its build. Dirty runtime files use a whole-second mtime/size stamp first and a content hash
only when that stamp changes. A same-second, same-size
edit can therefore evade the cheap check. If git is unavailable at launch, a record with a
known source is stale; a record explicitly written without git (`unknown` source fields) is
the only unverified build accepted.
Target and executable paths are resolved through symlinks before containment is checked.

## Boundary

- No VIctory crate is in Elvora's Cargo workspace or `Package.swift`.
- The runtime is not copied into `Elvora.app`, and the automatic overlay never writes into
the external checkout.
- The GPL source and complete corresponding source remain available beside the build.
- A true native Elvora engine (ARCANE) is a separate, multi-stage project; an in-process
  `victory.exe` is not possible without porting the Windows runtime.
