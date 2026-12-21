#!/usr/bin/env python3
"""Measure ARCANE Xbox runtime memory, startup, loading and rendering profiles.

The script runs the release `arcane` binary (and `xbox-assets` for the asset-load
profile) under macOS `/usr/bin/time -l`, parses maximum RSS, peak memory footprint,
swap activity and the `astrix:` throughput line, samples system swap usage, and
writes a JSON record. `--check` repeats the profiles in a saved record and fails if
RSS, footprint, latency or throughput crosses the saved limits.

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
import threading
from datetime import datetime, timezone
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARCANE = REPO_ROOT / "elvora-launcher/rust/target/release/arcane"
DEFAULT_XBOX_ASSETS = REPO_ROOT / "elvora-launcher/rust/target/release/xbox-assets"
DEFAULT_PACKAGE = Path("/Volumes/T7 Shield/PS5/GTA6")

RSS = re.compile(r"^\s*(\d+)\s+maximum resident set size", re.MULTILINE)
FOOTPRINT = re.compile(r"^\s*(\d+)\s+peak memory footprint", re.MULTILINE)
SWAPS = re.compile(r"^\s*(\d+)\s+swaps\s*$", re.MULTILINE)
PAGE_RECLAIMS = re.compile(r"^\s*(\d+)\s+page reclaims", re.MULTILINE)
PAGE_FAULTS = re.compile(r"^\s*(\d+)\s+page faults", re.MULTILINE)
BLOCK_INPUTS = re.compile(r"^\s*(\d+)\s+block input operations", re.MULTILINE)
BLOCK_OUTPUTS = re.compile(r"^\s*(\d+)\s+block output operations", re.MULTILINE)
TIMES = re.compile(
    r"^\s*([0-9.]+)\s+real\s+([0-9.]+)\s+user\s+([0-9.]+)\s+sys\s*$",
    re.MULTILINE,
)
ASTRIX = re.compile(r"^astrix:\s*(.*)$", re.MULTILINE)
GUEST_MEMORY = re.compile(r"^memory:\s*(.*)$", re.MULTILINE)
SWAP_USED = re.compile(r"used\s*=\s*([0-9.]+)M")
ASSET_HEADER = re.compile(
    r"^(.+):\s*(\d+)\s+resources,\s*(\d+)\s+prefetch job\(s\)\s+queued\s*$",
    re.MULTILINE,
)
ASSET_STATS = re.compile(r"^stats:\s*(.*)$", re.MULTILINE)

PROFILE_NAMES = (
    "arcane-xbox",
    "xbox-load",
    "xbox-map",
    "xbox-start-1000",
    "xbox-start-50m",
    "profile-frames",
    "profile-frames-noreadback",
    "asset-load",
)
DEFAULT_PROFILES = PROFILE_NAMES
RENDER_PROFILES = {"profile-frames", "profile-frames-noreadback"}
START_INSTRUCTIONS = {"xbox-start-1000": 1000, "xbox-start-50m": 50_000_000}
GUEST_MEMORY_PROFILES = {"xbox-load", *START_INSTRUCTIONS}
SWAP_POLL_SECONDS = 0.05

# Absolute guard rails for this Mac. They are set between the improved measurements
# and the older pre-streaming/pre-lazy baselines, so a return of a full-file copy or
# a large throughput loss fails the check instead of passing silently. The four
# original limits stay unchanged so their saved records remain valid.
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
    "xbox-start-1000": {
        "max_rss_bytes": 230_000_000,
        "max_peak_footprint_bytes": 220_000_000,
        "max_guest_committed_bytes": 240_000_000,
        "max_real_seconds": 15.0,
    },
    "xbox-start-50m": {
        "max_rss_bytes": 285_000_000,
        "max_peak_footprint_bytes": 270_000_000,
        "min_median_instructions_per_second": 8_000_000,
    },
    "profile-frames": {
        "max_rss_bytes": 400_000_000,
        "max_peak_footprint_bytes": 300_000_000,
        "max_mean_frame_ms": 50.0,
    },
    "profile-frames-noreadback": {
        "max_rss_bytes": 400_000_000,
        "max_peak_footprint_bytes": 300_000_000,
        "max_mean_frame_ms": 50.0,
    },
    "asset-load": {
        "max_rss_bytes": 160_000_000,
        "max_peak_footprint_bytes": 120_000_000,
        "min_assets_loaded": 32,
        "max_real_seconds": 30.0,
    },
}

# Guest committed-memory guard rails for older saved records whose limits cannot
# change without making those records fail the stale-limit check. The new profile
# carries its own max_guest_committed_bytes limit in LIMITS.
GUEST_MEMORY_LIMITS = {
    "xbox-load": 220_000_000,
    "xbox-start-50m": 245_000_000,
}


def profile_program(name: str, arcane: Path, xbox_assets: Path) -> Path:
    if name == "asset-load":
        return xbox_assets
    return arcane


def asset_archive(package: Path) -> Path:
    for candidate in (package / "data.rpf", package / "Game" / "data.rpf"):
        if candidate.is_file():
            return candidate
    return package / "data.rpf"


def profile_args(name: str, package: Path) -> list[str]:
    if name == "arcane-xbox":
        return ["xbox", str(package)]
    if name == "xbox-load":
        return ["xbox-load", str(package)]
    if name == "xbox-map":
        return ["xbox-map", str(package)]
    if name == "xbox-start-1000":
        return ["xbox-start", str(package), "--execute", "1000"]
    if name == "xbox-start-50m":
        return ["xbox-start", str(package), "--execute", "50000000"]
    if name == "profile-frames":
        return [
            "profile",
            "frames",
            "--frames",
            "300",
            "--width",
            "256",
            "--height",
            "256",
            "--json",
        ]
    if name == "profile-frames-noreadback":
        return [
            "profile",
            "frames",
            "--frames",
            "300",
            "--width",
            "256",
            "--height",
            "256",
            "--json",
            "--no-readback",
        ]
    if name == "asset-load":
        return [
            str(asset_archive(package)),
            "--limit",
            "8388608",
            *[part for index in range(32) for part in ("--asset", str(index))],
            "--repeat",
            "16",
            "--cache-bytes",
            "8MiB",
            "--workers",
            "4",
        ]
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


def parse_guest_memory(stdout: str) -> dict[str, int | float] | None:
    matches = GUEST_MEMORY.findall(stdout)
    if not matches:
        return None
    fields: dict[str, int | float] = {}
    for pair in matches[-1].split():
        key, separator, value = pair.partition("=")
        if not separator:
            continue
        if key == "fragmentation":
            try:
                fields["fragmentation_percent"] = float(value.rstrip("%"))
            except ValueError:
                pass
        else:
            try:
                fields[key] = int(value)
            except ValueError:
                continue
    required = ("reserved", "committed", "writable", "regions", "free", "largest_free")
    if any(not isinstance(fields.get(key), int) for key in required):
        return None
    return fields


def read_swap_used_mb() -> float | None:
    try:
        result = subprocess.run(
            ["sysctl", "-n", "vm.swapusage"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            errors="replace",
            check=False,
        )
    except OSError:
        return None
    if result.returncode != 0:
        return None
    match = SWAP_USED.search(result.stdout)
    if match is None:
        return None
    try:
        return float(match.group(1))
    except ValueError:
        return None


class SwapMonitor:
    """Poll macOS system swap usage while one profiled command runs."""

    def __init__(self, interval: float = SWAP_POLL_SECONDS) -> None:
        self.interval = interval
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self.before: float | None = None
        self.peak: float | None = None
        self.after: float | None = None

    def start(self) -> None:
        self.before = read_swap_used_mb()
        self.peak = self.before
        self._thread = threading.Thread(target=self._poll, daemon=True)
        self._thread.start()

    def _poll(self) -> None:
        while not self._stop.wait(self.interval):
            sample = read_swap_used_mb()
            if sample is not None and (self.peak is None or sample > self.peak):
                self.peak = sample

    def stop(self) -> dict[str, float | None]:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=2.0)
        self.after = read_swap_used_mb()
        for value in (self.before, self.after):
            if value is not None and (self.peak is None or value > self.peak):
                self.peak = value
        delta = (
            round(self.after - self.before, 3)
            if self.before is not None and self.after is not None
            else None
        )
        return {
            "swap_used_mb_before": self.before,
            "swap_used_mb_after": self.after,
            "swap_used_mb_peak": self.peak,
            "swap_used_mb_delta": delta,
        }


def parse_last_json(stdout: str) -> dict[str, object] | None:
    for line in reversed(stdout.splitlines()):
        text = line.strip()
        if not text.startswith("{"):
            continue
        try:
            document = json.loads(text)
        except json.JSONDecodeError:
            continue
        if isinstance(document, dict):
            return document
    return None


def nested(document: object, *keys: str) -> object | None:
    current = document
    for key in keys:
        if not isinstance(current, dict):
            return None
        current = current.get(key)
    return current


def parse_render_report(stdout: str) -> dict[str, object] | None:
    report = parse_last_json(stdout)
    if report is None:
        return None
    cache = report.get("cache") if isinstance(report.get("cache"), dict) else {}
    cpu = report.get("cpu") if isinstance(report.get("cpu"), dict) else {}
    gpu = report.get("gpu") if isinstance(report.get("gpu"), dict) else {}
    frame_time = (
        report.get("frame_time") if isinstance(report.get("frame_time"), dict) else {}
    )
    fps = report.get("fps") if isinstance(report.get("fps"), dict) else {}
    diagnosis = (
        report.get("diagnosis") if isinstance(report.get("diagnosis"), dict) else {}
    )
    workload = (
        report.get("workload") if isinstance(report.get("workload"), dict) else {}
    )
    config = workload.get("config") if isinstance(workload.get("config"), dict) else {}
    return {
        "workload_id": workload.get("id"),
        "presented_frame": workload.get("presented_frame"),
        "measured_frames": config.get("measured_frames"),
        "mean_fps": fps.get("mean"),
        "one_percent_low_fps": fps.get("one_percent_low"),
        "mean_frame_ms": frame_time.get("mean_ms"),
        "p50_frame_ms": frame_time.get("p50_ms"),
        "p95_frame_ms": frame_time.get("p95_ms"),
        "p99_frame_ms": frame_time.get("p99_ms"),
        "cpu_submit_ns_per_frame": cpu.get("submit_ns_per_frame"),
        "cpu_wait_ns_per_frame": cpu.get("wait_ns_per_frame"),
        "cpu_readback_ns_per_frame": cpu.get("readback_ns_per_frame"),
        "cpu_wait_share_of_mean_frame": cpu.get("wait_share_of_mean_frame"),
        "cpu_submit_readback_ms_per_frame": cpu.get("submit_readback_ms_per_frame"),
        "cpu_process_rss_mb": cpu.get("process_rss_mb"),
        "readback_enabled": cpu.get("readback_enabled"),
        "gpu_timestamps_available": gpu.get("timestamps_available"),
        "gpu_execution_time_ns": gpu.get("execution_time_ns"),
        "gpu_timed_frames": gpu.get("gpu_timed_frames"),
        "gpu_unavailable_reason": gpu.get("unavailable_reason"),
        "target_allocations": cache.get("target_allocations"),
        "buffer_allocations": cache.get("buffer_allocations"),
        "queue_allocations": cache.get("queue_allocations"),
        "render_pass_allocations": cache.get("render_pass_allocations"),
        "readbacks": cache.get("readbacks"),
        "readback_allocations": cache.get("readback_allocations"),
        "readback_reuses": cache.get("readback_reuses"),
        "diagnosis_kind": diagnosis.get("kind"),
    }


def parse_asset_load(stdout: str) -> dict[str, object] | None:
    header = ASSET_HEADER.search(stdout)
    stats_match = ASSET_STATS.search(stdout)
    if header is None and stats_match is None:
        return None
    stats: dict[str, int | float] = {}
    if stats_match is not None:
        for pair in stats_match.group(1).split():
            key, separator, value = pair.partition("=")
            if not separator:
                continue
            try:
                stats[key] = int(value)
            except ValueError:
                try:
                    stats[key] = float(value)
                except ValueError:
                    continue
    document: dict[str, object] = {"stats": stats}
    if header is not None:
        document["resources"] = int(header.group(2))
        document["prefetch_queued"] = int(header.group(3))
    return document


def run_sample(
    program: Path, profile: str, args: list[str], package: Path
) -> dict[str, object]:
    del package
    command = [str(program), *args]
    monitor = SwapMonitor()
    monitor.start()
    try:
        result = subprocess.run(
            ["/usr/bin/time", "-l", *command],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            check=False,
        )
    finally:
        swap = monitor.stop()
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

    def optional_count(pattern: re.Pattern[str]) -> int | None:
        match = pattern.search(result.stderr)
        return int(match.group(1)) if match is not None else None

    sample: dict[str, object] = {
        "exit_code": result.returncode,
        "max_rss_bytes": int(rss.group(1)),
        "peak_footprint_bytes": int(footprint.group(1)),
        "real_seconds": float(timing.group(1)) if timing else None,
        "user_seconds": float(timing.group(2)) if timing else None,
        "sys_seconds": float(timing.group(3)) if timing else None,
        "swaps": optional_count(SWAPS),
        "page_reclaims": optional_count(PAGE_RECLAIMS),
        "page_faults": optional_count(PAGE_FAULTS),
        "block_inputs": optional_count(BLOCK_INPUTS),
        "block_outputs": optional_count(BLOCK_OUTPUTS),
    }
    sample.update(swap)
    astrix = parse_astrix(result.stdout)
    if astrix is not None:
        for key in (
            "load_ms",
            "install_ms",
            "tls_ms",
            "execute_ms",
            "total_ms",
            "instructions",
            "instructions_per_second",
        ):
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
                "probe_ms",
                "metal_ms",
            )
            if key in astrix and astrix[key].lstrip("-").isdigit()
        }
    if profile in RENDER_PROFILES:
        render = parse_render_report(result.stdout)
        if render is None:
            raise SystemExit(
                f"{profile} did not print a JSON render report:\n{result.stdout}\n{result.stderr}"
            )
        sample["render"] = render
    guest_memory = parse_guest_memory(result.stdout)
    if profile in GUEST_MEMORY_PROFILES:
        if guest_memory is None:
            raise SystemExit(
                f"{profile} did not print a complete memory: line:\n{result.stdout}"
            )
        sample["guest_memory"] = guest_memory
    elif guest_memory is not None:
        sample["guest_memory"] = guest_memory
    if profile == "asset-load":
        asset_load = parse_asset_load(result.stdout)
        if asset_load is None:
            raise SystemExit(
                f"{profile} did not print asset-load output:\n{result.stdout}\n{result.stderr}"
            )
        sample["asset_load"] = asset_load
    if profile in RENDER_PROFILES:
        render = sample.get("render")
        if not isinstance(render, dict):
            raise SystemExit(f"{profile} did not print a render JSON report")
        frames = render.get("measured_frames")
        if not isinstance(frames, int) or frames < 1:
            raise SystemExit(f"{profile} did not report a positive measured frame count")
        expects_readback = profile == "profile-frames"
        if render.get("readback_enabled") is not expects_readback:
            raise SystemExit(
                f"{profile} reported readback_enabled={render.get('readback_enabled')}"
            )
        expected_allocations = {
            "target_allocations": 1,
            "buffer_allocations": 2,
            "queue_allocations": 1,
            "render_pass_allocations": 1,
        }
        for key, expected in expected_allocations.items():
            if render.get(key) != expected:
                raise SystemExit(
                    f"{profile} reported {key}={render.get(key)}, expected {expected}"
                )
        if expects_readback:
            if render.get("readback_allocations") != 1:
                raise SystemExit(
                    f"{profile} reported {render.get('readback_allocations')} readback allocation(s), expected 1"
                )
            reuses = render.get("readback_reuses")
            if not isinstance(reuses, int) or reuses < frames:
                raise SystemExit(
                    f"{profile} reported {reuses} readback reuse(s) for {frames} measured frames"
                )
        elif (
            render.get("readback_allocations") != 0
            or render.get("readback_reuses") != 0
            or render.get("readbacks") != 0
        ):
            raise SystemExit(f"{profile} reported readback work with --no-readback")
        if render.get("gpu_timestamps_available") is True:
            if render.get("gpu_timed_frames") != frames:
                raise SystemExit(
                    f"{profile} reported partial GPU timestamp coverage: {render.get('gpu_timed_frames')}/{frames}"
                )
    if profile in START_INSTRUCTIONS:
        expected = START_INSTRUCTIONS[profile]
        if "astrix" not in sample:
            raise SystemExit(f"{profile} did not print an astrix line:\n{result.stdout}")
        astrix_sample = sample["astrix"]
        assert isinstance(astrix_sample, dict)
        if astrix_sample.get("instructions") != expected:
            raise SystemExit(
                f"{profile} executed {astrix_sample.get('instructions')} instructions, not {expected}"
            )
        entry_marker = f"executed {expected} instruction(s)"
        if not any(
            line.startswith("F ENTRY:") and entry_marker in line
            for line in result.stdout.splitlines()
        ):
            raise SystemExit(
                f"{profile} F ENTRY line does not report {entry_marker}:\n{result.stdout}"
            )
        stop_line = (
            f"K START: STOPPED — instruction budget {expected} reached after "
            f"{expected} instruction(s)"
        )
        if not any(line.startswith(stop_line) for line in result.stdout.splitlines()):
            raise SystemExit(
                f"{profile} did not print the expected stop line {stop_line!r}:\n{result.stdout}"
            )
    return sample


def numeric_median(samples: list[dict[str, object]], *path: str) -> int | float | None:
    values: list[int | float] = []
    for sample in samples:
        current: object | None = sample
        for key in path:
            if not isinstance(current, dict):
                current = None
                break
            current = current.get(key)
        if isinstance(current, bool) or not isinstance(current, (int, float)):
            continue
        values.append(current)
    if not values:
        return None
    value = statistics.median(values)
    if all(isinstance(item, int) for item in values):
        return int(value)
    return round(float(value), 3)


def summarize(profile: str, samples: list[dict[str, object]]) -> dict[str, object]:
    def median(key: str) -> int:
        return int(statistics.median(int(sample[key]) for sample in samples))  # type: ignore[arg-type]

    def maximum(key: str) -> int:
        return max(int(sample[key]) for sample in samples)  # type: ignore[arg-type]

    def optional_median(key: str) -> int | float | None:
        values = [
            sample[key]
            for sample in samples
            if isinstance(sample.get(key), (int, float))
            and not isinstance(sample.get(key), bool)
        ]
        if not values:
            return None
        value = statistics.median(values)
        return int(value) if all(isinstance(item, int) for item in values) else round(float(value), 3)

    summary: dict[str, object] = {
        "max_rss_bytes_max": maximum("max_rss_bytes"),
        "max_rss_bytes_median": median("max_rss_bytes"),
        "peak_footprint_bytes_max": maximum("peak_footprint_bytes"),
        "peak_footprint_bytes_median": median("peak_footprint_bytes"),
        "swaps_max": optional_median("swaps"),
        "swap_used_mb_peak_max": optional_median("swap_used_mb_peak"),
        "swap_used_mb_delta_max": optional_median("swap_used_mb_delta"),
    }
    # `swaps_max`/swap fields above use the median so a single noisy poll does not
    # create a false regression; keep explicit maxima for the time-l counters.
    swap_counts = [sample.get("swaps") for sample in samples]
    numeric_swaps = [int(value) for value in swap_counts if isinstance(value, int)]
    if numeric_swaps:
        summary["swaps_max"] = max(numeric_swaps)
    swap_peaks = [
        float(sample["swap_used_mb_peak"])
        for sample in samples
        if isinstance(sample.get("swap_used_mb_peak"), (int, float))
    ]
    if swap_peaks:
        summary["swap_used_mb_peak_max"] = round(max(swap_peaks), 3)
    swap_deltas = [
        abs(float(sample["swap_used_mb_delta"]))
        for sample in samples
        if isinstance(sample.get("swap_used_mb_delta"), (int, float))
    ]
    if swap_deltas:
        summary["swap_used_mb_delta_max"] = round(max(swap_deltas), 3)
    real_values = [
        float(sample["real_seconds"])
        for sample in samples
        if sample.get("real_seconds") is not None
    ]
    if real_values:
        summary["real_seconds_median"] = round(statistics.median(real_values), 3)

    astrix_entries = [
        sample["astrix"]
        for sample in samples
        if isinstance(sample.get("astrix"), dict)
    ]
    if astrix_entries:
        for phase in (
            "load_ms",
            "probe_ms",
            "metal_ms",
            "install_ms",
            "tls_ms",
            "execute_ms",
            "total_ms",
        ):
            value = numeric_median(samples, "astrix", phase)
            if value is not None:
                summary[f"{phase}_median"] = int(value)
    if profile in START_INSTRUCTIONS:
        expected = START_INSTRUCTIONS[profile]
        astrix = [sample["astrix"] for sample in samples]
        throughputs = [int(entry["instructions_per_second"]) for entry in astrix]  # type: ignore[index]
        summary.update(
            {
                "instructions": expected,
                "instructions_per_second_min": min(throughputs),
                "instructions_per_second_median": int(statistics.median(throughputs)),
            }
        )
    if any(isinstance(sample.get("guest_memory"), dict) for sample in samples):
        guest_fields = {
            "guest_reserved_bytes_median": "reserved",
            "guest_committed_bytes_median": "committed",
            "guest_writable_bytes_median": "writable",
            "guest_regions_median": "regions",
            "guest_free_bytes_median": "free",
            "guest_largest_free_bytes_median": "largest_free",
        }
        for label, key in guest_fields.items():
            summary[label] = numeric_median(samples, "guest_memory", key)
    if profile in RENDER_PROFILES:
        render_fields = {
            "mean_frame_ms_median": ("render", "mean_frame_ms"),
            "mean_fps_median": ("render", "mean_fps"),
            "p50_frame_ms_median": ("render", "p50_frame_ms"),
            "p95_frame_ms_median": ("render", "p95_frame_ms"),
            "cpu_submit_ns_median": ("render", "cpu_submit_ns_per_frame"),
            "cpu_wait_ns_median": ("render", "cpu_wait_ns_per_frame"),
            "cpu_readback_ns_median": ("render", "cpu_readback_ns_per_frame"),
            "gpu_execution_ns_median": ("render", "gpu_execution_time_ns"),
            "gpu_timed_frames_median": ("render", "gpu_timed_frames"),
            "readback_allocations_median": ("render", "readback_allocations"),
            "readback_reuses_median": ("render", "readback_reuses"),
            "render_pass_allocations_median": ("render", "render_pass_allocations"),
            "target_allocations_median": ("render", "target_allocations"),
            "buffer_allocations_median": ("render", "buffer_allocations"),
            "queue_allocations_median": ("render", "queue_allocations"),
        }
        for label, path in render_fields.items():
            summary[label] = numeric_median(samples, *path)
    if profile == "asset-load":
        asset_stats = {
            "asset_resources_median": ("asset_load", "resources"),
            "asset_prefetch_queued_median": ("asset_load", "prefetch_queued"),
        }
        for label, path in asset_stats.items():
            summary[label] = numeric_median(samples, *path)
        stats_keys = (
            "workers",
            "loaded",
            "bytes_inflated",
            "cache_hits",
            "cache_misses",
            "coalesced",
            "evictions",
            "bypasses",
            "cached_assets",
            "cached_bytes",
        )
        for key in stats_keys:
            summary[f"asset_{key}_median"] = numeric_median(
                samples, "asset_load", "stats", key
            )
    return summary


def require_measurement_paths(
    arcane: Path, xbox_assets: Path, package: Path, names: list[str]
) -> None:
    if not arcane.is_file():
        raise SystemExit(
            f"missing release binary: {arcane}\nBuild it with: cargo build --release -p arcane"
        )
    if "asset-load" in names and not xbox_assets.is_file():
        raise SystemExit(
            f"missing release binary: {xbox_assets}\n"
            "Build it with: cargo build --release -p xbox-detect --bin xbox-assets"
        )
    if not package.is_dir():
        raise SystemExit(f"missing package folder: {package}")
    if not (package / "game_scarlett_master.exe").is_file():
        raise SystemExit(f"missing title image: {package / 'game_scarlett_master.exe'}")


def measure_profiles(
    arcane: Path,
    xbox_assets: Path,
    package: Path,
    names: list[str],
    samples: int,
    warmups: int,
) -> list[tuple[str, dict[str, object]]]:
    measured: list[tuple[str, dict[str, object]]] = []
    for name in names:
        program = profile_program(name, arcane, xbox_assets)
        args = profile_args(name, package)
        for _ in range(warmups):
            run_sample(program, name, args, package)
        runs = [run_sample(program, name, args, package) for _ in range(samples)]
        document = {
            "command": shlex.join([display_path(program), *args]),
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
    xbox_assets: Path,
    package: Path,
    samples: int,
    warmups: int,
    selected: list[str] | None = None,
) -> int:
    baseline = json.loads(baseline_path.read_text(encoding="utf-8"))
    profiles = baseline.get("profiles")
    if not isinstance(profiles, dict) or not profiles:
        raise SystemExit(f"{baseline_path} has no profiles to check")
    unknown = [name for name in profiles if name not in PROFILE_NAMES]
    if unknown:
        raise SystemExit(f"{baseline_path} names unknown profile(s): {', '.join(unknown)}")
    require_measurement_paths(
        arcane,
        xbox_assets,
        package,
        selected if selected is not None else list(profiles),
    )
    failures: list[str] = []
    for name, expected in profiles.items():
        if selected is not None and name not in selected:
            continue
        saved_limits = expected.get("limits")
        if not isinstance(saved_limits, dict) or not saved_limits:
            raise SystemExit(
                f"{baseline_path} limits for {name} are missing or empty; regenerate the record with --out"
            )
        current_limits = LIMITS[name]
        stale = [
            key
            for key, value in saved_limits.items()
            if current_limits.get(key) != value
        ]
        if stale:
            raise SystemExit(
                f"{baseline_path} limits for {name} are stale or differ from "
                f"measure.py LIMITS ({', '.join(sorted(stale))}); regenerate the record with --out"
            )
        # Check only the limits stored in the record. Older records that predate a
        # summary field keep working, while newly saved records include all limits.
        limits = saved_limits
        _, measured = measure_profiles(
            arcane, xbox_assets, package, [name], samples, warmups
        )[0]
        summary = measured["summary"]
        assert isinstance(summary, dict)
        profile_failures: list[str] = []
        rss_limit = limits.get("max_rss_bytes")
        if name in RENDER_PROFILES:
            saved_samples = expected.get("samples")
            saved_render = (
                saved_samples[0].get("render")
                if isinstance(saved_samples, list)
                and saved_samples
                and isinstance(saved_samples[0], dict)
                else None
            )
            if isinstance(saved_render, dict) and saved_render.get("gpu_timestamps_available") is True:
                frames = saved_render.get("measured_frames")
                timed = summary.get("gpu_timed_frames_median")
                if timed != frames or summary.get("gpu_execution_ns_median") is None:
                    profile_failures.append(
                        f"{name}: GPU timestamp coverage {timed}/{frames} does not match the saved record"
                    )
        footprint_limit = limits.get("max_peak_footprint_bytes")
        throughput_limit = limits.get("min_median_instructions_per_second")
        guest_limit = limits.get("max_guest_committed_bytes")
        if guest_limit is None:
            guest_limit = GUEST_MEMORY_LIMITS.get(name)
        line = (
            f"{name}: max_rss={summary.get('max_rss_bytes_max')} B "
            f"(limit {rss_limit}), peak_footprint={summary.get('peak_footprint_bytes_max')} B "
            f"(limit {footprint_limit})"
        )
        if rss_limit is not None and int(summary["max_rss_bytes_max"]) > int(rss_limit):  # type: ignore[arg-type]
            profile_failures.append(
                f"{name}: max RSS {summary['max_rss_bytes_max']} exceeds {rss_limit}"
            )
        if footprint_limit is not None and int(summary["peak_footprint_bytes_max"]) > int(footprint_limit):  # type: ignore[arg-type]
            profile_failures.append(
                f"{name}: peak footprint {summary['peak_footprint_bytes_max']} exceeds {footprint_limit}"
            )
        measured_committed = summary.get("guest_committed_bytes_median")
        if name in GUEST_MEMORY_PROFILES or guest_limit is not None:
            if guest_limit is not None:
                line += (
                    f", guest_committed_bytes_median={measured_committed} B "
                    f"(limit {guest_limit})"
                )
            if measured_committed is None:
                profile_failures.append(
                    f"{name}: guest committed memory measurement is missing"
                )
            elif guest_limit is not None and int(measured_committed) > int(guest_limit):
                profile_failures.append(
                    f"{name}: median guest committed memory {measured_committed} exceeds {guest_limit}"
                )
        if throughput_limit is not None:
            measured_throughput = summary.get("instructions_per_second_median")
            line += f", throughput_median={measured_throughput} instr/s (min {throughput_limit})"
            if measured_throughput is None or int(measured_throughput) < int(throughput_limit):
                profile_failures.append(
                    f"{name}: median throughput {measured_throughput} is below {throughput_limit}"
                )
        max_mean_frame_ms = limits.get("max_mean_frame_ms")
        if max_mean_frame_ms is not None:
            measured_frame_ms = summary.get("mean_frame_ms_median")
            line += f", mean_frame_ms_median={measured_frame_ms} (max {max_mean_frame_ms})"
            if measured_frame_ms is None or float(measured_frame_ms) > float(max_mean_frame_ms):  # type: ignore[arg-type]
                profile_failures.append(
                    f"{name}: median mean frame time {measured_frame_ms} exceeds {max_mean_frame_ms}"
                )
        min_assets_loaded = limits.get("min_assets_loaded")
        if min_assets_loaded is not None:
            measured_assets = summary.get("asset_loaded_median")
            line += f", asset_loaded_median={measured_assets} (min {min_assets_loaded})"
            if measured_assets is None or int(measured_assets) < int(min_assets_loaded):  # type: ignore[arg-type]
                profile_failures.append(
                    f"{name}: median loaded assets {measured_assets} is below {min_assets_loaded}"
                )
        max_real_seconds = limits.get("max_real_seconds")
        if max_real_seconds is not None:
            measured_real = summary.get("real_seconds_median")
            line += f", real_seconds_median={measured_real} (max {max_real_seconds})"
            if measured_real is None or float(measured_real) > float(max_real_seconds):  # type: ignore[arg-type]
                profile_failures.append(
                    f"{name}: median real time {measured_real} s exceeds {max_real_seconds} s"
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
    parser.add_argument("--xbox-assets", default=str(DEFAULT_XBOX_ASSETS))
    parser.add_argument("--package", default=str(DEFAULT_PACKAGE))
    parser.add_argument("--profiles", nargs="+", choices=PROFILE_NAMES, default=None)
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
    xbox_assets = Path(args.xbox_assets)
    package = Path(args.package)
    if args.check:
        baseline = json.loads(Path(args.check).read_text(encoding="utf-8"))
        saved = baseline.get("profiles", {})
        if not isinstance(saved, dict):
            raise SystemExit(f"{args.check} has no profiles to check")
        if args.profiles:
            unknown_selected = [name for name in args.profiles if name not in saved]
            if unknown_selected:
                parser.error(
                    f"profile(s) not in {args.check}: {', '.join(unknown_selected)}"
                )
            names = list(args.profiles)
        else:
            names = list(saved.keys())
        require_measurement_paths(arcane, xbox_assets, package, names)
        return check_baseline(
            Path(args.check),
            arcane,
            xbox_assets,
            package,
            args.samples,
            args.warmups,
            selected=names,
        )
    names = list(args.profiles) if args.profiles else list(DEFAULT_PROFILES)
    require_measurement_paths(arcane, xbox_assets, package, names)

    measured = measure_profiles(
        arcane, xbox_assets, package, names, args.samples, args.warmups
    )
    document = {
        "schema": 1,
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "host": {
            "machine": platform.machine(),
            "platform": platform.platform(),
        },
        "package": str(package),
        "method": (
            "release arcane/xbox-assets under /usr/bin/time -l; maximum resident set size, "
            "peak memory footprint, swaps and I/O counters from macOS time; system swap usage "
            "sampled from sysctl vm.swapusage before, during and after each run; "
            "instructions_per_second from the astrix line; render JSON from profile frames; "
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
