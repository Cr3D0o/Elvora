# Elvora 0.9.0-rc.19 — KRYPTA RPF9 extraction (parity only)

This development prerelease continues the 0.9 series. It is **not** a stable release and does
not replace stable `v0.8.3`. It supersedes `v0.9.0-rc.18` with the first real archive operation
in KRYPTA. The older prerelease and stable release remain available.

## What changed since rc.18

- KRYPTA now has a real RPF9 extraction path: `krypta extract <archive.rpf> --out DIR`. It
  reuses the existing `xbox-detect` carver and decoders and preserves the existing extractor's
  naming, collision suffixes, joining, blank-stream, manifest and default-kind rules.
- The bundled CLI exposes the command at `Elvora.app/Contents/Resources/krypta` and
  `Elvora.app/Contents/Resources/cli/bin/krypta`.
- On the GTA VI `data.rpf`, the output matched `xbox-extract` byte-for-byte: **21,918 decoded
  files**, **303,430,691 decoded bytes**, and a byte-identical 1,250,608-byte `manifest.tsv`
  with SHA-256
  `165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`.
- New synthetic tests cover chunked XML, multi-chunk PSIN, recovered-name handoff and collision
  suffixes, blank streams, `--limit`, `--max-bytes`, `--only raw`, and JSON reports.
- The reproducible harness now measures both extractors and fails if their trees or manifests
  differ.

## Performance

No speedup, lower-memory result or 2× result is claimed. One paired run measured 17.76 s for the
existing extractor and 17.95 s for KRYPTA; a second measured 10.31 s and 13.96 s; the final pair
measured 10.30 s and 10.38 s. Peak RSS was noisy in both directions and CPU time was effectively
the same. The extraction is a same-logic parity port, not an independent semantic oracle.

## Limits

- Output is carved resources, not the original RPF9 file tree or names; the RPF9 table of
  contents is enciphered.
- Output files are written directly. An existing output tree is not overwrite-protected; use a
  fresh directory.
- This release adds no PS5 package support and does not replace the external Toolkit relinker.
  GTA V remains unsupported by the installed Toolkit.
- The app remains ad-hoc signed, not Developer ID signed or notarized. macOS may ask you to
  right-click `Elvora.app` in Finder and choose **Open**, then **Open** again.

## Verification

- Full Rust workspace tests passed, including the new archive-level and CLI tests.
- Focused `cargo fmt --check` and Clippy with warnings denied passed.
- The app bundle was rebuilt, codesign verification passed, and the offscreen glass selftest
  passed.
- The packaged KRYPTA binary was hash-identical to the tested release binary and extracted a
  limited real-archive slice successfully.
