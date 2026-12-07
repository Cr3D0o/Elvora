# Elvora 0.9.0-rc.10 — Rank 4 selected host-pipeline prebuild

This development prerelease adds an explicit, opt-in host-pipeline prebuild. It is separate
from the driver-cache warm and never runs on Play.

## What it does

- Reads the exact recorded pipeline manifest for the title, cache identity and performance side.
- Passes only that selection to VIctory's real `translate --cache --pipeline-selection` path.
- Requires one regular shader archive (GTA VI: `Game/shaders.rpf`), rejects directories,
  symlinked dump folders/archives, empty files and anything above 1 GiB, and caps the process
  tree at 4,096 MB.
- Rejects a manifest with an unknown schema version or a truncated first-pass key list rather
  than silently prebuilding an incomplete selection.
- Uses two workers normally, one after a memory-pressure warning, and stops at critical
  pressure. The runtime loads one shader archive, not the full catalogue.
- Backs up `host-pipelines.bin`, `prebuilt-pipelines.txt`, `early-pipelines.txt` and any
  pending `host-pipelines.next`, with SHA-256 verification, before starting. The
  content-addressed `cache/shaders` and `cache/shader-containers` entries are derived data,
  written write-then-rename, and a valid entry is reused rather than rewritten; limiting the
  verified backup to the host-library/selection files is explicit.
- Settles a pre-existing pending library before measuring or launching it, so a prior run
  cannot change `libraryBefore` mid-flight. Promotes the runtime's checksum-verified
  `host-pipelines.next` after a successful run; a failed or cancelled run leaves it out of the
  next launch.
- Reports selected, matched, unmatched, already-prebuilt, loaded, newly-built, refused and
  successful-key counts, plus `successful_key_list` containing the exact selected keys present
  in the library. The list is intersected with this exact manifest, so unrelated pipelines in an
  older host library are not attributed to this run. A refused compute pipeline is shown as
  PARTIAL success in the launcher, not as a failed run.
- Success requires every matched key to be present in the library; a short index with zero
  refusals is still PARTIAL, not a success.

## GTA VI measurement

The real recorded manifest had **962 selected keys**: **849 matched** the verified pack,
**113 were title-only/unmatched**, and **2 matched compute shaders could not translate**.
The run reported **847 successful keys** (762 loaded, 85 newly built, 0 unknown), **2 refused**.
The host library grew from 56,360 to 62,820 bytes after activation; `prebuilt-pipelines.txt`
is 28,015 bytes.

The prebuild took 36 s on the first live attempt, with peak RSS 703 MB and peak footprint
1,306 MB. It ran with one worker because macOS reported warning-level pressure. A 5-key
disposable run matched 5/5 and wrote a 500-byte library; repeating it reused all 5 without
rebuilding. A later prepared launch wrote a 69,432-byte pending library; the rc.8 verification
settled and promoted it from a verified backup, then reused all 847 keys (8.2 s, peak RSS
1,030 MB, peak footprint 1,126 MB) with the same 2 refusals.

### Cold host library vs prepared (driver cache held warm)

Same title, profile, driver cache and 60-second launch length; menu/loading frames only:

| | Cold host library | Prepared host library |
|---|---:|---:|
| Time to first frame | 11.12 s | 11.56 s |
| Frame p50 | 33.3 ms | 33.3 ms |
| Frame p95 / max | 66.0 ms | 61.2 ms |
| Measurable frames | 9 | 9 |
| Peak RSS | 921 MB | 1,010 MB |
| Peak footprint | 5,417 MB | 4,440 MB |
| Highest pressure level | 4 | 2 |
| Peak system swap | 3,507 MB | 3,624 MB |

The prepared launch did **not** improve time-to-first-frame; it was 0.44 s slower in this
single pair, which is within the noise of these menu runs. The lower peak footprint and
pressure are observations, not a proven gameplay improvement. No gameplay FPS claim is made.

## Changes since rc.9

- Extracted pending-library settlement into a tested helper; a damaged pending library is
  rejected before it can become active, and a verified one is promoted only from the backup.
- Corrected the genuine-failure message to “could not complete” and refreshed the library-size
  wording.

## Changes since rc.8

- Added a scoped `successful_key_list` and made `succeeded` require every matched key to be
  present; a short index without refusals is partial, not successful.
- The launcher now derives partial display from the same result state and says a post-start
  failure could not complete rather than did not start.

## Changes since rc.7

- Reject truncated/unknown-schema manifests and symlinked dump folders before launch.
- Include `early-pipelines.txt` in the verified backup; settle an existing pending library
  before `libraryBefore`.
- Scope `successfulKeys` to the selected manifest and show a partial result as partial rather
  than failed in the launcher.

## Verification limits

- The applicable Swift suite (core, CLI and Vision) passed: 1,604 core tests (20 skipped),
  19 CLI tests and 11 Vision tests. One unrelated SharePlay Opus latency test (a 60 ms buffer
  threshold) failed consistently at 80-110 ms; no Rank 4 file touches SharePlay.
- Launcher Rust Clippy passed. The vendored runtime's Windows Clippy still fails on pre-existing
  `victory-gpu` dead-code/unsafe-documentation diagnostics; those are not Rank 4 changes.
- The launcher UI prebuild button was not clicked through; the same Swift runner was exercised
  through the real `elvora-cli` against the actual GTA VI cache and pack.

## Limitations

- Two matched compute pipelines are refused by the translator; they remain outside the
  library and are reported, not hidden.
- The host library is small because GTA VI's recorded selection is small relative to the full
  pack: 56,360 bytes before the first run, 62,820 bytes after it, and 69,432 bytes after a
  prepared launch's pending library was settled. The runtime's own pipeline library still made
  85 pipelines during the first live run and reused 762.
- Cold/warm frame data came from menu/loading, not a repeatable gameplay route.
- The release app drives the user's external VIctory checkout; the measured runtime was the
  external checkout, while the vendored runtime carries the new pack-root path and tests.
