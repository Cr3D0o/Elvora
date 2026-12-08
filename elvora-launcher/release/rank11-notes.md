# Elvora 0.9.0-rc.20 — Live VX telemetry and PS5 SELF inspection

This development prerelease continues the 0.9 series. It is **not** a stable release and does
not replace stable `v0.8.3`. It supersedes `v0.9.0-rc.19` with live in-game telemetry and the
first PS5 SELF inspection path in KRYPTA. The older prerelease and stable release remain
available.

## What changed since rc.19

### Live VX performance overlay

- The existing **Performance Overlay** setting now draws over a running VORTEX title. The panel
  is click-through and non-activating: it does not take the keyboard, the mouse or the front
  from the game.
- Minimal mode is one line; Detailed mode adds the frame-time graph, host CPU and memory,
  draw/preparing figures, and the measured pipeline-preparation section. Changing the setting
  while a title is running opens or closes the panel immediately.
- The figures come from the runtime's frame-report windows and the launcher's read-only host
  process sample. The "1% window low" is a low across report windows, not a per-frame capture.
  Values the runtime did not measure stay blank instead of being estimated.
- The Xbox title picker now shows a **Pipeline preparation** card under Play. It reports how
  many selected shaders still need a driver-cache warm and how many selected host pipelines
  still need the exact-manifest prebuild.
- Preparation counts are accepted only from an exact-fingerprint warm and prebuild. Stale,
  partial, truncated or unavailable results are labelled or excluded rather than shown as
  ready. A partial prebuild marker now also keeps the pipeline-ahead gate closed.

### GTA VI account picker

- GTA VI's empty Xbox account picker is handled by selecting its only local player after the
  title asks for its user. This is limited to the known GTA VI title ID and is skipped when the
  caller supplies its own `VICTORY_KEYS_FILE`; other titles are not sent synthetic input.

### VX runtime selection

- On source checkouts, a verified vendored runtime target can now be selected automatically when
  the external checkout predates the mouse-capable runtime. The external checkout remains the
  launch root for `victory.sh`, Wine, `WINEPREFIX`, profiles and saves; the launcher does not
  copy files into it.
- An explicit `VICTORY_ROOT`, `ELVORA_VICTORY_ROOT`, `ELVORA_VICTORY_SCRIPT` or script argument
  still selects that runtime as-is. If the automatic overlay is unavailable, readiness shows a
  warning instead of silently presenting the older runtime as the new one.
- A packaged `Elvora.app` does not carry the GPL runtime or its target, so installed copies
  still need an explicit built runtime.

### KRYPTA and Xbox extraction

- **`krypta ps5 <self> [--json]`** adds read-only PS5 SELF inspection. It hashes the container,
  unwraps it in memory, and reports the ELF's size and SHA-256, class, endianness, machine,
  type, entry point, program-header count and `PT_LOAD` count. It is bounded to 512 MiB of input
  and 576 MiB of unwrapped ELF, never writes an output ELF, and refuses plain files or
  containers `elvora-self` cannot decrypt. This is SELF inspection only: it does not read
  `.pkg`, `.ffpfsc`, `.ucas` or `.utoc` files.
- RPF9 extraction now uses the bytes the carver already inflated instead of inflating selected
  streams a second time. An ordered consumer preserves joining, naming, collision suffixes,
  blank-stream handling, manifest order and `--max-bytes`.
- Async output uses one writer created on the first file instead of six eager per-directory
  writers. `xbox-extract` remains synchronous, so a file-write error returns at that write and
  stops later files and `manifest.tsv`, preserving its previous error timing; KRYPTA keeps the
  async one-pass path.
- The extractor uses the `zlib-rs` backend.
- Real-archive parity is unchanged: **21,918 decoded files**, **303,430,691 decoded bytes**, and
  a **1,250,608-byte** `manifest.tsv` with SHA-256
  `165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`.

### Wireless controller and mouse input

- Switching off a previously used wireless controller no longer leaves the mouse stand-in
  disabled. An all-zero receiver slot hands off on fresh pointer movement or a newly pressed
  left/right mouse button; a controller merely at rest stays connected until that input arrives,
  and a later controller report takes control back.
- A held button, a button release, an unmapped middle/extra button or a decaying look value
  without new movement does not trigger the handoff.

### Benchmarks and harness

- `benchmarks/krypta/run-baseline.sh --extract` adds an extraction-only parity mode that does
  not invoke the external Toolkit. It checks the preserved tree, file count, byte count,
  manifest size, manifest hash and the existing extractor's exit status.
- `benchmarks/krypta/recheck.py` repeats the paired runs and rejects any mismatch against the
  preserved fingerprint.
- New records preserve the extraction-only and writer-lifecycle observations. They remain
  one-machine observations; no stable speedup, 2x result or memory improvement is claimed.

## Packaging and signing

The four-file release format is unchanged: `Elvora-macOS.zip`, `SHA256SUMS`,
`SHA256SUMS.sig` and `BUILD-INFO`. The app remains ad-hoc signed with `codesign --sign -`, not
Developer ID signed or notarized. The release signing key and embedded public key are
unchanged.

## Limits

- The performance overlay reports runtime report-window and host-process measurements; it does
  not claim GPU utilization, VRAM or per-frame capture.
- KRYPTA extraction is a same-logic parity port, not an independent semantic oracle. Output is
  carved resources, not the original RPF9 tree or names; existing output directories are not
  overwrite-protected.
- `krypta ps5` inspects SELF containers only and does not replace the external PS5 Toolkit
  relinker.
- The packaged app does not include the VIctory/VORTEX runtime. Source-checkout automatic
  overlay does not apply to an installed app without an explicit runtime path.
- The wireless-receiver fix has a regression test; a physical receiver and GTA VI run remain the
  manual acceptance check.

## Verification

- Full Swift test suite passed.
- Full Rust workspace tests passed with `--locked`.
- `scripts/test-release-version.sh` passed.
- `scripts/bundle.sh` built the `0.9.0-rc.20` app, and `codesign --verify --deep --strict`
  passed for `org.elvora.launcher`.
- `make-release.sh` verifies the archive version, bundle identifier and the release signature
  against the embedded key before the four assets are uploaded. The downloaded app was
  independently checked with `codesign --verify --deep --strict`.
