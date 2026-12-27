#![allow(unexpected_cfgs)]

//! Platform services owned by the Elvora engine.
//!
//! The launcher supplies a game root and a window; it does not provide these implementations.
//! Each module has a native reference implementation that is deterministic enough to test
//! without a display, a sound device, or a controller.

pub mod audio;
pub mod fs;
pub mod gpu;
pub mod input;
#[cfg(target_os = "macos")]
pub mod memory_pressure;
pub mod residency;
pub mod shader_cache;
#[cfg(unix)]
pub mod spill;

#[cfg(target_os = "macos")]
mod metal_backend;
#[cfg(target_os = "macos")]
pub mod spill_metal;
#[cfg(target_os = "macos")]
pub mod presenter;
