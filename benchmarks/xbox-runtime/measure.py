#!/usr/bin/env python3
"""Measure ARCANE Xbox read-only load memory and 50M startup throughput.

The script runs the release `arcane` binary under macOS `/usr/bin/time -l`, parses
maximum RSS, peak memory footprint and the `astrix:` throughput line, and writes a
JSON record. `--check` repeats the profiles in a saved record and fails if RSS,
footprint or median throughput crosses the saved limits.

Inputs are opened read-only. No game data is stored in this repository.
"""

from __future__ import annotations

import argparse
import json
import platform
import re
import shlex
import statistics
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARCANE = REPO_ROOT / "elvora-launcher/rust/target/release/arcane"
DEFAULT_PACKAGE = Path("/Volumes/T7 Shield/PS5/GTA6")

RSS = re.compile(r"^\s*(\d+)\s+maximum resident set size", re.MULTILINE)
FOOTPRINT = re.compile(r"^\s*(\d+)\s+peak memory footprint", re.MULTILINE)
TIMES = re.compile(
    r"^\s*([0-9.]+)\s+real\s+([0-9.]+)\s+user\s+([0-9.]+)\s+sys\s*$",
    re.MULTILINE,
)
ASTRIX = re.compile(r"^astrix:\s*(.*)$", re.MULTILINE)

PROFILE_NAMES = ("arcane-xbox", "xbox-load", "xbox-map", "xbox-start-50m")
DEFAULT_PROFILES = PROFILE_NAMES

# Absolute guard rails for this Mac. They are set between the improved measurements
# and the older pre-streaming/pre-lazy baselines, so a return of a full-file copy or
# a large throughput loss fails the check instead of passing silently.
LIMITS = {
    "arcane-xbox": {
        "max_rss_bytes": 32_000_000,
        "max_peak_footprint_bytes": 16_000_000,
    },
    "xbox-load": {
        "max_rss_bytes": 170_000_000,
        "max_peak_footprint_bytes": 160_000_000,
    },
    "xbox-map": {
        "max_rss_bytes": 240_000_000,
        "max_peak_footprint_bytes": 205_000_000,
    },
    "xbox-start-50m": {
        "max_rss_bytes": 285_000_000,
        "max_peak_footprint_bytes": 270_000_000,
        "min_median_instructions_per_second": 8_000_000,
    },
}


def profile_args(name: str, package: Path) -> list[str]:
    if name == "arcane-xbox":
        return ["xbox", str(package)]
    if name == "xbox-load":
        return ["xbox-load", str(package)]
    if name == "xbox-map":
        return ["xbox-map", str(package)]
    if name == "xbox-start-50m":
        return ["xbox-start", str(package), "--execute", "50000000"]
    raise ValueError(f"unknown profile: {name}")


def display_path(path: Path) -> str:
    resolved = path.resolve()
    try:
        return str(resolved.relative_to(REPO_ROOT))
    except ValueError:
        return str(resolved)


def parse_astrix(stdout: str) -> dict[str, str] | None:
    matches = ASTRIX.findall(stdout)
    if not matches:
        return None
    fields: dict[str, str] = {}
    for pair in matches[-1].split():
        key, separator, value = pair.partition("=")
        if separator:
            fields[key] = value
    return fields


