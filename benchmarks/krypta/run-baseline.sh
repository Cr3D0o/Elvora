#!/bin/sh
# Reproducible KRYPTA baseline harness.
#
# Light mode (default) measures the existing RPF scanner and, when a KRYPTA binary exists,
# its first scan row. Extract mode compares the real RPF extraction with both tools without
# using the external Toolkit. Full mode also runs both PS5 relink cases. All outputs live under
# a private temporary directory; game inputs are only opened read-only.
#
#     benchmarks/krypta/run-baseline.sh --light
#     benchmarks/krypta/run-baseline.sh --extract --json
#     benchmarks/krypta/run-baseline.sh --full --json --out /tmp/krypta.json
#
# Environment:
#   DATASET_ROOT  default /Volumes/T7 Shield/PS5
#   TOOLKIT       default ~/Library/Application Support/Elvora/Toolkits/0.2.42-...
#   XBOX_SCAN     default elvora-launcher/rust/target/release/xbox-scan
#   XBOX_EXTRACT  default elvora-launcher/rust/target/release/xbox-extract
#   ELVORA_BACKEND default elvora-launcher/rust/target/release/elvora-backend
#   KRYPTA        default elvora-launcher/rust/target/release/krypta
set -eu

root="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
dataset_root="${DATASET_ROOT:-/Volumes/T7 Shield/PS5}"
toolkit="${TOOLKIT:-$HOME/Library/Application Support/Elvora/Toolkits/0.2.42-arm-nightly.20261123.1-d035bffef36c}"
xbox_scan="${XBOX_SCAN:-$root/elvora-launcher/rust/target/release/xbox-scan}"
xbox_extract="${XBOX_EXTRACT:-$root/elvora-launcher/rust/target/release/xbox-extract}"
backend="${ELVORA_BACKEND:-$root/elvora-launcher/rust/target/release/elvora-backend}"
krypta="${KRYPTA:-$root/elvora-launcher/rust/target/release/krypta}"

mode="light"
json=0
out=""
usage() {
    cat >&2 <<'EOF'
usage: benchmarks/krypta/run-baseline.sh [--light|--extract|--full] [--json] [--out FILE]

  --light   scan data.rpf, plus KRYPTA scan when its binary exists (default)
  --extract compare RPF9 extraction with both tools; no external Toolkit needed
  --full    extract data.rpf and also run both PS5 relink cases
  EXTRACT_ORDER=xbox-first|krypta-first controls which extractor runs first in --extract/--full
            (default: xbox-first; recheck.py alternates this across pairs)
  --json    emit JSON instead of tab-separated measurements
  --out     save the result to FILE; otherwise print it

Environment: DATASET_ROOT, TOOLKIT, XBOX_SCAN, XBOX_EXTRACT, ELVORA_BACKEND, KRYPTA
EOF
    exit 2
}
while [ $# -gt 0 ]; do
    case "$1" in
        --light) mode="light"; shift ;;
        --extract) mode="extract"; shift ;;
        --full) mode="full"; shift ;;
        --json) json=1; shift ;;
        --out)
            [ $# -ge 2 ] || usage
            out="$2"
            shift 2
            ;;
        --help|-h) usage ;;
        *) usage ;;
    esac
done

die() {
    echo "krypta baseline: $*" >&2
    exit 1
}
need_file() {
    [ -f "$1" ] || die "missing input file: $1"
}
need_dir() {
    [ -d "$1" ] || die "missing input directory: $1"
}
need_exec() {
    [ -x "$1" ] || die "missing executable: $1"
}
tree_bytes() {
    find "$1" -type f ! -name manifest.tsv -print0 |
        xargs -0 stat -f '%z' |
        awk '{ total += $1 } END { print total + 0 }'
}

data="$dataset_root/GTA6/Game/data.rpf"
gta5_app="$dataset_root/GTA5/PPSA04264-app"
pvz_app="$dataset_root/Plants Vs. Zombies/PPSA29802-app"

# Single preserved fingerprint reference. The full 21,918-row manifest is not committed because
# it contains game-derived names; these values pin the bytes that were observed.
. "$root/benchmarks/krypta/expected/rpf9-gta6.sh"

need_file "$data"
if [ "$mode" != "extract" ]; then
    need_exec "$xbox_scan"
fi
if [ "$mode" != "light" ]; then
    need_exec "$xbox_extract"
