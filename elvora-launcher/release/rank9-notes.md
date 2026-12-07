# Elvora 0.9.0-rc.18 — Runtime packaging boundary clarification

This development prerelease continues the 0.9 series. It is **not** a stable release and does
not replace stable `v0.8.3`. It supersedes `v0.9.0-rc.17` with the tracked runtime-packaging
clarification; the launcher and runtime behaviour is unchanged from rc.17. The older prerelease
and stable release remain available.

**This archive does not contain the VIctory or Wine runtime.** The game-runtime mouse support is
in the vendored runtime source and is not shipped inside `Elvora.app`. A normal external-first
launch will not use it until `~/Documents/VIctory-macOS` is updated through its normal runtime
update path, or an owned-runtime selection is added. To test the owned build now, launch with
`VICTORY_ROOT=elvora-launcher/third_party/victory-macos`.

## What changed since rc.17

- `177fc2a` adds the same runtime-packaging warning to the tracked rc.17 notes that the published
  rc.17 GitHub body already carried.
- There are **no launcher, runtime or asset changes** in this release. `Elvora.app` is rebuilt
  from the same launcher code as rc.17; the commits after rc.17 only add release documentation
  and harden the release tooling.
- No FPS, frame-time, memory, CPU or GPU improvement is claimed. No new game-runtime or gameplay
  capability is claimed.

## Verification

- Full `swift test` run across every test bundle: **1953 tests executed, 35 skipped, 0 failures**.
  The run was made on `177fc2a`; no later change touches launcher or runtime code. The skipped
  tests are opt-in integration or window tests whose environment was not supplied.
- `scripts/test-release-version.sh`: passed.
- The release is built and signed by `scripts/make-release.sh`; its archive version and bundle
  identifier are checked before publication.
- `SHA256SUMS` and its Ed25519 signature are verified against the key embedded in the launcher.

## Limits

- The packaged app remains **ad-hoc signed**, not Developer ID signed or notarized. macOS may ask
  you to right-click `Elvora.app` in Finder and choose **Open**, then **Open** again.
- No physical mouse or real GTA VI gameplay session was used to verify rc.17's mouse work. Those
  changes remain compile- and unit-verified, and this packaging refresh does not add new
  gameplay evidence.
- The external `~/Documents/VIctory-macOS` checkout is not modified by this release. Normal
  external-first launches do not use the vendored mouse implementation until that checkout
  receives the matching source update, or an explicit owned-runtime launch is used.
- **Install rc.18 manually if you are running rc.17 or earlier.** The updater in rc.18 and
  earlier does not order `-rc.N` tags, so it will not offer a candidate as an update. Download
  `Elvora-macOS.zip` from this release page and replace the app yourself. This packaging refresh
  does not change the updater.
- The app bundle was validated structurally, by version and by code signature; this packaging
  refresh was not launched as a GUI here.
