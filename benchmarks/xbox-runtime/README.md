# ARCANE Xbox runtime memory, startup, loading and rendering benchmarks

This directory preserves reproducible measurements for the ARCANE runtime work: read-only title
loading, host mapping, 50,000,000-instruction `xbox-start`, offscreen Metal rendering profiles and
a read-only RPF asset-loading profile. It is a one-machine record, not a universal performance
claim. No game data is stored in this repository.

## Machine and method

| Item | Value |
| --- | --- |
| Mac | `Mac15,3`, Apple M3, 8 GiB unified memory |
| OS | macOS 27.2.1, build 26B131, arm64 |
| Rust | `rustc 1.100.1` |
| Date | 2026-12-20 |
| Package | `/Volumes/T7 Shield/PS5/GTA6` (read-only) |

`measure.py` runs release binaries under `/usr/bin/time -l`. It reads:
- `maximum resident set size`, `peak memory footprint`, `swaps`, `page reclaims`, `page faults`
  and block input/output operations from macOS `time`;
- `instructions`, `execute_ms`, `instructions_per_second`, and optional `probe_ms`/`metal_ms`
  startup phases from the `astrix:` line;
- macOS system swap usage from `sysctl -n vm.swapusage` before and after each run, with a
  lightweight polling thread (50 ms interval) recording the peak used swap and the before/after
  delta;
- the JSON report from `arcane profile frames --json` (separate `cpu`, `gpu`, `frame_time`, `fps`
  and `cache` objects);
- the resource header and `stats:` key/value line from `xbox-assets`.

Each profile uses one warm-up run and three recorded samples by default. The package is only
opened read-only. These are synthetic or read-only measurements, not presented game FPS.

## Saved records

### 50M-instruction startup benchmark

[`results/2026-12-20-startup-50m.json`](results/2026-12-20-startup-50m.json) saves three samples of:

```sh
elvora-launcher/rust/target/release/arcane xbox-start "/Volumes/T7 Shield/PS5/GTA6" --execute 50000000
```

| Metric | Median | Maximum / minimum |
| --- | ---: | ---: |
| Max RSS | 232,144,896 B (232.14 MB) | 232,275,968 B (232.28 MB) |
| Peak footprint | 222,462,960 B (222.46 MB) | 222,610,440 B (222.61 MB) |
| Execute time | 5,412 ms | — |
| Throughput | 9,067,372 instructions/s | 9,018,737 instructions/s minimum |
| Instructions | 50,000,000 | — |

All samples executed exactly 50,000,000 instructions.

### Read-only load memory

[`results/2026-12-20-read-only-load.json`](results/2026-12-20-read-only-load.json) saves the
memory-only profiles:

| Profile | Command | Max RSS (median) | Peak footprint (median) |
| --- | --- | ---: | ---: |
| `arcane-xbox` | `arcane xbox <package>` (inspect; does not map) | 7,995,392 B | 2,490,824 B |
| `xbox-load` | `arcane xbox-load <package>` | 135,233,536 B | 128,352,856 B |
| `xbox-map` | `arcane xbox-map <package>` | 193,806,336 B | 188,334,680 B |

The mapper loads 120,179,340 section bytes and zero-fills 64,787,864 bytes. Before section
streaming, `xbox-map` used about 312.85 MB RSS; streaming removes the clean mapped-file pages from
RSS. The 1 MiB reusable buffer raises its peak footprint by about 1 MiB.

### Startup, loading and rendering profiles

[`results/2026-12-20-performance-optimisation.json`](results/2026-12-20-performance-optimisation.json)
saves one warm-up and three samples of all seven profiles. Medians:

| Profile | Max RSS (median) | Peak footprint (median) | Time / throughput | Swap delta |
| --- | ---: | ---: | --- | ---: |
| `arcane-xbox` | 8,011,776 B | 2,474,440 B | 0.04 s real | 0 MB |
| `xbox-load` | 135,233,536 B | 128,238,168 B | load 80 ms | 0 MB |
| `xbox-map` | 193,953,792 B | 188,400,192 B | 0.05 s real | 0 MB |
| `xbox-start-50m` | 232,423,424 B | 222,544,832 B | 50M instructions in 5,502 ms; 8,807,649 instructions/s | 0 MB |
| `asset-load` | 4,751,360 B | 3,965,336 B | 32 assets, 512 requests coalesced to 480; 0.03 s real | 0 MB |
| `profile-frames` | 18,890,752 B | 65,094,280 B | mean frame 0.380 ms (2,629.808 synthetic FPS) | 0 MB |
| `profile-frames-noreadback` | 18,432,000 B | 64,897,672 B | mean frame 0.346 ms (2,889.263 synthetic FPS) | 0 MB |

`xbox-start-50m` separates 99 ms load, 42 ms asset probe and 35 ms Metal setup from the
interpreter loop; `total_ms` (5,676 ms) includes all phases and `instructions_per_second` uses
that total. `profile-frames` separates 8.3 µs submit, 345.3 µs completion wait, 29.0 µs CPU
readback and 74.3 µs GPU execution per frame; `profile-frames-noreadback` records 8.8 µs submit,
337.2 µs wait, no readback and 73.3 µs GPU execution. No measured profile used swap beyond the
system baseline (478.69 MB present before the run).

