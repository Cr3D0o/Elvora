//! ASTRIX Vision: the native Rust frame-generation engine.
//!
//! The engine owns the Metal compute shaders, frame analysis, bounded texture pool, optical-flow
//! and midpoint interpolation passes, GPU timing and frame scheduling. A thin Swift host only
//! supplies ScreenCaptureKit frames and presents the returned Metal textures.
#![allow(unexpected_cfgs)]

pub mod analysis;
pub mod ffi;
pub mod shaders;

mod types;

#[cfg(target_os = "macos")]
mod pipeline;
