#!/bin/sh
# Builds the Rust programs that are part of the launcher: the relink supervisor, the conversion
# backend, the ARCANE engine, the Rust ASTRIX Vision engine library, the original Elvora: Open
# Road title, the Xbox preflight and the KRYPTA CLI.
#
#     scripts/build-rust.sh
#
# They all come from the launcher's one Rust workspace (rust/); bundle.sh copies them into
# Elvora.app's Resources.
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
cargo build --release --manifest-path "$root/rust/Cargo.toml" \
    -p elvora-unlocker -p elvora-backend -p arcane -p elvora-astrix -p krypta-cli -p elvora-openroad
# Only the preflight ships; the other Xbox tools are built on demand with `cargo build -p xbox-detect`.
cargo build --release --manifest-path "$root/rust/Cargo.toml" -p xbox-detect --bin xbox-compat
printf '%s\n' \
    "$root/rust/target/release/elvora-unlocker" \
    "$root/rust/target/release/elvora-backend" \
    "$root/rust/target/release/arcane" \
    "$root/rust/target/release/elvora-openroad" \
    "$root/rust/target/release/xbox-compat" \
    "$root/rust/target/release/krypta"
