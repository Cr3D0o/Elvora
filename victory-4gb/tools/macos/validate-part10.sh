#!/bin/sh
# Part 10 reproducible validation suite. Builds the Windows unit-test binaries
# and runs Wine unit/bookkeeping checks for the 14 Part 10 validation areas.
# These are deterministic API/translation/bookkeeping tests, NOT a live
# D3D12/D3DMetal or Metal hardware run: no test here creates a real GPU device
# or submits a Metal command buffer. WARP is unavailable in this Wine prefix,
# so WARP-assisted indirect tests early-return. A check fails unless Wine exits
# 0 AND at least one test actually passed. Run from the repository root:
#   tools/macos/validate-part10.sh
# Environment:
#   VICTORY_WINE       Wine executable (default target/wine-cx/bin/wine)
#   VICTORY_PREFIX     Wine prefix (default target/wineprefix-play)
#   VICTORY_BUILD      set to 0 to reuse existing test binaries
set -u

ROOT=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$ROOT" || exit 1
TARGET=x86_64-pc-windows-gnullvm
PATH="/opt/homebrew/opt/rustup/bin:$PATH"
export PATH
WINE=${VICTORY_WINE:-"$ROOT/target/wine-cx/bin/wine"}
PREFIX=${VICTORY_PREFIX:-"$ROOT/target/wineprefix-play"}
[ -x "$WINE" ] || { echo "no Wine at $WINE (set VICTORY_WINE)" >&2; exit 2; }
[ -d "$PREFIX" ] || { echo "no Wine prefix at $PREFIX (set VICTORY_PREFIX)" >&2; exit 2; }
export WINEPREFIX="$PREFIX"
export WINEDEBUG=${WINEDEBUG:--all}

build_exe() {
    crate=$1
    shift
    cargo test --release --target "$TARGET" -p "$crate" "$@" --no-run --message-format=json 2>/dev/null |
        python3 -c 'import json,sys
exe=""
for line in sys.stdin:
    try: m=json.loads(line)
    except Exception: continue
    if m.get("reason")=="compiler-artifact" and m.get("executable") and m.get("profile",{}).get("test"):
        exe=m["executable"]
print(exe)'
}

if [ "${VICTORY_BUILD:-1}" = 1 ]; then
    echo "Building victory-gpu and victory-loader test binaries..."
    GPU_EXE=$(build_exe victory-gpu --lib)
    LOADER_EXE=$(build_exe victory-loader --lib)
else
    GPU_EXE=$(ls -t "$ROOT/target/$TARGET/release/deps"/victory_gpu-*.exe 2>/dev/null | head -1)
    LOADER_EXE=$(ls -t "$ROOT/target/$TARGET/release/deps"/victory_loader-*.exe 2>/dev/null | head -1)
fi
[ -n "$GPU_EXE" ] && [ -x "$GPU_EXE" ] || { echo "victory-gpu test binary not found" >&2; exit 2; }
[ -n "$LOADER_EXE" ] && [ -x "$LOADER_EXE" ] || { echo "victory-loader test binary not found" >&2; exit 2; }
echo "Using $GPU_EXE"
LOG=$(mktemp "${TMPDIR:-/tmp}/victory-part10-validate.XXXXXX")
trap 'rm -f "$LOG"' EXIT INT TERM

PASS=0
FAIL=0
FAILED=""
run_check() {
    name=$1
    exe=$2
    shift 2
    ok=1
    details=""
    for filter in "$@"; do
        if "$WINE" "$exe" "$filter" --test-threads=1 >"$LOG" 2>&1; then
            line=$(grep -E '^test result:' "$LOG" | tail -1)
            passed=$(printf '%s\n' "$line" | sed -n 's/.*ok\. \([0-9][0-9]*\) passed.*/\1/p')
            count_ok=0
            case "$passed" in
                ''|*[!0-9]*) count_ok=0 ;;
                *) [ "$passed" -ge 1 ] && count_ok=1 || count_ok=0 ;;
            esac
            if [ "$count_ok" = 1 ]; then
                details="${details:+$details; }$filter: $line"
            else
                ok=0
                details="${details:+$details; }$filter: RAN 0 TESTS (${line:-no test result})"
                cat "$LOG"
            fi
        else
            ok=0
            details="${details:+$details; }$filter: FAILED"
            cat "$LOG"
        fi
    done
    if [ "$ok" = 1 ]; then
        PASS=$((PASS + 1))
        printf 'PASS  %s — %s\n' "$name" "$details"
    else
        FAIL=$((FAIL + 1))
        FAILED="$FAILED
  $name"
        printf 'FAIL  %s — %s\n' "$name" "$details"
    fi
}