fi
if [ "$mode" = "full" ]; then
    need_dir "$gta5_app"
    need_dir "$pvz_app"
    need_file "$gta5_app/eboot.bin"
    need_file "$pvz_app/eboot.bin"
    need_exec "$backend"
    need_exec "$toolkit/relinker"
    [ -d "$pvz_app/Media/Modules" ] || die "missing PvZ Media/Modules"
    [ -d "$pvz_app/Media/Plugins" ] || die "missing PvZ Media/Plugins"
    [ -d "$pvz_app/sce_module" ] || die "missing PvZ sce_module"
fi

krypta_available=0
if [ -x "$krypta" ]; then
    krypta_available=1
elif [ "$mode" = "full" ] || [ "$mode" = "extract" ]; then
    die "KRYPTA binary not found or not executable: $krypta"
else
    echo "krypta baseline: KRYPTA binary not built; skipping its row ($krypta)" >&2
fi

tmp="$(mktemp -d "${TMPDIR:-/tmp}/krypta-baseline.XXXXXX")"
cleanup() {
    rm -rf "$tmp"
}
trap cleanup EXIT HUP INT TERM
measurements="$tmp/measurements.tsv"
printf 'label\twall_seconds\tuser_seconds\tsys_seconds\tmax_rss_bytes\texit_code\n' > "$measurements"
last_exit=0

# Run one command under /usr/bin/time -l. Failure is recorded, not fatal: the GTA V case is
# expected to exit 2 and must not abort the harness.
measure() {
    label="$1"
    shift
    stdout_file="$tmp/$label.stdout"
    time_file="$tmp/$label.time"
    status=0
    if /usr/bin/time -l "$@" >"$stdout_file" 2>"$time_file"; then
        status=0
    else
        status=$?
    fi
    wall="$(awk '$2 == "real" { print $1; exit }' "$time_file")"
    user="$(awk '$4 == "user" { print $3; exit }' "$time_file")"
    sys="$(awk '$6 == "sys" { print $5; exit }' "$time_file")"
    rss="$(awk '$2 == "maximum" && $3 == "resident" { print $1; exit }' "$time_file")"
    [ -n "$wall" ] || die "$label produced no wall time; see $time_file"
    [ -n "$user" ] || user=0
    [ -n "$sys" ] || sys=0
    [ -n "$rss" ] || rss=0
    last_exit="$status"
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$label" "$wall" "$user" "$sys" "$rss" "$status" >> "$measurements"
    printf '  %-22s %8ss  rss=%s  exit=%s\n' "$label" "$wall" "$rss" "$status" >&2
}

echo "krypta baseline: mode=$mode dataset_root=$dataset_root" >&2
if [ "$mode" = "extract" ]; then
    echo "  toolkit=not used" >&2
else
    echo "  toolkit=$toolkit" >&2
fi
echo "  KRYPTA=$krypta available=$krypta_available" >&2
echo "measured commands (stderr is captured per run):" >&2

scan_streams=0
if [ "$mode" != "extract" ]; then
    # Light: two sequential scans, first (cold) then second (warm).
    measure scan_cold "$xbox_scan" --archives --carve 0 "$data"
    measure scan_warm "$xbox_scan" --archives --carve 0 "$data"
    scan_streams="$(sed -n 's/.*: \([0-9][0-9]*\) zlib streams.*/\1/p' "$tmp/scan_cold.stdout" | head -n 1)"
    [ -n "$scan_streams" ] || scan_streams=0

    if [ "$krypta_available" -eq 1 ]; then
        measure krypta_scan_file "$krypta" scan "$data" --json
        [ "$last_exit" -eq 0 ] || die "krypta_scan_file exited $last_exit"
        if [ -d "$pvz_app" ]; then
            measure xbox_scan_pvz "$xbox_scan" --files "$pvz_app"
            [ "$last_exit" -eq 0 ] || die "xbox_scan_pvz exited $last_exit"
            measure krypta_scan_pvz_jobs_1 "$krypta" scan "$pvz_app" --jobs 1 --json
            [ "$last_exit" -eq 0 ] || die "krypta_scan_pvz_jobs_1 exited $last_exit"
            measure krypta_scan_pvz_jobs_8 "$krypta" scan "$pvz_app" --jobs 8 --json
            [ "$last_exit" -eq 0 ] || die "krypta_scan_pvz_jobs_8 exited $last_exit"
        fi
    fi
fi

