#!/bin/sh
# Builds the separately licensed VIctory Windows runtime from the vendored GPL source and
# writes an Elvora verification record beside it. The runtime is still a separate GPL process
# under Wine; no VIctory code is linked into Elvora.
#
#     scripts/build-victory.sh
#     VICTORY_SOURCE=/path/to/VIctory-macOS scripts/build-victory.sh
#
# The first build can take a while. Later Play launches verify the record and skip the runtime
# Cargo build. The source script must support VICTORY_BUILD_ONLY and VICTORY_RUNTIME_MANIFEST;
# an older external checkout is refused rather than launched.
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
source="${VICTORY_SOURCE:-$root/third_party/victory-macos}"
script="$source/tools/macos/victory.sh"
manifest="${VICTORY_RUNTIME_MANIFEST:-$source/target/elvora-victory-runtime.json}"

[ -x "$script" ] || {
    echo "no VIctory source at $source (missing $script); set VICTORY_SOURCE" >&2
    exit 1
}
if ! grep -q 'VX_RUNTIME_MANIFEST_PROTOCOL=2' "$script" || \
   ! grep -q 'VICTORY_BUILD_ONLY' "$script" || ! grep -q 'VICTORY_RUNTIME_MANIFEST' "$script"; then
    echo "$script does not support build-only/manifest mode; use the vendored checkout or update it first" >&2
    exit 1
fi

# A forced build must never inherit a stale skip switch from the caller.
unset VICTORY_SKIP_BUILD VICTORY_RUNTIME_TARGET_DIR
VICTORY_BUILD_ONLY=1 VICTORY_RUNTIME_MANIFEST="$manifest" "$script"

[ -s "$manifest" ] || {
    echo "the build finished without writing $manifest" >&2
    exit 1
}
echo "VIctory runtime build record: $manifest"
echo "Host: ${VICTORY_HOST:-d3d12}"
echo "Normal Play from a source checkout selects this verified target automatically when the external checkout predates the mouse runtime; VICTORY_ROOT still names an explicit runtime."
