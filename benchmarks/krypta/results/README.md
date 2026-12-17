# Preserved baseline results

`2026-12-08-baseline.json`, `2026-12-07-rpf9-extraction.json`,
`2026-12-07-rpf9-extraction-recheck.json`, `2026-12-08-writer-recheck.json` and
`2026-12-10-bounded-pipeline.json` are records of measurements actually observed on the machine
described in [`../README.md`](../README.md). They are not universal benchmarks and are not
unqualified KRYPTA-vs-Toolkit speedup claims.

## Provenance

- Date: 2026-12-08 for the baseline snapshot; 2026-12-07 for the RPF9 extraction record.
- Machine: `Mac15,3`, Apple M3, 8 GiB, macOS 27.2.1 build 26B131, arm64.
- Existing Toolkit: installed `0.2.42-arm-nightly.20261123.1-d035bffef36c` (external to this
  repository; source unavailable).
- Xbox tools: release binaries built from this repository's Rust workspace
  (`xbox-scan`, `xbox-extract`).
- PS5 inputs were unwrapped with `elvora-backend unwrap-self`, matching the launcher's input
  shape, before the installed relinker was invoked.
- Inputs were opened read-only. Temporary outputs were written under `/tmp`; no game file was
  modified. The dataset files are not in the repository.
- The `data.rpf`, executable and eboot hashes in the JSON were computed in this session. The PvZ
  unwrapped-source and output hashes were also computed in this session.

## What the numbers mean

- Wall/user/sys and maximum RSS come from `/usr/bin/time -l`.
- The Xbox scan cold row was the first scan in the sequence; the warm row was the next run.
  This is a page-cache observation, not a controlled cold-storage test.
- The original baseline extraction was run once; its manifest SHA-256 was an output fingerprint,
  not proof of a second-run match. The later RPF9 extraction record adds three paired runs, each
  with an exact tree/manifest match against `xbox-extract`, but is still a same-logic port rather
  than an independent oracle.
- The PvZ relink was run twice with the full module set. Both runs produced the same 10 relative
  paths and identical SHA-256 values for every file.
- The GTA V relink was run with `--skip-sce-module` to reach the real instruction failure, and
  separately without the flag to record the missing-module early failure.
- No disk-I/O counter was available: `/usr/bin/time -l` reported zero block input/output
  operations. Wall time still includes page-cache effects, but bytes read/written were not
  independently measured.
- KRYPTA's scan increment was measured after the original baseline with 21 randomized warm runs: the latest direct-timing batch measured 13.94 ms median with 8 jobs versus 15.43 ms for `xbox-scan` on the PvZ folder (1.11×), and 15.03 ms versus 14.24 ms on GTA VI `Game` (0.95×). Earlier 21-run batches measured 0.99–1.07× and 0.98–1.07×, so the difference is not stable. Per-run samples, medians and RSS samples are preserved in [`2026-12-08-scan-medians.json`](2026-12-08-scan-medians.json).
- These extraction records predate the consolidation of both front ends onto one shared
  `xbox-detect` implementation and parser. They remain historical same-logic parity checks, still
  output comparisons rather than independent semantic oracles.
- The RPF9 extraction record in [`2026-12-07-rpf9-extraction.json`](2026-12-07-rpf9-extraction.json)
  is a same-logic parity check: 21,918 decoded files and a byte-identical manifest, plus three
  paired timings (17.76/17.95 s, 10.31/13.96 s and 10.30/10.38 s). CPU times differed by less
  than half a second and the direction of the wall/RSS differences changed between pairs. No
  speedup or lower-memory claim is made.
- The extraction-only recheck in
  [`2026-12-07-rpf9-extraction-recheck.json`](2026-12-07-rpf9-extraction-recheck.json) records four
  sequential `--extract` pairs made without invoking the external Toolkit. Every pair matched the
  preserved fingerprint (21,918 files, 303,430,691 bytes, 1,250,608-byte manifest, SHA-256
  `165d57…7338`). Medians were 11.23 s / 355,893,248 B for the existing extractor and 10.04 s /
  334,356,480 B for KRYPTA. KRYPTA was faster in all four pairs, but RSS crossed over in one and
  this remains a one-machine observation, not a stable speed or memory claim.
