#!/bin/sh
# Builds the Rust programs that are part of the launcher: the relink supervisor, the conversion
# backend, the ARCANE engine, the Rust ASTRIX Vision engine library, the original Elvora: Open
# Road title, the Xbox preflight, the KRYPTA CLI and the separate GPL VIctory runtime.
#
#     scripts/build-rust.sh
#
# They all come from the launcher's one Rust workspace (rust/). The Windows VIctory runtime keeps
# its own cross-build products under rust/victory/target/ and is not copied into Elvora.app.
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
cargo build --release --manifest-path "$root/rust/Cargo.toml" \
    -p elvora-unlocker -p elvora-backend -p arcane -p elvora-astrix -p krypta-cli -p elvora-openroad
# Only the preflight ships; the other Xbox tools are built on demand with `cargo build -p xbox-detect`.
cargo build --release --manifest-path "$root/rust/Cargo.toml" -p xbox-detect --bin xbox-compat
# Run from the runtime's tree so its nested Cargo config supplies the gnullvm linker and its own
# target/ directory. The pinned rustup toolchain selects the Windows target.
(
    cd "$root/rust/victory"
    PATH="/opt/homebrew/opt/rustup/bin:$PATH" cargo build --release --target x86_64-pc-windows-gnullvm -p victory
)
printf '%s\n' \
    "$root/rust/target/release/elvora-unlocker" \
    "$root/rust/target/release/elvora-backend" \
    "$root/rust/target/release/arcane" \
    "$root/rust/target/release/elvora-openroad" \
    "$root/rust/target/release/xbox-compat" \
    "$root/rust/target/release/krypta" \
    "$root/rust/victory/target/x86_64-pc-windows-gnullvm/release/victory.exe"
