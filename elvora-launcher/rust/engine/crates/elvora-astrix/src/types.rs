//! C ABI data shared by the Rust ASTRIX engine and the thin Swift host.

use std::ffi::c_void;

pub const STATE_OFF: i32 = 0;
pub const STATE_FAILED: i32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SceneFlagsC {
    pub cut: bool,
    pub duplicate: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PipelineSample {
    pub source_frames: u64,
    pub generated_frames: u64,
    pub dropped_frames: u64,
    pub duplicate_frames: u64,
    pub scene_cuts: u64,
    pub gpu_ms: f64,
}

#[repr(C)]
pub struct PresentedFrame {
    /// Borrowed `MTLTexture` pointer. The buffer lease keeps the pool slot alive until release.
    pub texture: *const c_void,
    pub timestamp_value: i64,
    pub timestamp_timescale: i32,
    pub source_sequence: u64,
    pub generated: bool,
    /// Opaque lease pointer; the receiver must call `astrix_lease_release` exactly once.
    pub lease: *mut c_void,
}

pub type PresentCallback =
    Option<unsafe extern "C" fn(context: *mut c_void, frame: *const PresentedFrame)>;
pub type StateCallback = Option<
    unsafe extern "C" fn(context: *mut c_void, state: i32, detail: *const std::os::raw::c_char),
>;