- After the one-pass extraction change, eight `--extract` paired runs ranged from 8.51 to
  10.17 s for the existing extractor and 4.92 to 6.52 s for KRYPTA; medians were 9.41/5.19 s.
  The median pair is 1.81×, and the median against the earlier 9.45 s KRYPTA baseline is 1.82×.
  Two later under-load pairs measured about 1.6×, so the observed band is 1.6–1.8×. The eight
  pairs span the final optimization rounds (later audit fixes touched only error/lifecycle and
  malformed-XML paths), not one frozen binary. The run-to-run spread and peak-RSS crossover mean
  this is not a stable 2× or memory claim.
- The writer-lifecycle recheck in
  [`2026-12-08-writer-recheck.json`](2026-12-08-writer-recheck.json) records four sequential
  extraction-only pairs after replacing the six eager per-directory writers with one lazily
  started writer. Every pair matched the preserved fingerprint. Medians were 7.255 s /
  452,362,240 B for the existing extractor and 3.275 s / 550,125,568 B for KRYPTA. KRYPTA was
  faster in all four pairs, but its peak RSS was higher in three; the 2.22× median is a
  current-build observation, not an isolated writer-speedup claim.
- The bounded-queue recheck in
  [`2026-12-10-bounded-pipeline.json`](2026-12-10-bounded-pipeline.json) records four sequential
  extraction-only pairs after the one-pass producer queue was bounded to 16 resources and the
  writer queue to 4. The pairs alternate which extractor runs first. Every pair matched the
  preserved fingerprint. Medians were 7.34 s / 445,890,560 B for the existing extractor and
  3.65 s / 232,882,176 B for KRYPTA (2.01× faster, 1.91× lower median peak RSS); pair speedups
  ranged from 1.72× to 2.11×. This is one archive, one machine and four runs, not a universal
  claim.
- [`2026-12-08-baseline.json`](2026-12-08-baseline.json) is preserved as the original snapshot;
  its note that KRYPTA extraction was not yet measured is superseded by the extraction record.

## Reproducing

The main harness is [`../run-baseline.sh`](../run-baseline.sh). Light mode re-runs the scans;
extract mode performs extraction with both tools, asserts the preserved fingerprint and does not
use the Toolkit; full mode adds both PS5 relink cases. Full mode is opt-in because it writes
several hundred MiB and takes longer.
The 21-run scan medians are reproduced by [`../scan-medians.py`](../scan-medians.py).

```sh
benchmarks/krypta/run-baseline.sh --light
benchmarks/krypta/run-baseline.sh --extract --json --out /tmp/krypta-extract.json
python3 benchmarks/krypta/recheck.py --pairs 4 --out /tmp/krypta-recheck.json
benchmarks/krypta/run-baseline.sh --full --json --out /tmp/krypta-result.json
```

A single harness extraction run uses `xbox-first`; `recheck.py` alternates the order and is the
procedure behind the preserved bounded-pipeline record.

Set `DATASET_ROOT`, `TOOLKIT`, `XBOX_SCAN`, `XBOX_EXTRACT`, `ELVORA_BACKEND` or `KRYPTA` when
the defaults do not match the machine. The script fails on missing inputs, never uses `sudo`,
and writes its temporary outputs under `mktemp -d`.

## Limits of this record

This is a one-machine observation. It cannot establish universal throughput, a 2× improvement,
or correctness beyond the checks described in the main README. It specifically does not claim:

- a native KRYPTA relinker or conversion speedup;
- support for PS5 package containers that are absent from the workspace;
- successful GTA V conversion;
- GUI, gameplay, frame-rate or resource-consumption results.
