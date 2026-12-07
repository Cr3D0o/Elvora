# Elvora 0.9.0-rc.17 — Game-runtime mouse input

This development prerelease continues the 0.9 series. It is not a stable release and does not
replace stable `v0.8.3`. It supersedes `v0.9.0-rc.16` with the game-runtime mouse work. The older
prerelease and stable release remain available.

**This archive does not contain the VIctory or Wine runtime.** The mouse support is in the
vendored runtime source and is not shipped inside `Elvora.app`. A normal external-first launch
will not use it until `~/Documents/VIctory-macOS` is updated through its normal runtime update
path, or an owned-runtime selection is added. To test the owned build now, launch with
`VICTORY_ROOT=elvora-launcher/third_party/victory-macos`.

## Mouse input for Xbox titles

- Adds a GameInput v0 mouse device to the vendored VIctory runtime: the documented 40-byte
  `GameInputMouseState` layout, buttons, cumulative X/Y position, wheel deltas and
  `GetMouseState`.
- Registers the title and stand-in windows for Windows Raw Input and forwards `WM_INPUT`, so
  camera movement keeps working when the cursor is clamped at a screen edge.
- Keeps capture scoped to the foreground process, resets stale deltas across focus changes,
  rejects messages from an old raw target, and falls back to cursor deltas when raw registration
  is unavailable.
- When no XInput controller is connected, mouse movement drives the stand-in pad's right stick,
  the left button drives the right trigger (fire), and the right button drives the left trigger
  (aim). The fallback is disabled whenever a controller is connected; middle/extra buttons and
  the wheel remain direct GameInput mouse data.
- `VICTORY_MOUSE=0` disables all mouse input, `VICTORY_MOUSE_LOOK=0` disables only the camera
  fallback, and `VICTORY_MOUSE_SENSITIVITY=<value>` changes the pixels-per-poll conversion
  (default `0.02`, clamped to `0.0001`–`1.0`).
- The keyboard mapping was already present in the runtime; this release adds the mouse path rather
  than a new keyboard capability. World-frame input replays continue to suppress live gameplay
  input.

## Launcher integration

- Adds a `VXPlay` regression test covering `VICTORY_ROOT` selection through `plan`, `readiness` and
  `preparePlay`.
- Documents that the mouse input is part of the vendored runtime until the external checkout is
  updated. The normal external-first launch still prefers `~/Documents/VIctory-macOS`; use
  `VICTORY_ROOT=elvora-launcher/third_party/victory-macos` to exercise the owned build.

## Verification

- Swift `ElvoraCoreTests.VXPlayTests`: **57 tests, zero failures**.
- Owned-runtime manifest verification test: passed against the rebuilt vendored runtime.
- Vendored runtime: **154 HLE tests passed, 1 ignored**, zero failures.
- Windows `x86_64-pc-windows-gnullvm` `cargo check -p victory`: passed.
- Cross-target Clippy for `victory-hle --lib --no-deps`: passed.
- `scripts/build-victory.sh` rebuilt the runtime and refreshed its verified build record.
- `rustfmt --check` and `git diff --check`: passed.

The full Rust workspace policy test was not used as this release's gate because it has
pre-existing xtask policy failures unrelated to this diff.

## Limits

- No physical mouse or real GTA VI session was available, so mouse look, fire/aim, wheel, focus
  transitions and controller reconnection are compile- and unit-verified rather than
  gameplay-verified.
- The packaged app remains ad-hoc signed, not Developer ID signed or notarized; macOS may ask you
  to right-click `Elvora.app` and choose Open on first launch.
- The external `~/Documents/VIctory-macOS` checkout was not modified. Normal external-first
  launches do not use the new mouse implementation until that checkout receives the same source
  update through its normal update path, or an explicit owned-runtime selection is added.
