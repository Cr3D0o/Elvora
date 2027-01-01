#!/bin/sh
# Builds VIctory for Windows and runs it on macOS under CrossOver Wine with
# Apple's D3DMetal. Arguments go to victory.exe, for example:
#   tools/macos/victory.sh config
#   tools/macos/victory.sh run --execute <path to the game's executable>
# WINE defaults to the Wine that tools/macos/build-crossover-wine.sh builds:
# this checkout's own (target/wine-cx), else the one behind the space-free
# link in ~/Library/Caches/victory-macos. Every checkout's setup points that
# link at its own target/ (a fleet task's too), so it names whichever ran
# setup last; only the build needs it.
# VX_RUNTIME_MANIFEST_PROTOCOL=2 is the Elvora build-record contract. An older checkout
# without this marker is refused by Elvora's build wrapper.
# VICTORY_DIAGNOSTICS=1 builds with the diagnostics feature (debug logs,
# black-frame reports, frame capture and the other debugging switches).
# VICTORY_HOST=metal (opt-in, #221) runs VIctory on its own D3D12 and DXGI on
# Metal (crates/victory-d3d12, crates/victory-dxgi) instead of D3DMetal's;
# the Wine needs winemetal and victorymsc (setup.sh installs both with
# VICTORY_WINEMETAL=1).
set -e
caller="$PWD"
cd "$(dirname "$0")/../.."
ROOT="$PWD"

# VICTORY_SET=<name> reads the switches in tools/macos/sets/<name>.txt (one
# NAME=value a line, # comments), as a named set testers can compare runs by
# (#555). A variable already set in the environment wins over the set.
if [ -n "${VICTORY_SET:-}" ]; then
    case "$VICTORY_SET" in
        *[!A-Za-z0-9_-]*) echo "VICTORY_SET names a file in tools/macos/sets: $VICTORY_SET" >&2; exit 1 ;;
    esac
    applied=
    set_file="$ROOT/tools/macos/sets/$VICTORY_SET.txt"
    [ -f "$set_file" ] || { echo "no switch set $VICTORY_SET: the sets are $(ls "$ROOT/tools/macos/sets" | sed 's/\.txt$//' | tr '\n' ' ')" >&2; exit 1; }
    tab=$(printf '\t')
    cr=$(printf '\r')
    while IFS= read -r line || [ -n "$line" ]; do
        # A value ends where its text ends. The switches compare whole
        # values, so a space after "1", or the carriage return of a file
        # saved with Windows line ends, would turn a switch off, and one
        # after "0" would turn it on, while the line below still shows 1 or 0.
        while :; do
            case "$line" in
                *' '|*"$tab"|*"$cr") line=${line%?} ;;
                *) break ;;
            esac
        done
        case "$line" in
            ''|'#'*) continue ;;
            *=*) ;;
            *) echo "$set_file: not NAME=value: $line" >&2; exit 1 ;;
        esac
        name=${line%%=*}
        case "$name" in
            VICTORY_*|WINE*) ;;
            *) echo "$set_file: not a VICTORY_ or WINE variable: $line" >&2; exit 1 ;;
        esac
        if ! printenv "$name" > /dev/null; then
            export "$name=${line#*=}"
        fi
        applied="${applied:+$applied }$name=$(printenv "$name")"
    done < "$set_file"
    echo "switch set $VICTORY_SET: $applied" >&2
fi