if [ "$mode" = "full" ] || [ "$mode" = "extract" ]; then
    # Extraction. The decoded count excludes manifest.tsv. Run the same defaults against the
    # same archive, then compare both trees byte-for-byte. EXTRACT_ORDER lets a caller alternate
    # the order so one tool does not always get the warmer page cache.
    mkdir -p "$tmp/extract" "$tmp/extract-krypta"
    extract_xbox() {
        measure extract "$xbox_extract" "$data" --out "$tmp/extract"
        [ "$last_exit" -eq 0 ] || die "extract exited $last_exit"
        decoded_files="$(find "$tmp/extract" -type f ! -name manifest.tsv | wc -l | tr -d ' ')"
        decoded_bytes="$(tree_bytes "$tmp/extract")"
        if [ -f "$tmp/extract/manifest.tsv" ]; then
            manifest_sha256="$(shasum -a 256 "$tmp/extract/manifest.tsv" | cut -d' ' -f1)"
            manifest_bytes="$(stat -f '%z' "$tmp/extract/manifest.tsv")"
        else
            manifest_sha256=""
            manifest_bytes=0
        fi
    }
    extract_krypta() {
        measure extract_krypta "$krypta" extract "$data" --out "$tmp/extract-krypta"
        [ "$last_exit" -eq 0 ] || die "extract_krypta exited $last_exit"
        krypta_decoded_files="$(find "$tmp/extract-krypta" -type f ! -name manifest.tsv | wc -l | tr -d ' ')"
        krypta_decoded_bytes="$(tree_bytes "$tmp/extract-krypta")"
        if [ -f "$tmp/extract-krypta/manifest.tsv" ]; then
            krypta_manifest_sha256="$(shasum -a 256 "$tmp/extract-krypta/manifest.tsv" | cut -d' ' -f1)"
            krypta_manifest_bytes="$(stat -f '%z' "$tmp/extract-krypta/manifest.tsv")"
        else
            krypta_manifest_sha256=""
            krypta_manifest_bytes=0
        fi
    }
    case "${EXTRACT_ORDER:-xbox-first}" in
        xbox-first)
            extract_xbox
            extract_krypta
            ;;
        krypta-first)
            extract_krypta
            extract_xbox
            ;;
        *)
            die "EXTRACT_ORDER must be xbox-first or krypta-first"
            ;;
    esac
    extract_tree_match=0
    if diff -qr "$tmp/extract" "$tmp/extract-krypta" >/dev/null 2>&1; then
        extract_tree_match=1
    fi
    manifest_byte_equal=0
    if cmp -s "$tmp/extract/manifest.tsv" "$tmp/extract-krypta/manifest.tsv"; then
        manifest_byte_equal=1
    fi
    [ "$extract_tree_match" -eq 1 ] || die "KRYPTA extraction tree differs from xbox-extract"
    [ "$manifest_byte_equal" -eq 1 ] || die "KRYPTA extraction manifest bytes differ"
    [ "$decoded_files" -eq "$expected_decoded_files" ] || die "xbox-extract decoded $decoded_files files; expected $expected_decoded_files"
    [ "$krypta_decoded_files" -eq "$expected_decoded_files" ] || die "KRYPTA decoded $krypta_decoded_files files; expected $expected_decoded_files"
    [ "$decoded_bytes" -eq "$expected_decoded_bytes" ] || die "xbox-extract decoded $decoded_bytes bytes; expected $expected_decoded_bytes"
    [ "$krypta_decoded_bytes" -eq "$expected_decoded_bytes" ] || die "KRYPTA decoded $krypta_decoded_bytes bytes; expected $expected_decoded_bytes"
    [ "$manifest_bytes" -eq "$expected_manifest_bytes" ] || die "xbox-extract manifest is $manifest_bytes bytes; expected $expected_manifest_bytes"
    [ "$krypta_manifest_bytes" -eq "$expected_manifest_bytes" ] || die "KRYPTA manifest is $krypta_manifest_bytes bytes; expected $expected_manifest_bytes"
    [ "$manifest_sha256" = "$expected_manifest_sha256" ] || die "xbox-extract manifest hash $manifest_sha256; expected $expected_manifest_sha256"
    [ "$krypta_manifest_sha256" = "$expected_manifest_sha256" ] || die "KRYPTA manifest hash $krypta_manifest_sha256; expected $expected_manifest_sha256"

    if [ "$mode" = "full" ]; then
    # PvZ full module relink: unwrap eboot and every non-AppleDouble PRX, then relink with
    # relative module directories exactly as the launcher does.
    pvz="$tmp/pvz"
    mkdir -p "$pvz/source/sce_module" "$pvz/source/Media/Modules" \
        "$pvz/source/Media/Plugins" "$pvz/out"
    "$backend" unwrap-self "$pvz_app/eboot.bin" "$pvz/source/eboot.bin" >/dev/null
    find "$pvz_app/sce_module" "$pvz_app/Media/Modules" "$pvz_app/Media/Plugins" \
        -maxdepth 1 -type f \( -name '*.prx' -o -name '*.sprx' \) -print \
        > "$tmp/pvz-modules.txt"
    while IFS= read -r file; do
        case "$(basename "$file")" in ._*) continue ;; esac
        relative="${file#"$pvz_app"/}"
        target="$pvz/source/$relative"
        mkdir -p "$(dirname "$target")"
        if ! "$backend" unwrap-self "$file" "$target" >/dev/null; then
            cp "$file" "$target"
        fi
    done < "$tmp/pvz-modules.txt"
    old_pwd="$PWD"
    cd "$pvz/source"
    measure pvz_relink "$toolkit/relinker" --macos --to-rosetta \
        --module-dir Media/Modules --module-dir Media/Plugins \
        eboot.bin "$pvz/out/eboot"
    cd "$old_pwd"
    pvz_outputs="$(find "$pvz/out" -type f | wc -l | tr -d ' ')"
    pvz_eboot_bytes="$(stat -f '%z' "$pvz/out/eboot" 2>/dev/null || echo 0)"

    # GTA V has no sce_module; --skip-sce-module reaches the known instruction failure.
    gta5="$tmp/gta5"
    mkdir -p "$gta5/source" "$gta5/out"
    "$backend" unwrap-self "$gta5_app/eboot.bin" "$gta5/source/eboot.bin" >/dev/null
    cd "$gta5/source"
    measure gta5_relink_skip "$toolkit/relinker" --macos --to-rosetta --skip-sce-module \
        eboot.bin "$gta5/out/eboot"
    cd "$old_pwd"
    else
        pvz_outputs=0
        pvz_eboot_bytes=0
    fi
