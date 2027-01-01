#!/bin/sh
# External interpreter: reads the game's executable on the Mac side,
# outside the game process, and maps every Xbox function it imports to what
# runs it here (victory `interpret`, under the built victory.exe and Wine):
#   runtime:<module>  our own implementation of the console API
#   wine:<dll>        a Windows API Wine hands to the host (macOS underneath)
#   stub              no handler yet: the call traps when the title makes it
# The table is written to <cache>/interpret/<exe>-functions.txt.
#
#   tools/macos/interpret.sh <path to the game's executable> [--list]
#
# Without a path, it uses the first *.exe in VICTORY_GAME_DIR. The cache is
# VICTORY_CACHE_DIR, else the newest Elvora cache on this Mac.
set -e
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WINE="${WINE:-$ROOT/target/wine-cx/bin/wine}"
[ -x "$WINE" ] || WINE="$HOME/Library/Caches/victory-macos/target/wine-cx/bin/wine"
[ -x "$WINE" ] || { echo "no Wine at $WINE: run tools/macos/build-crossover-wine.sh first" >&2; exit 1; }
EXE=
if [ $# -gt 0 ]; then
    EXE="$1"
    shift
elif [ -n "${VICTORY_GAME_DIR:-}" ]; then
    EXE=$(ls "$VICTORY_GAME_DIR"/*.exe 2>/dev/null | head -n 1)
fi
[ -n "$EXE" ] || { echo "usage: tools/macos/interpret.sh <path to the game's executable> [--list]" >&2; exit 2; }
case "$EXE" in
    /?*) EXE="Z:$(printf '%s' "$EXE" | tr '/' '\\')" ;;
esac
export WINEPREFIX="${WINEPREFIX:-$ROOT/target/wineprefix-play}"
export WINEDEBUG="${WINEDEBUG:--all}"
if [ -z "${VICTORY_CACHE_DIR:-}" ]; then
    elvora_cache=$(ls -td "$HOME"/Library/Caches/Elvora/Victory/*/*/cache 2>/dev/null | head -n 1)
    if [ -n "$elvora_cache" ]; then
        export VICTORY_CACHE_DIR="Z:$(printf '%s' "$elvora_cache" | tr '/' '\\')"
    fi
fi
BIN="$ROOT/target/x86_64-pc-windows-gnullvm/release/victory.exe"
[ -x "$BIN" ] || { echo "build victory.exe first: VICTORY_BUILD_ONLY=1 tools/macos/victory.sh" >&2; exit 1; }
exec "$WINE" "$BIN" interpret "$EXE" "$@"
