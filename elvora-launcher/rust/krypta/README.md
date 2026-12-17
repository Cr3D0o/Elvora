# KRYPTA

KRYPTA is Elvora's Rust game-processing toolkit. The current increments deliberately ship a
working foundation, a real archive operation and a read-only PS5 SELF inspector rather than
empty module stubs:

- `krypta-core` — bounded read-only access, a neutral deterministic filesystem walk, streaming
  SHA-256, ordered thread-scoped parallel work, byte formatting and tests.
- `krypta-xbox` — read-only Xbox inspection over the existing `xbox-detect` detectors, with a
  deterministic parallel scan report. Generic traversal stays in `krypta-core` for future
  platform adapters.
- `krypta-assets` — RPF9 decoded-resource extraction. It re-exports the implementation and
  option parser shared with `xbox-extract` from `xbox-detect`, so both front ends preserve the
  existing naming, collision suffixes, joining, blank-stream, manifest and default-kind rules
  without keeping duplicate copies.
- `krypta-ps5` — read-only PS5 SELF inspection. It bounds the input, unwraps the container with
  the shared `elvora-self` reader, and reports the container and ELF hashes and ELF header facts.
- `krypta-shaders` — read-only DXBC and SPIR-V container inspection. It validates header and
  chunk bounds, hashes the file and reports container metadata. It does not decode or execute
  shader bytecode.
- `krypta-cli` — the `krypta` command line.

Build and test from the launcher's Rust workspace:

```sh
cd elvora-launcher/rust
cargo test -p xbox-detect -p krypta-core -p krypta-xbox -p krypta-assets -p krypta-ps5 -p krypta-shaders -p krypta-cli
cargo clippy -p xbox-detect -p krypta-core -p krypta-xbox -p krypta-assets -p krypta-ps5 -p krypta-shaders -p krypta-cli --all-targets -- -D warnings
cargo build --release -p krypta-cli
```

Commands:

```sh
target/release/krypta version
target/release/krypta hash <file>
target/release/krypta inspect <path> [--json]
target/release/krypta ps5 <self> [--json]
target/release/krypta shader <file> [--json]
target/release/krypta scan <path> [--jobs N] [--json]
target/release/krypta extract <archive.rpf> --out DIR [--limit BYTES] \
  [--max-bytes BYTES] [--only mesh,rbf0,psi,meta,xml,raw] [--json]
```

`scan` defaults to available parallelism capped at eight workers. It skips AppleDouble
sidecars, `.DS_Store`, symlinks and non-regular entries, and returns entries in sorted path
order. A scan that cannot read part of a directory exits 1 and reports `complete: false`; an
inspect with a read error also exits 1. A scan of an empty directory reports zero workers.

`shader` reads one DXBC or SPIR-V container, limited to 512 MiB. It validates the DXBC
chunk table and reports each FourCC and size, including whether a `DXIL` chunk is present. It
reports the SPIR-V version, generator, bound, schema and instruction-word count. It does not
decode shader programs. Unknown, truncated and out-of-bounds containers exit 1. The tests use
synthetic DXBC and SPIR-V fixtures: no real shader asset was found in the available PS5 dataset,
so real-game shader compatibility is not claimed.

`ps5` reads one PS5 `eboot.bin` or other SELF container, limited to 512 MiB. It hashes the
container, unwraps it in memory (with a 576 MiB output ceiling), and reports the unwrapped ELF's
size, SHA-256, class, machine, type, entry point and program-header counts. It never writes an
output ELF and refuses plain files and containers `elvora-self` cannot decrypt. This is SELF
inspection only: it does not read `.pkg`, `.ffpfsc`, `.ucas` or `.utoc` files.

On the real decrypted PS5 eboots used for validation, the report matched
`elvora-backend unwrap-self` exactly: GTA V produced a 70,773,934-byte ELF with SHA-256
`e4adfddae1d11cbaf7ef56fa21edb6dcfe88f0cff8821ba4140e845966769151`, and PvZ produced a
37,329,513-byte ELF with SHA-256
`0008ab43f95ea730c316bbc03ee4ecd0aaf403daa3d31f54e826691516d1f82c`. Those inputs were read
in place; the unwrapped copies were written only to a temporary directory.

