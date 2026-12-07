# Elvora 0.9.0-rc.16 — Rank 7 runtime maintenance and cache guardrails

This development prerelease continues the 0.9 series. It is not a stable release and does not
replace stable `v0.8.3`. It supersedes `v0.9.0-rc.15` with the Rank 7 reliability work. The older
prerelease and stable release remain available.

## Reliability, not a new optimisation claim

- Scopes the runtime warm ledger to the translator and the launcher's actual driver identity
  (`VICTORY_DRIVER_ID`). `warm-bad.txt` lines now carry the runtime fingerprint; legacy and foreign
  lines remain evidence but never decide what the current run skips.
- Makes `--again` retry current bad keys, compacts both ledgers atomically, deduplicates done
  records, and treats an unreadable ledger as an error rather than an empty one. The runtime also
  refuses an all-unknown `--selection`, a missing shader book, and a worker that reports no host
  pipeline instead of exiting successfully as a no-op.
- Scopes the launcher's post-warm bad count to the selected manifest. A bad key from another
  manifest in the same cache can no longer poison an otherwise complete warm.
- Validates the exact manifest schema, identity, title, mode, build and text selection before warm
  or prebuild. The JSON sidecar is authoritative; a mismatched text sidecar is repaired atomically,
  and corrupt/future JSON is refused.
- Adds an atomic `.guard` flock to the shared heavy-job lock and names the spawned child PID after
  launch, so a launcher crash cannot make a live warm or Play lock look stale. Warm, prebuild and
  Play still share one lock.
- Enforces the advertised `--timeout` on the whole warm/prebuild process tree and returns exit 7
  with a `TIMEOUT` envelope and the partial result. A timed-out prebuild leaves the live host
  library unchanged and never promotes pending work.
- Adds verified-backup and seal checks before `host-pipelines.next` becomes active, validates one
  regular non-symlink `shaders.rpf` inside the original dump, and caps it at 1 GiB.
- Rejects corrupt or future `vx-warm.json` and `vx-prebuild.json` evidence instead of silently
  starting a new empty history.
- Requires the Rank 7 runtime capability markers (`warm-ledger v2`, `prebuild-ledger v2`). An older
  external VIctory checkout is refused for warm/prebuild with an update message instead of being
  allowed to report legacy bad records or a missing-shader no-op as a successful warm. Play is
  unchanged.
- A warm that makes entries but records no current done entries, or a no-op warm with no done
  entries, fails closed rather than producing a prepared-looking result.
- Allows a valid truncated first-pass manifest to warm (its keys are already at the 2,000-key cap);
  prebuild still refuses a truncated selection.
- A failed runtime launch now returns a normal failed result instead of reading
  `terminationStatus` on an unlaunched task and aborting the launcher.
- The launch-failure path is covered by a real `VXPrepareRunner` test with a missing script; it
  asserts a failed, incomplete result and no retained lock.
- Bounds the warm ledgers, prebuild sidecars and backup source files before reading or copying
  them; an oversized app-owned file is an error, never an empty history.
- Keeps the existing Rank 1–6 limits: two warm/prebuild workers, one after a pressure event, a
  4,096 MB budget on 8 GB, a 2,000-key first pass, no automatic cache deletion and no game/asset
  modification.

## Real checks

- A full warm of a 769-key manifest at the vendored identity made 769 keys with 0 pressure events;
  `--again` retried the two genuine no-host-pipeline keys without duplicating done entries; a
  repeated identical warm returned `made:0`, `current_fingerprint_bad:0`, `succeeded:true` in
  5.9 s with 164 MB peak RSS.
- A concurrent second warm was refused by the shared lock. A two-second warm timeout exited 7 with
  a clear `TIMEOUT` error. A two-second prebuild timeout kept `host-pipelines.bin` unchanged at 424
  bytes and left a verified backup with no pending library.
- A direct Wine warm on a temporary fixture printed `warm-ledger v2` and made a key; the
  end-to-end launcher tests accept that marked summary and reject the same summary without it.
- A 60 s menu recording after the change reported p50 33.3 ms, p95/p99/max 33.3 ms, 8.1 ms median
  GPU time, 11 draws, 8.79 s time-to-first-frame, 843 MB peak RSS and one pressure event. This is a
  separate bounded menu run, not an interleaved A/B; no frame-time improvement is claimed.

## Verification

- Full Swift suite: **1,662 core tests (21 skipped)**, **248 app tests (8 skipped)**, **19 CLI
  tests**, **11 Vision tests**, **5 SharePlay tests (1 skipped)**, **5 Online tests (3 skipped)**
  and **2 MediaServer tests (2 skipped)**, all with zero failures.
- Rust workspace: **620 tests**, zero failures; `cargo clippy --all-targets -- -D warnings`
  passed.
- Vendored runtime: **319 victory-gpu library tests (2 ignored)**, zero failures; the Windows
  `x86_64-pc-windows-gnullvm` `cargo check -p victory` passed. The vendored Clippy report still has
  138 pre-existing library warnings; project Clippy with `-D warnings` is the clean gate.
- The packaged app is built from the final tree, signed ad hoc, launched and quit. The release is
  ad-hoc signed, not Developer ID signed or notarized; macOS may ask you to right-click Elvora.app
  and choose Open on first launch.

## Limits

- Warm/prebuild are exercised through Elvora with `VICTORY_ROOT` pointing at the vendored runtime.
  Elvora normally prefers the user's external `~/Documents/VIctory-macOS` checkout; that external
  tree was not modified and does not report the Rank 7 capability markers. Normal warm/prebuild
  through that checkout is therefore refused with a clear update message, not silently accepted;
  it must be updated through the normal runtime update path before those commands work again.
- The 769-key manifest was adapted from the existing 962-key real recording to the vendored
  identity. The keys and pack are real; the manifest timestamp/identity were fixture metadata.
- Frame percentiles are five-second runtime report-window percentiles, not per-frame capture. The
  menu scene is not a world preload and is not a gameplay result.
- A real memory-pressure-triggered cancellation and a real full-process crash recovery were not
  induced; the timeout, child-tree termination, stale-lock and corrupt/unreadable-store paths were
  tested. Windows-only `warm.rs` tests still cannot run on this Mac.