# Resolve a relative Wine override from the environment or the switch set.
case "${WINE:-}" in
    ''|/*) ;;
    *) WINE="$caller/$WINE" ;;
esac
TARGET=x86_64-pc-windows-gnullvm
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
if [ -z "${WINE:-}" ]; then
    WINE="$ROOT/target/wine-cx/bin/wine"
    [ -x "$WINE" ] || WINE="$HOME/Library/Caches/victory-macos/target/wine-cx/bin/wine"
fi
[ -x "$WINE" ] || { echo "no Wine at $WINE: run tools/macos/build-crossover-wine.sh first" >&2; exit 1; }
[ -d "$(dirname "$WINE")/../lib/external/D3DMetal.framework" ] || {
    echo "D3DMetal is missing: copy the redist/lib folder of Apple's evaluation environment over $(dirname "$WINE")/../lib" >&2
    exit 1
}
# The 64-thread argument clamp is compiled at build time with the DXC that
# D3DMetal ships: CrossOver's own compiler refuses it, and without it the
# one-thread form runs instead. A VICTORY_HELPER_DXC already set wins.
DXC_LIB="$(dirname "$WINE")/../lib/external/D3DMetal.framework/Versions/A/Resources/libdxcompiler.dylib"
if [ -z "${VICTORY_HELPER_DXC:-}" ] && [ -f "$DXC_LIB" ]; then
    # A build product of this checkout, as its target/ holds them.
    helper="$ROOT/target/dxc-d3dmetal"
    mkdir -p "$ROOT/target"
    if [ ! -x "$helper" ] || [ tools/macos/dxc-d3dmetal.sh -nt "$helper" ]; then
        sh tools/macos/dxc-d3dmetal.sh "$helper" || helper=
    fi
    if [ -n "$helper" ]; then
        export DXC_LIB VICTORY_HELPER_DXC="$helper"
    fi
fi
# A verified prebuilt runtime skips Cargo. Elvora writes VICTORY_RUNTIME_MANIFEST and
# VICTORY_RUNTIME_TARGET_DIR only after checking the executable and source state; a stale build
# leaves VICTORY_SKIP_BUILD unset so this path rebuilds normally.
build_runtime=1
if [ "${VICTORY_SKIP_BUILD:-0}" = 1 ]; then
    build_runtime=0
fi
if [ "$build_runtime" = 1 ]; then
    if [ "${VICTORY_DIAGNOSTICS:-0}" = 1 ]; then
        cargo build --quiet --release -p victory --features diagnostics --target "$TARGET"
    else
        cargo build --quiet --release -p victory --target "$TARGET"
    fi
fi
# D3D12 and DXGI: D3DMetal's (builtin), or with VICTORY_HOST=metal ours,
# built beside victory.exe, where Wine finds native DLLs first.
host_dlls="d3d12,d3d12core,dxgi=b"
case "${VICTORY_HOST:-}" in
    ''|d3d12) ;;
    metal)
        wine_dlls="$(dirname "$WINE")/../lib/wine/x86_64-windows"
        for dll in winemetal victorymsc; do
            [ -f "$wine_dlls/$dll.dll" ] || {
                echo "VICTORY_HOST=metal: $dll.dll is not in this Wine ($wine_dlls); run VICTORY_WINEMETAL=1 ./setup.sh" >&2
                exit 1
            }
        done
        if [ "$build_runtime" = 1 ]; then
            cargo build --quiet --release -p victory-d3d12 -p victory-dxgi --target "$TARGET"
        fi
        host_dlls="d3d12,dxgi=n;d3d12core=b"
        # The route's own default; the environment and a set win. Indirect
        # arguments are clamped in group passes: GTA's ~4,600 clamps a world
        # frame were each a dispatch behind a barrier in a serial encoder
        # (~22 ms of GPU and ~26 ms in ExecuteCommandLists a frame in
        # victory-gpu's `a_frame_of_prelude_clamps_timed`, 1.2 and 0.8 in
        # group passes).
        export VICTORY_CLAMP_GROUPS="${VICTORY_CLAMP_GROUPS:-1}"
        # Metal keeps the page permissions it saw when wrapping title memory.
        # Use a writable mapping of the same pages so shaders can write while
        # fault tracking still protects the title's mapping.
        export VICTORY_D3D12_WRITABLE_ALIAS="${VICTORY_D3D12_WRITABLE_ALIAS:-1}"
        # Dispatches keep D3D12's barriers only, in concurrent encoders (a
        # barrier after every dispatch, in serial encoders, drained the GPU
        # between GTA's ~4,300 dispatches a world frame); GPU work is not
        # labelled (VICTORY_D3D12_GPU_DEBUG=1 labels it again, to name the
        # work that faults); indirect dispatches share their encoder; draws
        # and dispatches go to Metal in batches. Measured on an M3 Pro with
        # 18 GB in GTA's world: about 590 to 300 ms a frame.
        export VICTORY_D3D12_DISPATCH_BARRIERS="${VICTORY_D3D12_DISPATCH_BARRIERS:-d3d12}"
        export VICTORY_D3D12_GPU_DEBUG="${VICTORY_D3D12_GPU_DEBUG:-0}"
        export VICTORY_D3D12_INDIRECT_ENCODERS="${VICTORY_D3D12_INDIRECT_ENCODERS:-0}"
        export VICTORY_D3D12_LEAN="${VICTORY_D3D12_LEAN:-2}"
        echo "VICTORY_HOST=metal: D3D12 and DXGI are VIctory's own, on Metal (VICTORY_CLAMP_GROUPS=$VICTORY_CLAMP_GROUPS VICTORY_D3D12_WRITABLE_ALIAS=$VICTORY_D3D12_WRITABLE_ALIAS VICTORY_D3D12_DISPATCH_BARRIERS=$VICTORY_D3D12_DISPATCH_BARRIERS VICTORY_D3D12_GPU_DEBUG=$VICTORY_D3D12_GPU_DEBUG VICTORY_D3D12_INDIRECT_ENCODERS=$VICTORY_D3D12_INDIRECT_ENCODERS VICTORY_D3D12_LEAN=$VICTORY_D3D12_LEAN)" >&2
        ;;
    *) echo "VICTORY_HOST is metal or d3d12 (the default), not $VICTORY_HOST" >&2; exit 1 ;;
esac
if [ "$build_runtime" = 1 ]; then
    # Ask Cargo where it built the executable, including any configured target directory.
    metadata=$(cargo metadata --format-version 1 --no-deps)
    target_dir=$(printf '%s\n' "$metadata" | /usr/bin/plutil -extract target_directory raw -o - -)
else
    target_dir="${VICTORY_RUNTIME_TARGET_DIR:-}"
    if [ -z "$target_dir" ]; then
        metadata=$(cargo metadata --format-version 1 --no-deps)
        target_dir=$(printf '%s\n' "$metadata" | /usr/bin/plutil -extract target_directory raw -o - -)
    fi
    [ -x "$target_dir/$TARGET/release/victory.exe" ] || {
        echo "VICTORY_SKIP_BUILD=1 but victory.exe is missing under $target_dir; unset it to rebuild" >&2
        exit 1
    }
fi
# The crates build victory_d3d12.dll and victory_dxgi.dll, so that they never
# stand in for the system's by accident; here they go beside victory.exe
# under the names Wine loads (D3DMetal's run with d3d12,dxgi=b and ignore them).
if [ "$build_runtime" = 1 ] && [ "${VICTORY_HOST:-}" = metal ]; then
    cp "$target_dir/$TARGET/release/victory_d3d12.dll" "$target_dir/$TARGET/release/d3d12.dll"
    cp "$target_dir/$TARGET/release/victory_dxgi.dll" "$target_dir/$TARGET/release/dxgi.dll"
fi

# Elvora-owned build metadata. The launcher verifies this record before it asks for a skip;
# it records the Windows executable and any Metal host DLLs, the source HEAD and the exact
# worktree status, so an edited checkout cannot silently keep an old build.
write_runtime_manifest() {
    manifest="$VICTORY_RUNTIME_MANIFEST"
    exe="$target_dir/$TARGET/release/victory.exe"
    [ -f "$exe" ] || return 0
    mkdir -p "$(dirname "$manifest")"
    source_head=unknown
    worktree_sha=unknown
    worktree_stamp=unknown
    if git -C "$ROOT" rev-parse --git-dir >/dev/null 2>&1; then
        # Match vortex runtime.rs: scope the last commit and status to this runtime tree, and
        # fall back to HEAD before the tree's first commit. The status paths stay relative to
        # the git top level, which source_top joins with.
        source_head=$(git -C "$ROOT" log -1 --format=%H -- . 2>/dev/null || true)
        [ -n "$source_head" ] || source_head=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)
        source_top=$(git -C "$ROOT" rev-parse --show-toplevel 2>/dev/null || printf '%s' "$ROOT")
        # Hash the changed source itself, not just `git status` paths: two different edits
        # to the same already-dirty file must not produce the same fingerprint. Only changed
        # files are hashed, so a clean checkout stays cheap. Keep this byte-for-byte in step
        # with VXRuntimeManager.
        worktree_sha=$(git -C "$ROOT" status --porcelain -- . 2>/dev/null |
            while IFS= read -r entry; do
                [ -n "$entry" ] || continue
                printf '%s\n' "$entry"
                path=${entry#???}
                path=${path##* -> }
                if [ -f "$source_top/$path" ]; then
                    shasum -a 256 "$source_top/$path" 2>/dev/null | awk '{print $1}'
                else
                    printf 'MISSING\n'
                fi
            done | shasum -a 256 | awk '{print $1}')
        worktree_stamp=$(git -C "$ROOT" status --porcelain -- . 2>/dev/null |
            while IFS= read -r entry; do
                [ -n "$entry" ] || continue
                printf '%s\n' "$entry"
                path=${entry#???}
                path=${path##* -> }
                if [ -f "$source_top/$path" ]; then
                    stat -f '%m:%z' "$source_top/$path"
                else
                    printf 'MISSING\n'
                fi
            done | shasum -a 256 | awk '{print $1}')
    fi
    d3d12=null
    [ -f "$target_dir/$TARGET/release/d3d12.dll" ] &&
        d3d12="\"$(shasum -a 256 "$target_dir/$TARGET/release/d3d12.dll" | awk '{print $1}')\""
    dxgi=null
    [ -f "$target_dir/$TARGET/release/dxgi.dll" ] &&
        dxgi="\"$(shasum -a 256 "$target_dir/$TARGET/release/dxgi.dll" | awk '{print $1}')\""
    target_dir_json=$(printf '%s' "$target_dir" | sed 's/\\/\\\\/g; s/"/\\"/g')
    tmp="$manifest.tmp.$$"
    cat > "$tmp" <<EOF
{
  "version": 6,
  "target": "$TARGET",
  "host": "${VICTORY_HOST:-d3d12}",
  "diagnostics": $([ "${VICTORY_DIAGNOSTICS:-0}" = 1 ] && printf true || printf false),
  "targetDir": "$target_dir_json",
  "executable": "$TARGET/release/victory.exe",
  "executableBytes": $(stat -f%z "$exe"),
  "executableSHA256": "$(shasum -a 256 "$exe" | awk '{print $1}')",
  "executableModifiedAt": $(stat -f%m "$exe"),
  "d3d12SHA256": $d3d12,
  "dxgiSHA256": $dxgi,
  "sourceHead": "$source_head",
  "worktreeSHA256": "$worktree_sha",
  "worktreeStamp": "$worktree_stamp",
  "builtAt": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
EOF
    mv "$tmp" "$manifest"
}
if [ "$build_runtime" = 1 ] && [ -n "${VICTORY_RUNTIME_MANIFEST:-}" ]; then
    write_runtime_manifest
fi
if [ "${VICTORY_BUILD_ONLY:-0}" = 1 ]; then
    exit 0
fi
export WINEPREFIX="${WINEPREFIX:-$ROOT/target/wineprefix-play}"
export WINEDEBUG="${WINEDEBUG:--all}"
export WINEDLLOVERRIDES="mscoree,mshtml=;winedbg.exe=d;$host_dlls${WINEDLLOVERRIDES:+;$WINEDLLOVERRIDES}"
# Rosetta tells the game about AVX and AVX2, which it may check for.
export ROSETTA_ADVERTISE_AVX=1
# macOS 15's Rosetta runs AVX2 but its CPUID leaves it out, so victory's
# AVX2 check refuses a Mac that can run the game (M1 Max, 15.7.3).
if [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 15 ]; then
    export VICTORY_SKIP_CPU_CHECK="${VICTORY_SKIP_CPU_CHECK:-1}"
fi
# A game left in the prefix (hung, or its window closed while it still ran)
# keeps its GPU memory; a second one on top ran a 32 GB Mac out of it and
# froze the whole display. End it first.
if [ "${1:-}" = run ]; then
    "$(dirname "$WINE")/wineserver" -k 2>/dev/null || true
    "$(dirname "$WINE")/wineserver" -w 2>/dev/null || true
    # Pads reach the game through SDL rather than raw HID: a DualSense over
    # Bluetooth sent no buttons to the game until Wine's bus was told so
    # (#829). Once per prefix; VICTORY_HIDRAW=1 keeps raw HID.
    if [ "${VICTORY_HIDRAW:-0}" != 1 ] && [ ! -f "$WINEPREFIX/.victory-no-hidraw" ] && [ -d "$WINEPREFIX" ]; then
        if "$WINE" reg add 'HKCU\Software\Wine\Bus' /v DisableHidraw /t REG_DWORD /d 1 /f >/dev/null 2>&1; then
            touch "$WINEPREFIX/.victory-no-hidraw"
        fi
        "$(dirname "$WINE")/wineserver" -w 2>/dev/null || true
    fi
fi
# With fault tracking on, Rosetta stops on a 256-bit store that writes across
# into a guarded page unless the loader splits it, and the loader splits the
# stores listed in <cache_dir>/wide. Without those lists the run ends in
# Rosetta's "EmulateForward" with no crash report. Make any that are missing
# before the title starts: a first run binds without --execute, so the cache
# holds the images to list (about two minutes for the executable, once).
# Skipped when the lists are named by hand (VICTORY_PATCH_WIDE or
# VICTORY_PATCH_WIDE_DIR), when the cache is moved (VICTORY_CACHE_DIR or
# cache_dir in the config, a Windows path this script does not resolve), and
# with VICTORY_WIDE_LISTS=0.
wide_lists() {
    [ "${VICTORY_FAULT_TRACKING:-}" = 1 ] || return 0
    [ "${VICTORY_WIDE_LISTS:-1}" != 0 ] || return 0
    [ -z "${VICTORY_PATCH_WIDE:-}" ] && [ -z "${VICTORY_PATCH_WIDE_DIR:-}" ] || return 0
    execute=
    for arg do
        case "$arg" in
            --) break ;;
            --execute) execute=1; break ;;
        esac
    done
    [ -n "$execute" ] || return 0
    # Wine launches from ROOT, so its default config is in this checkout.
    config="${VICTORY_CONFIG:-$ROOT/victory.toml}"
    if [ -n "${VICTORY_CACHE_DIR:-}" ] || { [ -f "$config" ] && grep -Eq '^[[:space:]]*cache_dir[[:space:]]*=' "$config"; }; then
        echo "wide-store lists: the cache is moved; make them with cargo xtask wide-stores --cache <cache_dir as a Mac path>" >&2
        return 0
    fi
    caches() { ls -d "$WINEPREFIX"/drive_c/users/*/AppData/Local/victory/cache 2>/dev/null; }
    missing() {
        caches | while IFS= read -r cache; do
            for image in "$cache"/images/victory-image-*.dll; do
                [ -f "$image" ] || continue
                hash=${image##*/victory-image-}
                [ -f "$cache/wide/${hash%.dll}.txt" ] || { echo "$cache"; break; }
            done
        done
    }
    if [ -z "$(caches)" ] || ! ls "$(caches | head -n 1)"/images/victory-image-*.dll > /dev/null 2>&1; then
        echo "wide-store lists: binding the title once so the cache holds its images" >&2
        # Append the bind-only arguments and discard the original list.
        # The for loop iterates over its initial arguments, preserving each
        # path exactly, including whitespace and quotes.
        original_count=$#
        options=1
        for arg do
            if [ -n "$options" ]; then
                case "$arg" in
                    --execute) continue ;;
                    --) options= ;;
                esac
            fi
            set -- "$@" "$arg"
        done
        shift "$original_count"
        "$WINE" "$target_dir/$TARGET/release/victory.exe" "$@" > /dev/null 2>&1 || true
        "$(dirname "$WINE")/wineserver" -w 2>/dev/null || true
    fi
    missing | sort -u | while IFS= read -r cache; do
        echo "wide-store lists: making the missing ones in $cache (about two minutes the first time)" >&2
        cargo xtask wide-stores --cache "$cache" < /dev/null >&2 ||
            echo "wide-store lists: cargo xtask wide-stores failed; with fault tracking on, Rosetta may stop on a 256-bit store" >&2
    done
}
if [ "${1:-}" = run ]; then
    (cd "$ROOT" && wide_lists "$@")