`extract` writes decoded resources and a `manifest.tsv`; the archive is opened read-only. Its
`--limit` bounds the compressed payload carved, `--max-bytes` stops after roughly that many
decoded bytes, and `--only` selects kinds. The defaults are every kind except `raw`. Output
files are written directly, so an existing output tree is not overwrite-protected; use a fresh
output directory. The RPF9 table of contents is enciphered, so the output is carved resources
rather than the original file tree or names.

On the real GTA VI `data.rpf`, extraction produced 21,918 decoded files (303,430,691 bytes)
and a 1,250,608-byte `manifest.tsv` with SHA-256
`165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`. The tree and manifest were
byte-for-byte identical to `xbox-extract`. Both front ends now call the same `xbox-detect`
extraction module and parser; the parity check compares their output, not an independent semantic
oracle. A later one-pass change reuses the bytes the carver already inflated, overlaps carving
with ordered writing, recycles stream buffers and writes through one lazily started writer thread.
`xbox-extract` stays synchronous, so its file-write errors keep their original timing. On the
same extraction-only harness, earlier eight paired runs had a **5.19 s** median
for KRYPTA versus **9.41 s** for `xbox-extract` (about **1.8×**, not 2×); two later under-load
pairs were about 1.6×, so the observed band is 1.6–1.8×. The pre-change KRYPTA median was 9.45 s.
Peak RSS did not improve consistently. A later four-pair recheck after the six per-directory
writers were replaced by one lazily started writer, on the current zlib-rs build, measured a
**3.275 s** median for KRYPTA versus **7.255 s** for `xbox-extract` (2.22×); every pair matched
the fingerprint, and KRYPTA peak RSS was higher in three of four. This is a current-build
observation, not an isolated writer-speedup claim; a local same-build A/B with a temporary
six-writer control measured 3.242 s for one writer versus 3.280 s for six over six warm,
alternating rounds, with exact tree and manifest parity.

A 2026-12-10 recheck after bounding the one-pass in-flight window to 16 queued resources and
4 writer buffers measured four alternating-order pairs: **3.65 s** median for KRYPTA versus
**7.34 s** for `xbox-extract` (**2.01×**), with **232,882,176 B** versus **445,890,560 B** peak
RSS (**1.91×** lower median for KRYPTA). Each pair ran the extractors in the opposite order so
one tool did not always get the warmer cache. Pair speedups ranged from 1.72× to 2.11×. All four
pairs matched the 21,918-file fingerprint exactly. This is one archive, one machine and four
runs; it is not a universal 2× or lower-memory claim. See
[`benchmarks/krypta/`](../../../benchmarks/krypta/README.md) for the profile, exact runs and
limitations.

The benchmark harness now has an extraction-only mode that asserts the preserved fingerprint
(21,918 files, 303,430,691 bytes, 1,250,608-byte manifest, SHA-256
`165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`) and does not invoke the
external Toolkit. Before the one-pass change, four sequential pairs measured a median 10.04 s
for KRYPTA and 11.23 s for `xbox-extract`; after it, eight pairs measured medians of 5.19 s and 9.41 s, with
later under-load pairs about 1.6×. This is one machine, and the paired wall time varies with
cache and filesystem state, so it is not a universal speed or memory claim.

## Scope and limits

The other KRYPTA components (`krypta-scripts`, `krypta-convert`) and Elvora GUI integration are
not in this increment. The existing external
PS5 Toolkit relinker is closed-source and remains the conversion path; no PS5 conversion
replacement or 2× conversion claim is made here. There is no PS5 `.pkg`, `.ffpfsc`, `.ucas` or
`.utoc` fixture in the workspace, and GTA V remains unsupported by the installed Toolkit.