# 1. Device setup table (static emulated device layout and heap properties; no live D3D12CreateDevice).
run_check "01 Device setup table (no live D3D12CreateDevice)" "$GPU_EXE" \
    "resource::tests::device_setup_heap_properties_and_resources_at_addresses"
# 2. Command queue state/bookkeeping tests.
run_check "02 Command queue bookkeeping" "$GPU_EXE" "queue::tests::"
# 3. Fence signalling/bookkeeping tests.
run_check "03 Fence signalling bookkeeping" "$GPU_EXE" "fence::tests::"
# 4. Resource allocation layout and mapping table.
run_check "04 Resource allocation layout" "$GPU_EXE" \
    "resource::tests::heaps_are_zeroed_aligned_memory" \
    "resource::tests::committed_and_placed_resources_map_at_their_gpu_address"
# 5. Host copy/relay/late-wait bookkeeping.
run_check "05 Copy/relay bookkeeping" "$GPU_EXE" "host::relay_tests::" "host::late_tests::"
# 6. Compute shader compile (clamp shaders). No GPU dispatch executes: WARP is
# unavailable in this Wine prefix, and the WARP dispatch test early-returns.
run_check "06 Compute shader compile (no GPU dispatch)" "$GPU_EXE" \
    "indirect::tests::the_clamps_compile"
# 7. ExecuteIndirect unit tests (records, windows, budgets, clamps; WARP-assisted tests early-return when WARP is absent).
run_check "07 ExecuteIndirect units (WARP tests skip)" "$GPU_EXE" "indirect::tests::"
# 8. Pipeline state translation/library unit tests (CPU-side).
run_check "08 Pipeline translation units" "$GPU_EXE" "pipeline::make::tests::" "pipeline::tests::"
# 9. Cross-queue synchronisation tracker (producer queues, shared fences, stalls).
run_check "09 Cross-queue synchronisation tracker" "$GPU_EXE" "sync::tests::" "queue::behind::tests::"
# 10. Submission split/ordering bookkeeping (no Metal command buffer).
run_check "10 Submission split bookkeeping" "$GPU_EXE" "submit::tests::" "host::submit_tests::"
# 11. GPU completion tracker bookkeeping (fences, events, late waits; no GPU).
run_check "11 Completion tracker bookkeeping" "$GPU_EXE" "host::late_tests::" \
    "fence::tests::signals_set_waiting_events"
# 12. Resource destruction/reclaim bookkeeping.
run_check "12 Resource reclaim bookkeeping" "$GPU_EXE" \
    "sync::tests::resource_lifetime_is_safe_on_completion_failure_and_cancel" \
    "resource::tests::committed_and_placed_resources_map_at_their_gpu_address"
# 13. Memory-pressure bookkeeping (adaptive admission, pools, shadow pressure).
run_check "13 Memory-pressure bookkeeping" "$GPU_EXE" "mem::tests::" "cardmem::tests::" "shadow::shadow_memory_tests::"
# 14. Long-duration tracker bookkeeping soak (2,000 submissions; no GPU).
run_check "14 Long-duration tracker soak" "$GPU_EXE" \
    "sync::tests::long_duration_submission_fencing_is_bounded"
# Extra: crash diagnostics (registers, mappings, stack walk, filter guard).
run_check "Crash diagnostics units" "$LOADER_EXE" "crash::tests::"

echo
echo
echo "Part 10 validation (Wine unit/bookkeeping checks, no live D3D12/Metal run): $PASS passed, $FAIL failed"
if [ "$FAIL" -ne 0 ]; then
    printf 'Failed checks:%s\n' "$FAILED"
    exit 1
fi
exit 0