fi

# Compile first, if asked: after Play, ask whether to translate the title's
# shaders, make its GPU pipelines and map its Xbox functions before the game
# starts, so that it does not compile them in play. VICTORY_PRECOMPILE is
# ask (the default), always or never; "Don't ask again" writes the file in
# VICTORY_PRECOMPILE_FILE. The three steps run outside the game, under the
# built victory.exe: `interpret` (the external function table), `shaders`
# (into the shader cache) and `warm --used` (host pipelines earlier runs
# drew with). The log goes to VICTORY_PRECOMPILE_LOG (default
# target/macos-precompile.log).
runtime_exe="$target_dir/$TARGET/release/victory.exe"
precompile_notify() {
    [ -x /usr/bin/osascript ] || return 0
    /usr/bin/osascript -e "display notification \"$1\" with title \"VIctory — GTA VI\"" >/dev/null 2>&1 || true
}
# compile_dialog_bin builds the themed compile dialog (tools/macos/
# compile-dialog.swift) into target/macos-tools when it is missing or stale
# and prints its path; it prints nothing when swiftc is not there, and the
# caller falls back to the system dialog and notification.
compile_dialog_bin() {
    src="$ROOT/tools/macos/compile-dialog.swift"
    bin="$target_dir/macos-tools/compile-dialog"
    [ -f "$src" ] || return 0
    if [ ! -x "$bin" ] || [ "$src" -nt "$bin" ]; then
        swiftc=$(command -v swiftc 2>/dev/null || true)
        [ -n "$swiftc" ] || return 0
        mkdir -p "$(dirname "$bin")" 2>/dev/null || return 0
        tmp="$bin.$$"
        if "$swiftc" -O -o "$tmp" "$src" >/dev/null 2>&1; then
            mv -f "$tmp" "$bin" || return 0
        else
            rm -f "$tmp"
            return 0
        fi
    fi
    printf '%s\n' "$bin"
}
precompile_first() {
    exe="$1"
    # A Windows path has backslashes; POSIX dirname knows only "/".
    case "$exe" in
        *\\*) dir=${exe%\\*} ;;
        *) dir=$(dirname "$exe") ;;
    esac
    log="${VICTORY_PRECOMPILE_LOG:-$ROOT/target/macos-precompile.log}"
    mkdir -p "$(dirname "$log")"
    : > "$log"
    if [ -z "${VICTORY_CACHE_DIR:-}" ]; then
        elvora_cache=$(ls -td "$HOME"/Library/Caches/Elvora/Victory/*/*/cache 2>/dev/null | head -n 1)
        if [ -n "$elvora_cache" ]; then
            export VICTORY_CACHE_DIR="Z:$(printf '%s' "$elvora_cache" | tr '/' '\\')"
        fi
    fi
    echo "precompile: starting (log: $log)" >&2
    # The dialog shows the steps in Elvora's theme, with a loading bar for
    # the shaders; it ends at the "[precompile] finished" line below, or when
    # this script is gone. Without the helper, a notification says when the
    # compile starts and ends.
    bin=$(compile_dialog_bin)
    if [ -n "$bin" ]; then
        "$bin" progress "$log" "$$" 2>/dev/null &
    else
        precompile_notify "Compiling before play: shaders and Xbox functions…"
    fi
    # A step that fails is logged and named; the game starts all the same.
    {
        echo "[precompile] interpret $exe"
        "$WINE" "$runtime_exe" interpret "$exe" || echo "[precompile] interpret failed"
        echo "[precompile] shaders $dir"
        "$WINE" "$runtime_exe" shaders "$dir" || echo "[precompile] shaders failed"
        echo "[precompile] warm --used"
        "$WINE" "$runtime_exe" warm --used || echo "[precompile] warm failed"
        echo "[precompile] finished"
    } >> "$log" 2>&1
    summary=$(awk '
        /^[0-9]+ functions mapped from / { f = $0; sub(/:.*/, "", f) }
        /shaders in the cache, [0-9]+ do not translate/ { s = $0 }
        /pipelines known/ { w = $0; sub(/, [0-9]+ processes$/, "", w); sub(/^[0-9]+ pipelines known, /, "", w) }
        /^[0-9]+ made in [0-9]+ s/ { m = $0; sub(/; ms each.*/, "", m); sub(/ \([0-9]+ have no host pipeline, [0-9]+ ended their process\)/, "", m) }
        /^\[precompile\] [a-z]+ failed/ { x = x (x ? " " : "") $0 }
        END {
            out = f
            if (s != "") out = out (out ? "; " : "") s
            if (w != "") out = out (out ? "; " : "") "pipelines: " w
            if (m != "") out = out (out ? "; " : "") m
            if (x != "") out = out (out ? "; " : "") x
            print out
        }
    ' "$log" 2>/dev/null || true)
    echo "precompile: done: ${summary:-nothing reported} (log: $log)" >&2
    if [ -z "$bin" ]; then
        precompile_notify "Compile finished: ${summary:-see the log}"
    fi
}
if [ "${1:-}" = run ] && [ "${VICTORY_PRECOMPILE:-ask}" != never ]; then
    # The title exe: after --execute, or the first plain argument after `run`.
    precompile_exe=
    expect=
    first=1
    for arg do
        if [ "$first" = 1 ]; then first=; continue; fi
        if [ -n "$expect" ]; then
            if [ "$expect" = exe ]; then precompile_exe="$arg"; break; fi
            expect=; continue
        fi
        case "$arg" in
            --execute) expect=exe ;;
            --execute=*) precompile_exe=${arg#--execute=}; break ;;
            --unimplemented|--console) expect=value ;;
            -*) ;;
            *) precompile_exe="$arg"; break ;;
        esac
    done
    case "$precompile_exe" in
        ''|--*) precompile_exe= ;;
        /*) precompile_exe="Z:$(printf '%s' "$precompile_exe" | tr '/' '\\')" ;;
    esac
    ask="${VICTORY_PRECOMPILE:-ask}"
    never="${VICTORY_PRECOMPILE_FILE:-$HOME/Library/Caches/victory-macos/precompile-never}"
    answer="$ask"
    if [ "$ask" = ask ]; then
        if [ -f "$never" ] || [ -z "$precompile_exe" ]; then
            answer=never
        else
            # The themed prompt (tools/macos/compile-dialog.swift) first; the
            # system dialog when the helper cannot be built.
            answer=
            bin=$(compile_dialog_bin)
            if [ -n "$bin" ]; then
                answer=$("$bin" ask 2>/dev/null || true)
            fi
            case "$answer" in
                "Compile first"|"Don't ask again"|"Play now") ;;
                *)
                    answer=
                    if [ -x /usr/bin/osascript ]; then
                        answer=$(/usr/bin/osascript <<'APPLESCRIPT' 2>/dev/null || true
set msg to "Compile before play?" & return & return & "Compile first waits a few minutes: it translates the game's shaders into the cache and maps its Xbox functions ahead of time, so the game has less work while you play."
try
    set r to display dialog msg buttons {"Don't ask again", "Compile first", "Play now"} default button "Compile first" cancel button "Play now" with title "VIctory — GTA VI" with icon note giving up after 120
    if gave up of r then return "Play now"
    return button returned of r
on error number -128
    return "Play now"
end try
APPLESCRIPT
)
                    fi
                    ;;
            esac
        fi
        case "$answer" in
            "Compile first") ;;
            "Don't ask again") mkdir -p "$(dirname "$never")" && : > "$never" ;;
            *) answer=never ;;
        esac
    fi
    case "$answer" in
        "Compile first"|always) precompile_first "$precompile_exe" ;;
    esac
fi
# Keep the Mac and its display awake while VIctory runs. Runs left alone
# stopped on the loading artwork at 0.8 fps, and a --cache pre-build paused
# for about 16 minutes, while the same builds went on with someone at the Mac
# (#554): display sleep hides the game's window, and macOS then throttles a
# hidden app (App Nap). caffeinate holds its assertions on behalf of Wine and
# lets them go when Wine exits, with Wine's exit status.
# VICTORY_CAFFEINATE=0 leaves sleep to macOS.
if [ "${VICTORY_CAFFEINATE:-1}" != 0 ] && [ -x /usr/bin/caffeinate ]; then
    exec /usr/bin/caffeinate -dim "$WINE" "$target_dir/$TARGET/release/victory.exe" "$@"
fi
exec "$WINE" "$target_dir/$TARGET/release/victory.exe" "$@"
