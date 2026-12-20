//! C ABI exported by the Rust ASTRIX engine for the thin Swift host.
#![allow(clippy::missing_safety_doc)]

use crate::analysis::{luma_sample_bgra, scene_flags, LUMA_SAMPLES};
use crate::shaders::SHADERS;
use crate::types::{PipelineSample, PresentCallback, SceneFlagsC, StateCallback};
use std::ffi::{c_void, CString};
use std::os::raw::c_char;
use std::sync::OnceLock;

static SHADERS_C: OnceLock<CString> = OnceLock::new();

#[no_mangle]
pub extern "C" fn astrix_shader_source() -> *const c_char {
    SHADERS_C
        .get_or_init(|| CString::new(SHADERS).expect("ASTRIX shader source has no NUL"))
        .as_ptr()
}

#[no_mangle]
pub unsafe extern "C" fn astrix_scene_flags(
    previous: *const f32,
    current: *const f32,
    count: usize,
) -> SceneFlagsC {
    if previous.is_null() || current.is_null() || count == 0 {
        return SceneFlagsC {
            cut: false,
            duplicate: false,
        };
    }
    let previous = std::slice::from_raw_parts(previous, count);
    let current = std::slice::from_raw_parts(current, count);
    let flags = scene_flags(previous, current);
    SceneFlagsC {
        cut: flags.cut,
        duplicate: flags.duplicate,
    }
}

#[no_mangle]
pub unsafe extern "C" fn astrix_luma_sample(
    pixels: *const u8,
    width: usize,
    height: usize,
    bytes_per_row: usize,
    out: *mut f32,
) -> bool {
    if pixels.is_null() || out.is_null() || width == 0 || height == 0 {
        return false;
    }
    let Some(required) = bytes_per_row.checked_mul(height) else {
        return false;
    };
    if required == 0 {
        return false;
    }
    let bytes = std::slice::from_raw_parts(pixels, required);
    let output = std::slice::from_raw_parts_mut(out, LUMA_SAMPLES);
    luma_sample_bgra(bytes, width, height, bytes_per_row, output)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use crate::pipeline::{release_lease, Pipeline};

    unsafe fn write_error(buffer: *mut c_char, length: usize, message: &str) {
        if buffer.is_null() || length == 0 {
            return;
        }
        let mut end = message.len().min(length - 1);
        while end > 0 && !message.is_char_boundary(end) {
            end -= 1;
        }
        std::ptr::copy_nonoverlapping(message.as_ptr() as *const c_char, buffer, end);
        *buffer.add(end) = 0;
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_create(
        device: *mut c_void,
        context: *mut c_void,
        present: PresentCallback,
        state: StateCallback,
        error_buffer: *mut c_char,
        error_buffer_len: usize,
    ) -> *mut Pipeline {
        match Pipeline::new(device, context, present, state) {
            Ok(pipeline) => Box::into_raw(Box::new(pipeline)),
            Err(error) => {
                write_error(error_buffer, error_buffer_len, &error);
                std::ptr::null_mut()
            }
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_destroy(pipeline: *mut Pipeline) {
        if pipeline.is_null() {
            return;
        }
        drop(Box::from_raw(pipeline));
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_process(
        pipeline: *mut Pipeline,
        pixel_buffer: *mut c_void,
        timestamp_value: i64,
        timestamp_timescale: i32,
        sequence: u64,
        scene_cut: bool,
        duplicate: bool,
    ) {
        if pipeline.is_null() {
            return;
        }
        (&*pipeline).process(
            pixel_buffer,
            timestamp_value,
            timestamp_timescale,
            sequence,
            scene_cut,
            duplicate,
        );
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_set_generation_enabled(
        pipeline: *mut Pipeline,
        enabled: bool,
    ) {
        if pipeline.is_null() {
            return;
        }
        (&*pipeline).set_generation_enabled(enabled);
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_stop(pipeline: *mut Pipeline) {
        if pipeline.is_null() {
            return;
        }
        (&*pipeline).shutdown(true);
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_sample(
        pipeline: *const Pipeline,
        out: *mut PipelineSample,
    ) {
        if out.is_null() {
            return;
        }
        let sample = if pipeline.is_null() {
            PipelineSample::default()
        } else {
            (&*pipeline).sample()
        };
        *out = sample;
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_lease_release(lease: *mut c_void) {
        release_lease(lease);
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_create(
        _device: *mut c_void,
        _context: *mut c_void,
        _present: PresentCallback,
        _state: StateCallback,
        error_buffer: *mut c_char,
        error_buffer_len: usize,
    ) -> *mut c_void {
        if !error_buffer.is_null() && error_buffer_len > 0 {
            let message = b"ASTRIX Vision needs macOS Metal\0";
            let count = message.len().min(error_buffer_len);
            std::ptr::copy_nonoverlapping(message.as_ptr() as *const c_char, error_buffer, count);
            *error_buffer.add(count - 1) = 0;
        }
        std::ptr::null_mut()
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_destroy(_pipeline: *mut c_void) {}

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_process(
        _pipeline: *mut c_void,
        _pixel_buffer: *mut c_void,
        _timestamp_value: i64,
        _timestamp_timescale: i32,
        _sequence: u64,
        _scene_cut: bool,
        _duplicate: bool,
    ) {
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_set_generation_enabled(
        _pipeline: *mut c_void,
        _enabled: bool,
    ) {
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_stop(_pipeline: *mut c_void) {}

    #[no_mangle]
    pub unsafe extern "C" fn astrix_pipeline_sample(
        _pipeline: *const c_void,
        out: *mut PipelineSample,
    ) {
        if !out.is_null() {
            *out = PipelineSample::default();
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn astrix_lease_release(_lease: *mut c_void) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn luma_sample_ffi_rejects_bad_pointers_and_reads_pixels() {
        let pixels = [255_u8, 255, 255, 255];
        let mut luma = [0.0_f32; LUMA_SAMPLES];
        let ok = unsafe { astrix_luma_sample(pixels.as_ptr(), 1, 1, 4, luma.as_mut_ptr()) };
        assert!(ok);
        assert!((luma[0] - 1.0).abs() < 0.001);
        let rejected = unsafe { astrix_luma_sample(std::ptr::null(), 1, 1, 4, luma.as_mut_ptr()) };
        assert!(!rejected);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pipeline_create_reports_a_null_metal_device() {
        let mut error = [0 as c_char; 64];
        let pipeline = unsafe {
            platform::astrix_pipeline_create(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                None,
                None,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        assert!(pipeline.is_null());
        let message = unsafe { CStr::from_ptr(error.as_ptr()) }.to_str().unwrap();
        assert!(message.contains("Metal device pointer was null"));
    }

    #[test]
    fn shader_source_pointer_is_stable_and_nul_terminated() {
        let first = astrix_shader_source();
        let second = astrix_shader_source();
        assert_eq!(first, second);
        let text = unsafe { std::ffi::CStr::from_ptr(first) }.to_str().unwrap();
        assert!(text.contains("vision_flow"));
        assert!(text.contains("vision_interpolate"));
    }

    #[test]
    fn scene_flags_ffi_returns_the_same_classification() {
        let previous = [0.10_f32; LUMA_SAMPLES];
        let mut current = previous;
        current[0] = 0.60;
        let flags =
            unsafe { astrix_scene_flags(previous.as_ptr(), current.as_ptr(), previous.len()) };
        assert!(!flags.cut);
        assert!(!flags.duplicate);
        let same =
            unsafe { astrix_scene_flags(previous.as_ptr(), previous.as_ptr(), previous.len()) };
        assert!(same.duplicate);
    }
}