else
    decoded_files=0
    decoded_bytes=0
    manifest_bytes=0
    manifest_sha256=""
    krypta_decoded_files=0
    krypta_decoded_bytes=0
    krypta_manifest_bytes=0
    krypta_manifest_sha256=""
    extract_tree_match=0
    manifest_byte_equal=0
    pvz_outputs=0
    pvz_eboot_bytes=0
fi

if [ "$json" -eq 1 ]; then
    command -v python3 >/dev/null 2>&1 || die "--json needs python3"
    if [ -n "$out" ]; then
        mkdir -p "$(dirname "$out")"
    fi
    python3 - "$measurements" "$out" "$mode" "$data" "$toolkit" "$dataset_root" \
        "$scan_streams" "$decoded_files" "$decoded_bytes" "$manifest_bytes" "$manifest_sha256" \
        "$krypta_decoded_files" "$krypta_decoded_bytes" "$krypta_manifest_bytes" \
        "$krypta_manifest_sha256" "$extract_tree_match" "$manifest_byte_equal" \
        "$pvz_outputs" "$pvz_eboot_bytes" "$expected_decoded_files" \
        "$expected_decoded_bytes" "$expected_manifest_bytes" "$expected_manifest_sha256" <<'PY'
import json
import sys

(tsv, out, mode, data, toolkit, dataset_root, scan_streams,
 decoded_files, decoded_bytes, manifest_bytes, manifest_sha256,
 krypta_decoded_files, krypta_decoded_bytes, krypta_manifest_bytes,
 krypta_manifest_sha256, extract_tree_match, manifest_byte_equal,
 pvz_outputs, pvz_eboot_bytes, expected_decoded_files, expected_decoded_bytes,
 expected_manifest_bytes, expected_manifest_sha256) = sys.argv[1:]

runs = []
with open(tsv, encoding="utf-8") as handle:
    header = handle.readline()
    for line in handle:
        fields = line.rstrip("\n").split("\t")
        if len(fields) != 6:
            continue
        label, wall, user, sys_time, rss, status = fields
        runs.append({
            "label": label,
            "wall_seconds": float(wall),
            "user_seconds": float(user),
            "sys_seconds": float(sys_time),
            "max_rss_bytes": int(rss),
            "exit_code": int(status),
        })

