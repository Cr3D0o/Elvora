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

When sharing rendered frames, save the PNG files in a separate folder under
`~/Downloads` (for example `~/Downloads/Elvora Open Road Renders`), not in the
repository.

## Layout

- `src/sim.rs` — deterministic simulation: city generation, car physics,
  collisions, beacons, particles, camera and the headless autopilot.
- `src/render.rs` — software RGBA renderer and HUD.
- `src/font.rs` — original 5x7 bitmap font.
- `src/png.rs` — dependency-free RGBA8 PNG encoder.
- `src/window.rs` — AppKit window/event loop and non-macOS fallback.
- `src/main.rs` — command-line interface.

## Performance

The software renderer uses clipped span fills, precomputed blend terms, an
aarch64 NEON path with exact integer alpha blending, direct glyph-run painting,
unrolled polygon edge tests, and occluder clipping to skip pixels that a later
opaque layer always covers. The scalar path remains for other targets.

On this Mac, 4000 headless frames at 960x540 (seed 7) took a median 1.14 s with
the optimized release build against 1.95 s for the earlier build, about 42%
faster. Headless frame and simulation checksums matched the earlier build at up
to 10,000 frames across several seeds and viewport sizes. This is a CPU
software-renderer measurement only; it is not a windowed FPS claim.

## Build and test

From `elvora-launcher/rust`:

```sh
cargo test -p elvora-openroad
cargo build --release -p elvora-openroad
```
