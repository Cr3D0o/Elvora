#!/usr/bin/env python3
"""Measure the KRYPTA and existing Xbox folder scans with repeated warm runs.

The JSON result is the source of the scan medians in results/. Inputs are only opened
read-only. Wall time is measured directly around each command; a separate
/usr/bin/time -l run supplies peak RSS.
"""

import argparse
import json
import random
import re
import shlex
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

DEFAULT_DATASET_ROOT = "/Volumes/T7 Shield/PS5"
DEFAULT_KRYPTA = "elvora-launcher/rust/target/release/krypta"
DEFAULT_XBOX_SCAN = "elvora-launcher/rust/target/release/xbox-scan"
RSS = re.compile(r"^\s*([0-9]+)\s+maximum resident set size", re.MULTILINE)


def timed_once(command):
    start = time.perf_counter()
    result = subprocess.run(
        command,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        check=False,
    )
    elapsed_ms = (time.perf_counter() - start) * 1000.0
    if result.returncode != 0:
        raise SystemExit(
            f"command exited {result.returncode}: {shlex.join(command)}\n"
            f"{result.stderr.decode(errors='replace')}"
        )
    return elapsed_ms


def rss_once(command):
    with tempfile.NamedTemporaryFile(mode="w+", encoding="utf-8") as timed:
        result = subprocess.run(
            ["/usr/bin/time", "-l", *command],
            stdout=subprocess.DEVNULL,
            stderr=timed,
            check=False,
        )
        timed.seek(0)
        diagnostics = timed.read()
    if result.returncode != 0:
        raise SystemExit(
            f"RSS command exited {result.returncode}: {shlex.join(command)}\n{diagnostics}"
        )
    match = RSS.search(diagnostics)
    if match is None:
        raise SystemExit(
            f"could not parse /usr/bin/time output: {shlex.join(command)}\n{diagnostics}"
        )
    return int(match.group(1))


def summarize(command, walls, rss_bytes):
    walls = sorted(walls)

    def percentile(fraction):
        return walls[min(len(walls) - 1, int(len(walls) * fraction))]

    return {
        "command": shlex.join(command),
        "samples": len(walls),
        "wall_ms": [round(value, 2) for value in walls],
        "median_wall_ms": round(statistics.median(walls), 2),
        "q25_wall_ms": round(percentile(0.25), 2),
        "q75_wall_ms": round(percentile(0.75), 2),
        "min_wall_ms": round(walls[0], 2),
        "max_wall_ms": round(walls[-1], 2),
        "rss_bytes": rss_bytes,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dataset-root", default=DEFAULT_DATASET_ROOT)
    parser.add_argument("--krypta", default=DEFAULT_KRYPTA)
    parser.add_argument("--xbox-scan", default=DEFAULT_XBOX_SCAN)
    parser.add_argument("--runs", type=int, default=21)
    parser.add_argument("--warmups", type=int, default=1)
    parser.add_argument("--json-out")
    args = parser.parse_args()
    if args.runs < 1 or args.warmups < 0:
        parser.error("--runs must be at least 1 and --warmups cannot be negative")

    root = Path(args.dataset_root)
    pvz = root / "Plants Vs. Zombies" / "PPSA29802-app"
    gta = root / "GTA6" / "Game"
    if not pvz.is_dir():
        raise SystemExit(f"missing PvZ folder: {pvz}")
    if not gta.is_dir():
        raise SystemExit(f"missing GTA VI Game folder: {gta}")

    commands = {
        "xbox_scan_pvz": [args.xbox_scan, "--files", str(pvz)],
        "krypta_scan_pvz_jobs_1": [
            args.krypta,
            "scan",
            str(pvz),
            "--jobs",
            "1",
            "--json",
        ],
        "krypta_scan_pvz_jobs_8": [
            args.krypta,
            "scan",
            str(pvz),
            "--jobs",
            "8",
            "--json",
        ],
        "xbox_scan_gta6_game": [args.xbox_scan, "--files", str(gta)],
        "krypta_scan_gta6_game_jobs_8": [
            args.krypta,
            "scan",
            str(gta),
            "--jobs",
            "8",
            "--json",
        ],
    }

    for _ in range(args.warmups):
        for command in commands.values():
            timed_once(command)
    samples = {label: [] for label in commands}
    order = list(commands)
    generator = random.Random(20261208)
    for _ in range(args.runs):
        generator.shuffle(order)
        for label in order:
            samples[label].append(timed_once(commands[label]))
    measured = {
        label: summarize(commands[label], samples[label], rss_once(commands[label]))
        for label in commands
    }
    pvz_xbox = measured["xbox_scan_pvz"]["median_wall_ms"]
    pvz_krypta = measured["krypta_scan_pvz_jobs_8"]["median_wall_ms"]
    gta_xbox = measured["xbox_scan_gta6_game"]["median_wall_ms"]
    gta_krypta = measured["krypta_scan_gta6_game_jobs_8"]["median_wall_ms"]
    document = {
        "method": (
            "randomized command order; one warmup and repeated direct timed runs per command; "
            "time.perf_counter around the child process; median wall time; separate "
            "/usr/bin/time -l sample for peak RSS"
        ),
        "dataset_root": str(root),
        "runs_per_command": args.runs,
        "warmups": args.warmups,
        "measurements": measured,
        "speedup": {
            "pvz_median_xbox_over_krypta": round(pvz_xbox / pvz_krypta, 2),
            "gta6_median_xbox_over_krypta": round(gta_xbox / gta_krypta, 2),
        },
        "note": "Identification-only scan measurements; not archive extraction or conversion.",
    }
    text = json.dumps(document, indent=2, sort_keys=True) + "\n"
    if args.json_out:
        output = Path(args.json_out)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
