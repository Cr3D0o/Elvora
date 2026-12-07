# KRYPTA — first increment

KRYPTA is Elvora's Rust game-processing toolkit. This first increment deliberately ships a
working foundation rather than empty module stubs:

- `krypta-core` — bounded read-only access, a neutral deterministic filesystem walk, streaming
  SHA-256, ordered thread-scoped parallel work, byte formatting and tests.
- `krypta-xbox` — read-only Xbox inspection over the existing `xbox-detect` detectors, with a
  deterministic parallel scan report. Generic traversal stays in `krypta-core` for future
  platform adapters.
- `krypta-cli` — the `krypta` command line.

Build and test from the launcher's Rust workspace:

```sh
cd elvora-launcher/rust
cargo test -p krypta-core -p krypta-xbox -p krypta-cli
cargo clippy -p krypta-core -p krypta-xbox -p krypta-cli --all-targets -- -D warnings
cargo build --release -p krypta-cli
```

Commands:

```sh
target/release/krypta version
target/release/krypta hash <file>
target/release/krypta inspect <path> [--json]
target/release/krypta scan <path> [--jobs N] [--json]
```

`scan` defaults to available parallelism capped at eight workers. It skips AppleDouble
sidecars, `.DS_Store`, symlinks and non-regular entries, and returns entries in sorted path order.
A scan that cannot read part of a directory exits 1 and reports `complete: false`; an inspect
with a read error also exits 1. A scan of an empty directory reports zero workers. Inputs are
never written. The symlink check is made during
traversal against a tree assumed not to change; it is not a hard guarantee against a concurrent
replacement.

## Scope and limits

The other KRYPTA components (`krypta-ps5`, `krypta-assets`, `krypta-shaders`, `krypta-scripts`,
`krypta-convert`) and Elvora GUI integration are not in this increment. The existing external PS5
Toolkit relinker is closed-source and remains the conversion path; no PS5 conversion replacement
or 2× conversion claim is made here. RPF9 carving/extraction also remains in the existing Xbox
tools; KRYPTA's first scan layer covers file identification, not archive extraction.