def run_sample(
    arcane: Path, profile: str, args: list[str], package: Path
) -> dict[str, object]:
    command = [str(arcane), *args]
    result = subprocess.run(
        ["/usr/bin/time", "-l", *command],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        errors="replace",
        check=False,
    )
    if result.returncode != 0:
        raise SystemExit(
            f"{profile} exited {result.returncode}: {shlex.join(command)}\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    rss = RSS.search(result.stderr)
    footprint = FOOTPRINT.search(result.stderr)
    if rss is None or footprint is None:
        raise SystemExit(
            f"could not parse /usr/bin/time -l for {profile}:\n{result.stderr}"
        )
    timing = TIMES.search(result.stderr)
    sample: dict[str, object] = {
        "exit_code": result.returncode,
        "max_rss_bytes": int(rss.group(1)),
        "peak_footprint_bytes": int(footprint.group(1)),
        "real_seconds": float(timing.group(1)) if timing else None,
        "user_seconds": float(timing.group(2)) if timing else None,
        "sys_seconds": float(timing.group(3)) if timing else None,
    }
    astrix = parse_astrix(result.stdout)
    if astrix is not None:
        for key in ("load_ms", "install_ms", "tls_ms", "execute_ms", "total_ms", "instructions", "instructions_per_second"):
            if key not in astrix:
                raise SystemExit(f"{profile} astrix line is missing {key}: {astrix}")
        sample["astrix"] = {
            key: int(astrix[key])
            for key in (
                "load_ms",
                "install_ms",
                "tls_ms",
                "execute_ms",
                "total_ms",
                "instructions",
                "instructions_per_second",
                "guest_heap_peak",
            )
            if key in astrix and astrix[key].lstrip("-").isdigit()
        }
    if profile == "xbox-start-50m":
        if "astrix" not in sample:
            raise SystemExit(f"{profile} did not print an astrix line:\n{result.stdout}")
        astrix_sample = sample["astrix"]
        assert isinstance(astrix_sample, dict)
        if astrix_sample.get("instructions") != 50_000_000:
            raise SystemExit(
                f"{profile} executed {astrix_sample.get('instructions')} instructions, not 50000000"
            )
    return sample


def summarize(profile: str, samples: list[dict[str, object]]) -> dict[str, object]:
    def median(key: str) -> int:
        return int(statistics.median(int(sample[key]) for sample in samples))  # type: ignore[arg-type]

    def maximum(key: str) -> int:
        return max(int(sample[key]) for sample in samples)  # type: ignore[arg-type]

    summary: dict[str, object] = {
        "max_rss_bytes_max": maximum("max_rss_bytes"),
        "max_rss_bytes_median": median("max_rss_bytes"),
        "peak_footprint_bytes_max": maximum("peak_footprint_bytes"),
        "peak_footprint_bytes_median": median("peak_footprint_bytes"),
    }
    real_values = [
        float(sample["real_seconds"])
        for sample in samples
        if sample.get("real_seconds") is not None
    ]
    if real_values:
        summary["real_seconds_median"] = round(statistics.median(real_values), 3)
    if profile == "xbox-start-50m":
        astrix = [sample["astrix"] for sample in samples]
        throughputs = [int(entry["instructions_per_second"]) for entry in astrix]  # type: ignore[index]
        execute_ms = [int(entry["execute_ms"]) for entry in astrix]  # type: ignore[index]
        load_ms = [int(entry["load_ms"]) for entry in astrix]  # type: ignore[index]
        summary.update(
            {
                "instructions": 50_000_000,
                "instructions_per_second_min": min(throughputs),
                "instructions_per_second_median": int(statistics.median(throughputs)),
                "execute_ms_median": int(statistics.median(execute_ms)),
                "load_ms_median": int(statistics.median(load_ms)),
            }
        )
    return summary


def require_measurement_paths(arcane: Path, package: Path) -> None:
    if not arcane.is_file():
        raise SystemExit(
            f"missing release binary: {arcane}\nBuild it with: cargo build --release -p arcane"
        )
    if not package.is_dir():
        raise SystemExit(f"missing package folder: {package}")
    if not (package / "game_scarlett_master.exe").is_file():
        raise SystemExit(f"missing title image: {package / 'game_scarlett_master.exe'}")


def measure_profiles(
    arcane: Path,
    package: Path,
    names: list[str],
    samples: int,
    warmups: int,
) -> list[tuple[str, dict[str, object]]]:
    measured: list[tuple[str, dict[str, object]]] = []
    for name in names:
        args = profile_args(name, package)
        for _ in range(warmups):
            run_sample(arcane, name, args, package)
        runs = [run_sample(arcane, name, args, package) for _ in range(samples)]
        document = {
            "command": shlex.join([display_path(arcane), *args]),
            "arguments": args,
            "limits": LIMITS[name],
            "samples": runs,
            "summary": summarize(name, runs),
        }
        measured.append((name, document))
    return measured


def check_baseline(
    baseline_path: Path,
    arcane: Path,
    package: Path,
    samples: int,
    warmups: int,
) -> int:
    baseline = json.loads(baseline_path.read_text(encoding="utf-8"))
    profiles = baseline.get("profiles")
    if not isinstance(profiles, dict) or not profiles:
        raise SystemExit(f"{baseline_path} has no profiles to check")
    unknown = [name for name in profiles if name not in PROFILE_NAMES]
    if unknown:
        raise SystemExit(f"{baseline_path} names unknown profile(s): {', '.join(unknown)}")
    failures: list[str] = []
    for name, expected in profiles.items():
        saved_limits = expected.get("limits")
        if saved_limits != LIMITS[name]:
            raise SystemExit(
                f"{baseline_path} limits for {name} are missing, stale, or differ from "
                f"measure.py LIMITS; regenerate the record with --out"
            )
        limits = LIMITS[name]
        _, measured = measure_profiles(arcane, package, [name], samples, warmups)[0]
        summary = measured["summary"]
        assert isinstance(summary, dict)
        rss_limit = limits["max_rss_bytes"]
        footprint_limit = limits["max_peak_footprint_bytes"]
        throughput_limit = limits.get("min_median_instructions_per_second")
        profile_failures: list[str] = []
        line = (
            f"{name}: max_rss={summary['max_rss_bytes_max']} B "
            f"(limit {rss_limit}), peak_footprint={summary['peak_footprint_bytes_max']} B "
            f"(limit {footprint_limit})"
        )
        if int(summary["max_rss_bytes_max"]) > int(rss_limit):
            profile_failures.append(
                f"{name}: max RSS {summary['max_rss_bytes_max']} exceeds {rss_limit}"
            )
        if int(summary["peak_footprint_bytes_max"]) > int(footprint_limit):
            profile_failures.append(
                f"{name}: peak footprint {summary['peak_footprint_bytes_max']} exceeds {footprint_limit}"
            )
        if throughput_limit is not None:
            measured_throughput = summary.get("instructions_per_second_median")
            line += f", throughput_median={measured_throughput} instr/s (min {throughput_limit})"
            if measured_throughput is None or int(measured_throughput) < int(throughput_limit):
                profile_failures.append(
                    f"{name}: median throughput {measured_throughput} is below {throughput_limit}"
                )
        print(f"{line}: {'FAIL' if profile_failures else 'PASS'}")
        failures.extend(profile_failures)
    if failures:
        for failure in failures:
            print(f"REGRESSION: {failure}", file=sys.stderr)
        return 1
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arcane", default=str(DEFAULT_ARCANE))
    parser.add_argument("--package", default=str(DEFAULT_PACKAGE))
    parser.add_argument("--profiles", nargs="+", choices=PROFILE_NAMES, default=list(DEFAULT_PROFILES))
    parser.add_argument("--samples", type=int, default=3)
    parser.add_argument("--warmups", type=int, default=1)
    parser.add_argument("--out", help="write the measured JSON record to this path")
    parser.add_argument(
        "--check",
        metavar="BASELINE_JSON",
        help="run the profiles in a saved record and fail on a regression beyond its limits",
    )
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("--samples must be at least 1")
    if args.warmups < 0:
        parser.error("--warmups cannot be negative")
    if args.check and args.out:
        parser.error("--check and --out cannot be combined")

    arcane = Path(args.arcane)
    package = Path(args.package)
    require_measurement_paths(arcane, package)
    if args.check:
        return check_baseline(Path(args.check), arcane, package, args.samples, args.warmups)

    measured = measure_profiles(arcane, package, args.profiles, args.samples, args.warmups)
    document = {
        "schema": 1,
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "host": {
            "machine": platform.machine(),
            "platform": platform.platform(),
        },
        "package": str(package),
        "method": (
            "release arcane under /usr/bin/time -l; maximum resident set size and peak "
            "memory footprint from macOS time; instructions_per_second from the astrix line; "
            "one warmup followed by the recorded samples"
        ),
        "samples_per_profile": args.samples,
        "warmups": args.warmups,
        "profiles": {name: profile for name, profile in measured},
    }
    text = json.dumps(document, indent=2, sort_keys=True) + "\n"
    if args.out:
        output = Path(args.out)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
