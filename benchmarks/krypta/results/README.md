# Preserved baseline results

`2026-12-08-baseline.json` and `2026-12-07-rpf9-extraction.json` are records of measurements
actually observed on the machine described in [`../README.md`](../README.md). They are not
universal benchmarks and are not KRYPTA-vs-Toolkit speedup claims.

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
- The RPF9 extraction record in [`2026-12-07-rpf9-extraction.json`](2026-12-07-rpf9-extraction.json)
  is a same-logic parity check: 21,918 decoded files and a byte-identical manifest, plus three
  paired timings (17.76/17.95 s, 10.31/13.96 s and 10.30/10.38 s). CPU times differed by less
  than half a second and the direction of the wall/RSS differences changed between pairs. No
  speedup or lower-memory claim is made.
- [`2026-12-08-baseline.json`](2026-12-08-baseline.json) is preserved as the original snapshot;
  its note that KRYPTA extraction was not yet measured is superseded by the extraction record.

## Reproducing

The main harness is [`../run-baseline.sh`](../run-baseline.sh). Light mode re-runs the scans;
full mode also performs extraction with both tools (and verifies their trees match) and both
PS5 relink cases. Full mode is opt-in because it writes several hundred MiB and takes longer.
The 21-run scan medians are reproduced by [`../scan-medians.py`](../scan-medians.py).

```sh
benchmarks/krypta/run-baseline.sh --light
benchmarks/krypta/run-baseline.sh --full --json --out /tmp/krypta-result.json
```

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
