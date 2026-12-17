#!/usr/bin/env python3
"""Run extraction-only KRYPTA/xbox-extract pairs and write the preserved recheck JSON.

The reference values live in expected/rpf9-gta6.sh. This script invokes the shell harness so
the measurement and parity checks stay in one place. Pair order alternates because the first
extractor gets the warmer page cache.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
HARNESS = HERE / "run-baseline.sh"
EXPECTED_PATH = HERE / "expected" / "rpf9-gta6.sh"
DEFAULT_OUT = HERE / "results" / "rpf9-extraction-recheck.json"


def read_expected() -> dict[str, int | str]:
    values: dict[str, str] = {}
    for line in EXPECTED_PATH.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, separator, value = line.partition("=")
        if not separator:
            raise SystemExit(f"invalid expected-fingerprint line: {line!r}")
        values[key.strip()] = value.strip()
    return {
        "decoded_files": int(values["expected_decoded_files"]),
        "decoded_bytes": int(values["expected_decoded_bytes"]),
        "manifest_bytes": int(values["expected_manifest_bytes"]),
        "manifest_sha256": values["expected_manifest_sha256"],
    }


def run_pair(number: int) -> dict:
    order = "krypta-first" if number % 2 == 0 else "xbox-first"
    with tempfile.TemporaryDirectory(prefix="krypta-recheck.") as temp:
        result_path = Path(temp) / f"pair-{number}.json"
        environment = dict(os.environ)
        environment["EXTRACT_ORDER"] = order
        process = subprocess.run(
            [
                str(HARNESS),
                "--extract",
                "--json",
                "--out",
                str(result_path),
            ],
            cwd=ROOT,
            env=environment,
            text=True,
            capture_output=True,
        )
        if process.returncode != 0:
            sys.stderr.write(process.stderr)
            raise SystemExit(f"pair {number} failed with exit {process.returncode}")
        result = json.loads(result_path.read_text(encoding="utf-8"))

    if result.get("mode") != "extract":
        raise SystemExit(f"pair {number}: mode is {result.get('mode')!r}, not 'extract'")
    if result.get("toolkit") is not None or result.get("scan") is not None:
        raise SystemExit(f"pair {number}: extraction-only mode unexpectedly used a tool")
    extraction = result["extraction"]
    if extraction["parity"].get("matches_preserved_fingerprint") is not True:
        raise SystemExit(f"pair {number}: preserved fingerprint did not match")

    runs = {run["label"]: run for run in result["runs"]}
    xbox = runs["extract"]
    krypta = runs["extract_krypta"]
    throughput = extraction["throughput"]
    return {
        "pair": number,
        "extract_order": order,
        "toolkit_used": False,
        "xbox_extract": {
            "wall_seconds": xbox["wall_seconds"],
            "user_seconds": xbox["user_seconds"],
            "sys_seconds": xbox["sys_seconds"],
            "max_rss_bytes": xbox["max_rss_bytes"],
            "files_per_second": throughput["xbox_extract"]["files_per_second"],
            "mib_per_second": throughput["xbox_extract"]["mib_per_second"],
        },
        "krypta_extract": {
            "wall_seconds": krypta["wall_seconds"],
            "user_seconds": krypta["user_seconds"],
            "sys_seconds": krypta["sys_seconds"],
            "max_rss_bytes": krypta["max_rss_bytes"],
            "files_per_second": throughput["krypta_extract"]["files_per_second"],
            "mib_per_second": throughput["krypta_extract"]["mib_per_second"],
        },
        "wall_speedup_xbox_over_krypta": extraction["comparison"][
            "wall_speedup_xbox_over_krypta"
        ],
        "peak_rss_ratio_xbox_over_krypta": extraction["comparison"][
            "peak_rss_ratio_xbox_over_krypta"
        ],
        "parity": extraction["parity"],
    }


def median_field(pairs: list[dict], tool: str, field: str) -> float:
    return float(statistics.median(pair[tool][field] for pair in pairs))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pairs", type=int, default=4, help="number of paired runs (default: 4)")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT, help="result JSON path")
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("--pairs must be at least 1")

    expected = read_expected()
    pairs = [run_pair(number) for number in range(1, args.pairs + 1)]
    for pair in pairs:
        for field in (
            "decoded_file_count_equal",
            "decoded_bytes_equal",
            "manifest_bytes_equal",
            "manifest_sha256_equal",
            "manifest_byte_equal",
            "tree_equal",
            "matches_preserved_fingerprint",
        ):
            if pair["parity"].get(field) is not True:
                raise SystemExit(f"pair {pair['pair']}: parity {field} is not true")

    medians = {
        "xbox_extract": {
            "wall_seconds": median_field(pairs, "xbox_extract", "wall_seconds"),
            "max_rss_bytes": int(median_field(pairs, "xbox_extract", "max_rss_bytes")),
            "files_per_second": median_field(pairs, "xbox_extract", "files_per_second"),
            "mib_per_second": median_field(pairs, "xbox_extract", "mib_per_second"),
        },
        "krypta_extract": {
            "wall_seconds": median_field(pairs, "krypta_extract", "wall_seconds"),
            "max_rss_bytes": int(median_field(pairs, "krypta_extract", "max_rss_bytes")),
            "files_per_second": median_field(pairs, "krypta_extract", "files_per_second"),
            "mib_per_second": median_field(pairs, "krypta_extract", "mib_per_second"),
        },
    }
    medians["wall_speedup_xbox_over_krypta"] = round(
        medians["xbox_extract"]["wall_seconds"] / medians["krypta_extract"]["wall_seconds"], 2
    )
    medians["peak_rss_ratio_xbox_over_krypta"] = round(
        medians["xbox_extract"]["max_rss_bytes"] / medians["krypta_extract"]["max_rss_bytes"], 2
    )

    krypta_faster = sum(
        pair["krypta_extract"]["wall_seconds"] < pair["xbox_extract"]["wall_seconds"]
        for pair in pairs
    )
    krypta_lower_rss = sum(
        pair["krypta_extract"]["max_rss_bytes"] < pair["xbox_extract"]["max_rss_bytes"]
        for pair in pairs
    )
    document = {
        "schema": 1,
        "captured_at": dt.date.today().isoformat(),
        "generated_by": "benchmarks/krypta/recheck.py",
        "provenance": (
            f"{len(pairs)} sequential extraction-only harness runs on the machine below. "
            "All game inputs were opened read-only; all extraction output was written under "
            "mktemp directories. No Toolkit binary was invoked. These are one-machine "
            "observations, not universal claims."
        ),
        "machine": {
            "model": "Mac15,3",
            "chip": "Apple M3",
            "memory_gib": 8,
            "os": "macOS 27.2.1",
            "os_build": "26B131",
            "architecture": "arm64",
            "rustc": "rustc 1.100.1 (20ddd0171 2026-11-25)",
        },
        "archive": {
            "path": "/Volumes/T7 Shield/PS5/GTA6/Game/data.rpf",
            "bytes": 481544304,
            "sha256": "e5af629ef458bb7be55cae3dc890c69613c8028060ac765d54a4ccd73991640c",
        },
        "commands": {
            "harness": "benchmarks/krypta/run-baseline.sh --extract --json --out <file>",
            "batch": f"python3 benchmarks/krypta/recheck.py --pairs {len(pairs)} --out <file>",
            "xbox_extract": "./target/release/xbox-extract <archive> --out <dir>",
            "krypta_extract": "./target/release/krypta extract <archive> --out <dir>",
            "extract_order": "alternating xbox-first/krypta-first by pair number",
        },
        "fingerprint": expected,
        "mode_isolation": {
            "toolkit": None,
            "scan": None,
            "verified": True,
        },
        "pairs": pairs,
        "medians": medians,
        "notes": [
            f"Every pair matched the preserved fingerprint exactly; {krypta_faster} of "
            f"{len(pairs)} pairs had the lower KRYPTA wall time.",
            f"KRYPTA wall time was lower in {krypta_faster} of {len(pairs)} pairs; this is "
            "an observation from one machine and a small number of runs, not a universal "
            "speedup claim.",
            f"Peak RSS was lower for KRYPTA in {krypta_lower_rss} of {len(pairs)} pairs; "
            "the median is not evidence of a controlled memory improvement.",
            "The pairs alternate which extractor runs first so page-cache warmth is not "
            "assigned to one tool by a fixed order.",
            "The full 21,918-row manifest is not committed because it contains game-derived "
            "names. The fingerprint in expected/rpf9-gta6.sh pins the observed manifest bytes.",
        ],
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {args.out}")
    print(json.dumps(medians, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
