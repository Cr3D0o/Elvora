# Elvora 0.9.0-rc.2 — selected pipeline warm

This is a development prerelease for the first Rank 2 pass on the VX path. It does not replace
the stable 0.8.3 release. `0.9.0-rc.2` rebuilds the app after the audit found and fixed an
app-only title-ID bug: the GUI was storing a manifest under the game folder path instead of the
runtime cache's title ID.

## What changed

- A clean GTA VI recording can now save its actual early-pipeline selection as a reproducible,
  fingerprinted manifest. Ordinary Play never leaves the runtime's pipeline book enabled.
- `victory warm --selection <manifest>` warms only the selected keys, in manifest order, with a
  hard 2,000-key and two-worker cap. `--again` is available when a deliberate remake is wanted.
- The app and `elvora performance warm` use the same selection parser, warm policy, integrity
  checks and process lock. A warm result records the exact manifest fingerprint.
- The warm report separates the shared D3DMetal driver cache from the runtime's host pipeline
  library, so a driver-cache change is not presented as host-PSO prebuilding.
- A prepared launch attaches its first-frame time only after a clean exit. Recording and prepared
  launches refuse an armed CPU-ceiling probe, are locked against a concurrent Play/warm, and
  cancel through the runtime's quit file.
- The pipeline-history migration from the Wine prefix into the identity cache is merge-only; the
  source history is left untouched.
- A forced stop is excluded from clean-run evidence in both the app and CLI; a warm cancellation
  that cannot reap a descendant keeps the lock named to that survivor.

## Real GTA VI evidence on the 8 GB M3

- Recorded manifest: `40f263a250c107ce5433bed3899215b058b9ebff0f22146bd7d870e3ca2f9709`
- Selection: 962 requested, 771 known, 191 skipped by the runtime
- Second warm: 771 made, 0 bad, 2 refused (no host pipeline), 141 s, 2 workers
- Driver cache: 520,450,048 → 675,393,536 bytes (+154,943,488)
- Host pipeline library: unchanged during the warm (8,936 bytes); `hostPipelineBuilt=false`
- Prepared launch first frames: 9.18 s, 8.70 s, 11.18 s (mean 9.69 s)
- The pre-warm clean recording launch was 11.31 s

The last comparison is **not** a controlled cold-driver baseline. The 11.31 s run had
`VICTORY_PIPELINE_BOOK=1`, and the warmed runs share the same driver cache. The measurements show
that the workflow runs and that selected pipelines are present, not a proven speedup; three
prepared launches also varied from 8.70 s to 11.18 s.

## Limits in this pass

- The complete record → warm → prepared-launch workflow was exercised through `elvora-cli` and
  the real VX runtime. The packaged app was launched and its embedded CLI checked, but the GUI
  record/warm buttons were not clicked through in this pass.
- The external `~/Documents/VIctory-macOS` checkout used for the run must contain the
  `--selection` runtime support. The vendored `third_party/victory-macos` tree carries the source
  change; an existing external checkout needs the equivalent update.
- Only the selected 962-key first pass was warmed. The full catalogue, host-pipeline prebuilding,
  `translate --cache --pipeline-selection`, Rank 3 and Rank 4 were not started.
- No game executable, game asset or existing cache directory was rewritten. The shared driver
  cache grew through normal warming; it was not cleared or quarantined.
