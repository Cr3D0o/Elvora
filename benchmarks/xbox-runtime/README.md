# ARCANE Xbox runtime memory and throughput benchmarks

This directory preserves reproducible measurements for the ARCANE Xbox runtime memory work:
read-only title loading, host mapping, and the 50,000,000-instruction `xbox-start` run. It is a
one-machine record, not a universal performance claim. No game data is stored in this repository.

## Machine and method

| Item | Value |
| --- | --- |
| Mac | `Mac15,3`, Apple M3, 8 GiB unified memory |
| OS | macOS 27.2.1, build 26B131, arm64 |
| Rust | `rustc 1.100.1` |
| Date | 2026-12-20 |
| Package | `/Volumes/T7 Shield/PS5/GTA6` (read-only) |

`measure.py` runs the release `arcane` binary under `/usr/bin/time -l`. It reads
`maximum resident set size` and `peak memory footprint` from macOS `time`, and reads
`instructions`, `execute_ms` and `instructions_per_second` from the `astrix:` line. Each profile
uses one warm-up run and three recorded samples. The package is only opened read-only.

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

## Regression limits

The saved records contain absolute limits for this machine. They sit between the improved results
and the earlier pre-streaming or pre-lazy baselines, so a return of a full-file copy or a large
throughput loss fails instead of passing silently.

| Profile | Max RSS limit | Peak footprint limit | Throughput floor |
| --- | ---: | ---: | ---: |
| `arcane-xbox` | 32,000,000 B | 16,000,000 B | — |
| `xbox-load` | 170,000,000 B | 160,000,000 B | — |
| `xbox-map` | 240,000,000 B | 205,000,000 B | — |
| `xbox-start-50m` | 285,000,000 B | 270,000,000 B | 8,000,000 instructions/s (median) |

Check the saved records against a fresh release build:

```sh
cd elvora-launcher/rust && cargo build --release -p arcane && cd ../..
python3 benchmarks/xbox-runtime/measure.py --check benchmarks/xbox-runtime/results/2026-12-20-read-only-load.json
python3 benchmarks/xbox-runtime/measure.py --check benchmarks/xbox-runtime/results/2026-12-20-startup-50m.json
```

Re-save a profile with:

```sh
python3 benchmarks/xbox-runtime/measure.py --profiles xbox-start-50m \
  --out benchmarks/xbox-runtime/results/2026-12-20-startup-50m.json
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