def run_for(label):
    for run in runs:
        if run["label"] == label:
            return run
    return None

def throughput(label, files, nbytes):
    run = run_for(label)
    if run is None or run["wall_seconds"] <= 0:
        return None
    return {
        "wall_seconds": run["wall_seconds"],
        "files_per_second": round(float(files) / run["wall_seconds"], 1),
        "mib_per_second": round((float(nbytes) / (1024 * 1024)) / run["wall_seconds"], 2),
    }

def ratio(left, right, field):
    left_run = run_for(left)
    right_run = run_for(right)
    if left_run is None or right_run is None or right_run[field] == 0:
        return None
    return round(left_run[field] / right_run[field], 2)

document = {
    "schema": 1,
    "mode": mode,
    "dataset_root": dataset_root,
    "data_rpf": data,
    "toolkit": (None if mode == "extract" else toolkit),
    "scan": ({"zlib_streams": int(scan_streams)} if mode != "extract" else None),
    "extraction": {
        "decoded_files": int(decoded_files),
        "decoded_bytes": int(decoded_bytes),
        "manifest_bytes": int(manifest_bytes),
        "manifest_sha256": manifest_sha256 or None,
        "krypta": {
            "decoded_files": int(krypta_decoded_files),
            "decoded_bytes": int(krypta_decoded_bytes),
            "manifest_bytes": int(krypta_manifest_bytes),
            "manifest_sha256": krypta_manifest_sha256 or None,
        },
        "expected": {
            "decoded_files": int(expected_decoded_files),
            "decoded_bytes": int(expected_decoded_bytes),
            "manifest_bytes": int(expected_manifest_bytes),
            "manifest_sha256": expected_manifest_sha256,
        },
        "parity": {
            "manifest_sha256_equal": (
                manifest_sha256 == krypta_manifest_sha256 if mode in ("extract", "full") else None
            ),
            "decoded_file_count_equal": (
                int(decoded_files) == int(krypta_decoded_files)
                if mode in ("extract", "full") else None
            ),
            "decoded_bytes_equal": (
                int(decoded_bytes) == int(krypta_decoded_bytes)
                if mode in ("extract", "full") else None
            ),
            "manifest_bytes_equal": (
                int(manifest_bytes) == int(krypta_manifest_bytes)
                if mode in ("extract", "full") else None
            ),
            "manifest_byte_equal": (
                manifest_byte_equal == "1" if mode in ("extract", "full") else None
            ),
            "tree_equal": (
                extract_tree_match == "1" if mode in ("extract", "full") else None
            ),
            "matches_preserved_fingerprint": (
                int(decoded_files) == int(expected_decoded_files)
                and int(krypta_decoded_files) == int(expected_decoded_files)
                and int(decoded_bytes) == int(expected_decoded_bytes)
                and int(krypta_decoded_bytes) == int(expected_decoded_bytes)
                and int(manifest_bytes) == int(expected_manifest_bytes)
                and int(krypta_manifest_bytes) == int(expected_manifest_bytes)
                and manifest_sha256 == expected_manifest_sha256
                and krypta_manifest_sha256 == expected_manifest_sha256
                if mode in ("extract", "full") else None
            ),
        },
        "throughput": {
            "xbox_extract": throughput("extract", decoded_files, decoded_bytes)
            if mode in ("extract", "full") else None,
            "krypta_extract": throughput("extract_krypta", krypta_decoded_files, krypta_decoded_bytes)
            if mode in ("extract", "full") else None,
        },
        "comparison": {
            "wall_speedup_xbox_over_krypta": ratio("extract", "extract_krypta", "wall_seconds"),
            "peak_rss_ratio_xbox_over_krypta": ratio("extract", "extract_krypta", "max_rss_bytes"),
        },
    },
    "pvz_relink": {
        "outputs": int(pvz_outputs),
        "eboot_bytes": int(pvz_eboot_bytes),
    },
    "runs": runs,
    "note": "One-machine observations. See benchmarks/krypta/README.md for methodology and limits.",
}
text = json.dumps(document, indent=2, sort_keys=True) + "\n"
if out:
    with open(out, "w", encoding="utf-8") as handle:
        handle.write(text)
else:
    sys.stdout.write(text)
PY
else
    if [ -n "$out" ]; then
        mkdir -p "$(dirname "$out")"
        cp "$measurements" "$out"
    else
        cat "$measurements"
    fi
fi

echo "krypta baseline: complete (mode=$mode)" >&2
