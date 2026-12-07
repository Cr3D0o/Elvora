# Elvora 0.9.0-rc.7 — Rank 4 selected host-pipeline prebuild

This development prerelease adds an explicit, opt-in host-pipeline prebuild. It is separate
from the driver-cache warm and never runs on Play.

## What it does

- Reads the exact recorded pipeline manifest for the title, cache identity and performance side.
- Passes only that selection to VIctory's real `translate --cache --pipeline-selection` path.
- Requires one regular shader archive (GTA VI: `Game/shaders.rpf`), rejects directories,
  symlinks, empty files and anything above 1 GiB, and caps the process tree at 4,096 MB.
- Uses two workers normally, one after a memory-pressure warning, and stops at critical
  pressure. The runtime loads one shader archive, not the full catalogue.
- Backs up `host-pipelines.bin`, `prebuilt-pipelines.txt` and any pending
  `host-pipelines.next`, with SHA-256 verification, before starting.
- Promotes the runtime's checksum-verified `host-pipelines.next` after a successful run; a
  failed or cancelled run leaves it out of the next launch.
- Reports selected, matched, unmatched, already-prebuilt, loaded, newly-built, refused and
  successful-key counts. The exact successful keys are in `prebuilt-pipelines.txt`.

## GTA VI measurement

The real recorded manifest had **962 selected keys**: **849 matched** the verified pack,
**113 were title-only/unmatched**, and **2 matched compute shaders could not translate**.
The run reported **847 successful keys** (762 loaded, 85 newly built, 0 unknown), **2 refused**.
The host library grew from 56,360 to 62,820 bytes after activation; `prebuilt-pipelines.txt`
is 28,015 bytes.

The prebuild took 36 s on the first live attempt, with peak RSS 703 MB and peak footprint
1,306 MB. It ran with one worker because macOS reported warning-level pressure. A 5-key
disposable run matched 5/5 and wrote a 500-byte library; repeating it reused all 5 without
rebuilding.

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

## Limitations

- Two matched compute pipelines are refused by the translator; they remain outside the
  library and are reported, not hidden.
- The host library is small (about 62 KB) because GTA VI's recorded selection is small relative
  to the full pack. The runtime's own pipeline library still made 85 pipelines during the first
  live run and reused 762.
- Cold/warm frame data came from menu/loading, not a repeatable gameplay route.
- The release app drives the user's external VIctory checkout; the measured runtime was the
  external checkout, while the vendored runtime carries the new pack-root path and tests.
