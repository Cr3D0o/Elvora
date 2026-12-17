# Elvora: Open Road

An original, self-contained native Rust title built by Elvora. It is Elvora's
built-in showcase instead of the external GTA VI / Americas path. No game files,
third-party engines, image assets or fonts are bundled: the city, bitmap font,
renderer and RGBA PNG writer are all in this crate.

## Play

```sh
elvora-openroad
```

- Drive with **WASD** or the **arrow keys**.
- **Space** is the handbrake; **R** restarts the route; **Esc** or **Cmd-Q** quits.
- Collect all **12 glowing beacons** in the neon city in any order.
- Every city is generated from `--seed <u64>` (default `6`).

The macOS window is a 960x540 AppKit window. The game loop runs on the main
thread through a thin Objective-C shell in `src/window.rs`; the window uses
`CALayer.contents` backed by a Core Graphics image built from the RGBA software
framebuffer. Other platforms fall back to a headless run with a clear message.

## Headless verification

```sh
elvora-openroad --headless 120 --seed 7 --dump /tmp/openroad.png
```

`--headless <frames>` simulates and renders fixed 1/60 s steps with the
deterministic autopilot and prints one JSON line with title, version, frames,
seed, score, collected count, ticks, simulation checksum and frame checksum.
`--dump <path.png>` writes the last rendered frame with the crate's own PNG
encoder. `--frames <n>` closes the window after `n` presented frames, which is
useful for smoke tests. Run `elvora-openroad --help` for all options.

## Layout

- `src/sim.rs` — deterministic simulation: city generation, car physics,
  collisions, beacons, particles, camera and the headless autopilot.
- `src/render.rs` — software RGBA renderer and HUD.
- `src/font.rs` — original 5x7 bitmap font.
- `src/png.rs` — dependency-free RGBA8 PNG encoder.
- `src/window.rs` — AppKit window/event loop and non-macOS fallback.
- `src/main.rs` — command-line interface.

## Build and test

From `elvora-launcher/rust`:

```sh
cargo test -p elvora-openroad
cargo build --release -p elvora-openroad
```
