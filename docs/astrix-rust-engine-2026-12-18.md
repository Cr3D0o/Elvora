# ASTRIX Vision Rust engine — 2026-12-18

## Result

The only in-repository frame-generation engine that was not Rust, ASTRIX Vision, is now a
native Rust crate: `elvora-launcher/rust/engine/crates/elvora-astrix`. The old Swift/Metal
implementation (`Sources/AstrixVision/VisionMetal.swift` and `VisionShaders.swift`) is removed.
The Rust engine is the only ASTRIX implementation and therefore the default whenever ASTRIX
Vision is enabled.

The Swift `AstrixVision` target is now a thin host:

- `VisionCapture.swift` uses ScreenCaptureKit to capture a real game window and calls the Rust
  engine for luma sampling and scene/duplicate flags.
- `VisionRust.swift` imports the C ABI from `Sources/CAstrix/include/astrix.h`, creates the Rust
  pipeline, passes `CVPixelBuffer` frames, and wraps returned textures as `VisionPresentedFrame`.
- `VisionPreview.swift` and `AstrixVisionController.swift` keep the preview window, controls,
  capture lifecycle and measured UI counters.
- `AstrixVisionProbe` and the existing `AstrixVisionTests` exercise the same Rust engine path.

## Rust ownership

`elvora-astrix` owns:

- all Metal Shading Language source (`vision_flow`, `vision_interpolate`,
  `vision_present_vertex`, `vision_present_fragment`);
- the real Metal compute pipeline (`MTLDevice`, `MTLCommandQueue`, `CVMetalTextureCache`,
  `MTLComputePipelineState`), optical-flow block search and midpoint interpolation encoding;
- the bounded BGRA texture pool and flow textures, reference leases and slot reuse;
- the single-in-flight frame bound, duplicate/scene-cut handling, dropped-frame accounting and
  measured GPU timestamps;
- the 32x18 BT.709 luma sampler and cut/duplicate thresholds.

The engine is built as a static library and linked into `Elvora.app`; no Swift fallback or
second frame-generation implementation exists. `scripts/build-rust.sh` builds it with the other
Rust programs, and `scripts/bundle.sh` refuses to package without `libelvora_astrix.a`.

## API boundary

`Sources/CAstrix/include/astrix.h` declares the stable C ABI:

- `astrix_pipeline_create` / `destroy` / `process` / `set_generation_enabled` / `stop` / `sample`;
- `astrix_lease_release` for presenter-held pool leases;
- `astrix_shader_source`, `astrix_scene_flags` and `astrix_luma_sample` for the host and tests.

Callbacks run without holding Rust engine locks. Destruction stops the worker, waits up to two
seconds for an in-flight command buffer, deactivates the callback gate and waits for any active
callback before the Swift callback context is released.

## Defaults and limits

ASTRIX Vision remains opt-in and off by default (`VisionSettings.enabled = false`) because it
requires Screen Recording permission. Interpolation generation remains enabled by default when
ASTRIX is on. The preview shader source comes from Rust, so the Swift preview cannot drift from
the engine's kernels.

This change does not replace the launcher UI or the external PlayStation toolkit and Xbox
VIctory runtime paths. Those external engine binaries are not source in this repository and have
no complete native Rust replacement; ARCANE's native Xbox start remains diagnostic-only.

## Verification

- `cargo test --manifest-path rust/Cargo.toml -p elvora-astrix`: 13 passed.
- `cargo clippy --manifest-path rust/Cargo.toml -p elvora-astrix --all-targets -- -D warnings`:
  passed.
- `cargo fmt --manifest-path rust/Cargo.toml --all -- --check`: passed.
- `swift build --product AstrixVisionProbe`: built and linked the Rust static library.
- `swift test --filter AstrixVisionTests`: 12 passed, including the real Metal generated-frame,
  stop-during-process and capture-lifecycle checks.