| Profile | What it measures | Command arguments |
| --- | --- | --- |
| `xbox-start-50m` | Startup phases and interpreter throughput | `xbox-start <package> --execute 50000000` |
| `xbox-load` | Read-only load timing | `xbox-load <package>` |
| `xbox-map` | Read-only mapping memory | `xbox-map <package>` |
| `asset-load` | RPF9 index and asynchronous asset loading (read-only, first 8 MiB of `data.rpf` in `Game/`, assets 0–31 each requested 16 times, 8 MiB cache) | `xbox-assets <archive> --limit 8388608 --asset 0 ... --asset 31 --repeat 16 --cache-bytes 8MiB --workers 4` |
| `profile-frames` | Offscreen Metal triangle loop with CPU submit/wait/readback and GPU command-buffer execution time | `arcane profile frames --frames 300 --width 256 --height 256 --json` |
| `profile-frames-noreadback` | Same render loop without CPU pixel readback | same as above plus `--no-readback` |

`profile-frames*` JSON reports `cpu.submit_ns_per_frame`, `cpu.wait_ns_per_frame`,
`cpu.readback_ns_per_frame`, `cpu.process_rss_mb`; `gpu.timestamps_available`,
`gpu.execution_time_ns`, `gpu.gpu_timed_frames` and `gpu.unavailable_reason`; and
`cache.readback_allocations`, `cache.readback_reuses`, `cache.render_pass_allocations`,
`cache.target_allocations`, `cache.buffer_allocations`, `cache.queue_allocations`. The summary
records the median of each. Sample-level fields also include `/usr/bin/time -l` counters and swap
usage before/peak/after each run. GPU time comes from Metal command-buffer timestamps; it stays
`null` with a reason if Metal does not provide valid timestamps.

The `asset-load` profile records the carved resource count, prefetched job count and the parseable
`stats:` counters (`workers`, `loaded`, `bytes_inflated`, `cache_hits`, `cache_misses`,
`coalesced`, `evictions`, `bypasses`, `cached_assets`, `cached_bytes`), plus medians for those
counters. `xbox-assets` must be built first:

```sh
cd elvora-launcher/rust
cargo build --release -p arcane
cargo build --release -p xbox-detect --bin xbox-assets
```

## Regression limits

The saved records contain absolute limits for this machine. They sit between the improved results
and the earlier pre-streaming or pre-lazy baselines, so a return of a full-file copy or a large
throughput loss fails instead of passing silently. The four original limits are unchanged so the
existing saved JSON files stay valid.

| Profile | Max RSS limit | Peak footprint limit | Throughput floor |
| --- | ---: | ---: | ---: |
| `arcane-xbox` | 32,000,000 B | 16,000,000 B | — |
| `xbox-load` | 170,000,000 B | 160,000,000 B | — |
| `xbox-map` | 240,000,000 B | 205,000,000 B | — |
| `xbox-start-50m` | 285,000,000 B | 270,000,000 B | 8,000,000 instructions/s (median) |
| `profile-frames` | 400,000,000 B | 300,000,000 B | mean frame ≤ 50 ms (median) |
| `profile-frames-noreadback` | 400,000,000 B | 300,000,000 B | mean frame ≤ 50 ms (median) |
| `asset-load` | 160,000,000 B | 120,000,000 B | ≥ 32 loaded assets, real time ≤ 30 s (median) |

Check the saved records against a fresh release build:

```sh
cd elvora-launcher/rust && cargo build --release -p arcane && cd ../..
python3 benchmarks/xbox-runtime/measure.py --check benchmarks/xbox-runtime/results/2026-12-20-read-only-load.json
python3 benchmarks/xbox-runtime/measure.py --check benchmarks/xbox-runtime/results/2026-12-20-startup-50m.json
python3 benchmarks/xbox-runtime/measure.py --check benchmarks/xbox-runtime/results/2026-12-20-performance-optimisation.json
```

`--check` validates only the limit keys stored in the saved record. This keeps older records valid
while new records also enforce latency, loaded-asset and wall-time limits. Render profiles also
fail if readback, allocation/reuse or GPU-timestamp coverage invariants regress. Add `--profiles`
to check only selected profiles from the saved record.

Re-save a profile with:

```sh
python3 benchmarks/xbox-runtime/measure.py --profiles xbox-start-50m \
  --out benchmarks/xbox-runtime/results/2026-12-20-startup-50m.json
python3 benchmarks/xbox-runtime/measure.py --out benchmarks/xbox-runtime/results/2026-12-20-performance-optimisation.json
python3 benchmarks/xbox-runtime/measure.py --profiles profile-frames profile-frames-noreadback \
  --out benchmarks/xbox-runtime/results/2026-12-20-render.json
```

## Automatic process-level regression test

`cargo test -p arcane --test memory_regression` runs on macOS as part of the normal Rust test
suite. It builds a synthetic 32 MiB PE in a temporary folder and runs the built `arcane` binary
under `/usr/bin/time -l`:

- `xbox-load` and `xbox-map` must stay at or below 64 MiB max RSS and 56 MiB peak footprint. The
  current synthetic values are about 42 MiB RSS and 35 MiB footprint; a return of a 32 MiB full
  copy adds enough to fail either limit.
- A synthetic `jmp $` fixture must execute exactly 5,000,000 instructions in three samples with a
  median at or above 6,000,000 instructions/s. The current debug binary runs at about 9 million
  instructions/s. The same runs must stay at or below 64 MiB RSS and 32 MiB footprint, guarding
  lazy startup reservations.

The synthetic test needs no game data. The saved 50M benchmark and the `--check` commands are
stricter and use the retail package; they are the authoritative measurements for this machine.
