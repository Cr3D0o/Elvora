# KRYPTA

KRYPTA is Elvora's Rust game-processing toolkit. The current increments deliberately ship a
working foundation and a real archive operation rather than empty module stubs:

- `krypta-core` — bounded read-only access, a neutral deterministic filesystem walk, streaming
  SHA-256, ordered thread-scoped parallel work, byte formatting and tests.
- `krypta-xbox` — read-only Xbox inspection over the existing `xbox-detect` detectors, with a
  deterministic parallel scan report. Generic traversal stays in `krypta-core` for future
  platform adapters.
- `krypta-assets` — RPF9 decoded-resource extraction. It reuses the existing carver, asset
  reader and decoders, and preserves the existing extractor's naming, collision suffixes,
  joining, blank-stream, manifest and default-kind rules.
- `krypta-cli` — the `krypta` command line.

Build and test from the launcher's Rust workspace:

```sh
cd elvora-launcher/rust
cargo test -p krypta-core -p krypta-xbox -p krypta-assets -p krypta-cli
cargo clippy -p krypta-core -p krypta-xbox -p krypta-assets -p krypta-cli --all-targets -- -D warnings
cargo build --release -p krypta-cli
```

Commands:

```sh
target/release/krypta version
target/release/krypta hash <file>
target/release/krypta inspect <path> [--json]
target/release/krypta scan <path> [--jobs N] [--json]
target/release/krypta extract <archive.rpf> --out DIR [--limit BYTES] \
  [--max-bytes BYTES] [--only mesh,rbf0,psi,meta,xml,raw] [--json]
```

`scan` defaults to available parallelism capped at eight workers. It skips AppleDouble
sidecars, `.DS_Store`, symlinks and non-regular entries, and returns entries in sorted path
order. A scan that cannot read part of a directory exits 1 and reports `complete: false`; an
inspect with a read error also exits 1. A scan of an empty directory reports zero workers.

`extract` writes decoded resources and a `manifest.tsv`; the archive is opened read-only. Its
`--limit` bounds the compressed payload carved, `--max-bytes` stops after roughly that many
decoded bytes, and `--only` selects kinds. The defaults are every kind except `raw`. Output
files are written directly, so an existing output tree is not overwrite-protected; use a fresh
output directory. The RPF9 table of contents is enciphered, so the output is carved resources
rather than the original file tree or names.

On the real GTA VI `data.rpf`, extraction produced 21,918 decoded files (303,430,691 bytes)
and a 1,250,608-byte `manifest.tsv` with SHA-256
`165d57cb8314d5cb577df05b5262d39487a2d9ab1d17bcbb72a7670e5d477338`. The tree and manifest were
byte-for-byte identical to `xbox-extract`. That is a same-logic port, not an independent
semantic oracle. Peak RSS and wall time were noisy and no stable speedup, lower-memory result or
2× claim is made; see [`benchmarks/krypta/`](../../../benchmarks/krypta/README.md).

## Scope and limits

The other KRYPTA components (`krypta-ps5`, `krypta-shaders`, `krypta-scripts`,
`krypta-convert`) and Elvora GUI integration are not in this increment. The existing external
PS5 Toolkit relinker is closed-source and remains the conversion path; no PS5 conversion
replacement or 2× conversion claim is made here. There is no PS5 `.pkg`, `.ffpfsc`, `.ucas` or
`.utoc` fixture in the workspace, and GTA V remains unsupported by the installed Toolkit.
