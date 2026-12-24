//! On-screen Metal presentation for ARCANE's RGBA8 frames.
//!
//! A reusable `NSWindow` hosts a `CAMetalLayer`. Software or guest-produced RGBA8 pixels are
//! uploaded into one of two shared Metal textures, drawn as a fullscreen textured triangle into
//! the layer's drawable, and presented with `presentDrawable` + `commit`. The queue, pipeline,
//! sampler and both source textures are allocated once; no frame is read back to the CPU and at
//! most two command buffers are in flight.
//!
//! This module proves the presentation path. The synthetic test pattern it can draw is not a
//! game frame and does not claim game compatibility or game FPS.

#![allow(deprecated)]

use crate::gpu::{
    GpuError, MetalBackend, MetalResourceStorage, MetalTexture, MetalTextureSpec, MetalTextureType,
};
use crate::metal_backend::command_buffer_gpu_time_ns;
use metal::foreign_types::ForeignType;
use objc::runtime::{Object, BOOL, NO, YES};
use objc::{class, msg_send, sel, sel_impl};
use std::collections::VecDeque;
use std::ffi::CString;
use std::sync::Arc;
use std::time::Instant;

const MAX_FRAME_DIMENSION: u32 = 16_384;
const MAX_FRAMES_IN_FLIGHT: usize = 2;

/// Configuration for one presenter window. `width` and `height` are the source RGBA8 frame
/// dimensions; the drawable follows the window's backing scale and can be resized on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetalPresenterConfig {
    pub width: u32,
    pub height: u32,
    pub title: String,
    pub vsync: bool,
    /// Set AppKit's activation policy, finish launching and focus the window. Use `true` for a
    /// standalone CLI process; leave `false` in a host that already runs `NSApplication` (for
    /// example a SwiftUI app) so the presenter does not replace the host's lifecycle.
    pub activate_application: bool,
}

impl MetalPresenterConfig {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            title: "ARCANE - Metal Frame Presenter".to_owned(),
            vsync: true,
            activate_application: false,
        }
    }
}

/// Cumulative facts for one presenter. Timing includes CPU-side upload, encode/commit and wait
/// in nanoseconds plus real command-buffer GPU execution time when Metal reports valid
/// `GPUStartTime`/`GPUEndTime` values. CPU wait time is never substituted for GPU time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetalPresenterStats {
    /// Frames given to `present` with valid RGBA8 bytes.
    pub submitted: u64,
    /// Frames committed with a real drawable and `presentDrawable`.
    pub presented: u64,
    /// Valid frames dropped because no drawable was available or the window had zero size.
    pub dropped: u64,
    /// Dropped frames specifically caused by `nextDrawable` returning nil or zero geometry.
    pub drawable_misses: u64,
    pub waits: u64,
    pub resizes: u64,
    pub texture_allocations: u64,
    pub pipeline_compiles: u64,
    /// Render-pass descriptors owned by the presenter (one, reused for every frame).
    pub render_pass_allocations: u64,
    pub upload_ns: u64,
    pub encode_ns: u64,
    pub wait_ns: u64,
    /// Sum of real command-buffer GPU execution time across timed frames.
    pub gpu_time_ns: u64,
    /// Number of completed frames whose command buffer reported a valid GPU timestamp.
    pub gpu_timed_frames: u64,
    /// Current drawable size in pixels.
    pub drawable_width: u32,
    pub drawable_height: u32,
    /// Current content size in points.
    pub window_width: u32,
    pub window_height: u32,
}

/// What one call to [`MetalPresenter::present`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentOutcome {
    pub presented: bool,
    pub drawable_width: u32,
    pub drawable_height: u32,
}

const PRESENT_MSL: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct PresentOut {
    float4 position [[position]];
    float2 uv;
};

vertex PresentOut present_vertex(uint vertex_id [[vertex_id]]) {
    const float2 corners[3] = {
        float2(-1.0, -1.0),
        float2( 3.0, -1.0),
        float2(-1.0,  3.0)
    };
    float2 p = corners[vertex_id];
    PresentOut out;
    out.position = float4(p, 0.0, 1.0);
    // Metal texture coordinates start at the top-left; clip-space Y starts at the bottom-left.
    out.uv = float2((p.x + 1.0) * 0.5, 1.0 - (p.y + 1.0) * 0.5);
    return out;
}

fragment float4 present_fragment(PresentOut in [[stage_in]],
                                 texture2d<float> image [[texture(0)]],
                                 sampler samp [[sampler(0)]]) {
    return image.sample(samp, in.uv);
}
"#;

/// Check that a tightly packed RGBA8 frame matches the declared size. Kept pure so it can be
/// tested without a Metal device or window.
pub fn rgba8_byte_len(width: u32, height: u32) -> Result<usize, GpuError> {
    if width == 0 || height == 0 || width > MAX_FRAME_DIMENSION || height > MAX_FRAME_DIMENSION {
        return Err(GpuError::InvalidSize(width, height));
    }
    usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(GpuError::InvalidSize(width, height))
}

/// Fill `pixels` with a deterministic animated RGBA8 test pattern. This is explicitly a
/// synthetic presenter test pattern, not a game frame. `pixels` must be at least
/// `rgba8_byte_len(width, height)` bytes.
pub fn fill_synthetic_frame(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    frame: u64,
) -> Result<(), GpuError> {
    let expected = rgba8_byte_len(width, height)?;
    if pixels.len() < expected {
        return Err(GpuError::Resource(format!(
            "synthetic frame needs {expected} bytes, got {}",
            pixels.len()
        )));
    }
    let w = width as usize;
    let h = height as usize;
    let phase = (frame % 360) as f32;
    let bar = ((frame * 7) % (u64::from(width).max(1))) as i32;
    let square_size = (height / 5).max(4) as i32;
    let square_x = ((frame * 11) % (u64::from(width).max(1))) as i32;
    let square_y = (height as i32 / 2 - square_size / 2)
        + ((phase * 0.05).sin() * (height as f32 * 0.25)) as i32;
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / w.max(1) as f32;
            let fy = y as f32 / h.max(1) as f32;
            let mut r = (28.0 + fx * 40.0 + (phase * 0.03).sin() * 12.0) as i32;
            let mut g = (24.0 + fy * 48.0 + (phase * 0.05).cos() * 12.0) as i32;
            let mut b = (58.0 + (1.0 - fx) * 60.0 + (phase * 0.04).sin() * 16.0) as i32;
            // Grid lines and a brighter frame border show scaling and orientation.
            if x % 32 == 0 || y % 32 == 0 {
                r += 10;
                g += 12;
                b += 18;
            }
            if x < 2 || y < 2 || x + 2 >= w || y + 2 >= h {
                r = 220;
                g = 76;
                b = 180;
            }
            // A moving vertical bar and a moving square make motion obvious.
            if (x as i32 - bar).abs() < 3 {
                r = 40;
                g = 220;
                b = 235;
            }
            let sx0 = (square_x % w as i32).max(0);
            let sy0 = square_y;
            let sx1 = (sx0 + square_size).min(w as i32);
            let sy1 = (sy0 + square_size).min(h as i32).max(0);
            if (x as i32) >= sx0 && (x as i32) < sx1 && (y as i32) >= sy0 && (y as i32) < sy1 {
                r = 245;
                g = 190;
                b = 64;
            }
            let at = (y * w + x) * 4;
            pixels[at] = r.clamp(0, 255) as u8;
            pixels[at + 1] = g.clamp(0, 255) as u8;
            pixels[at + 2] = b.clamp(0, 255) as u8;
            pixels[at + 3] = 255;
        }
    }
    Ok(())
}

/// Convenience form of [`fill_synthetic_frame`] that allocates the frame buffer.
pub fn synthetic_frame(width: u32, height: u32, frame: u64) -> Result<Vec<u8>, GpuError> {
    let mut pixels = vec![0u8; rgba8_byte_len(width, height)?];
    fill_synthetic_frame(&mut pixels, width, height, frame)?;
    Ok(pixels)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

// CoreGraphics geometry encodings used by AppKit calls. The layouts are ABI-fixed C structs.
unsafe impl objc::Encode for CGPoint {
    fn encode() -> objc::Encoding {
        unsafe { objc::Encoding::from_str("{CGPoint=dd}") }
    }
}

unsafe impl objc::Encode for CGSize {
    fn encode() -> objc::Encoding {
        unsafe { objc::Encoding::from_str("{CGSize=dd}") }
    }
}

unsafe impl objc::Encode for CGRect {
    fn encode() -> objc::Encoding {
        unsafe { objc::Encoding::from_str("{CGRect={CGPoint=dd}{CGSize=dd}}") }
    }
}

const NS_WINDOW_STYLE_TITLED: u64 = 1;
const NS_WINDOW_STYLE_CLOSABLE: u64 = 2;
const NS_WINDOW_STYLE_MINIATURIZABLE: u64 = 4;
const NS_WINDOW_STYLE_RESIZABLE: u64 = 8;
const NS_BACKING_STORE_BUFFERED: u64 = 2;
const NS_APPLICATION_ACTIVATION_POLICY_REGULAR: i64 = 0;

unsafe fn owned_nsstring(text: &str) -> Result<*mut Object, String> {
    let c_text = CString::new(text).map_err(|_| "window text contains a NUL byte".to_owned())?;
    let allocated: *mut Object = msg_send![class!(NSString), alloc];
    let string: *mut Object = msg_send![allocated, initWithUTF8String: c_text.as_ptr()];
    if string.is_null() {
        Err("AppKit could not create an NSString".to_owned())
    } else {
        Ok(string)
    }
}

struct WindowState {
    app: *mut Object,
    window: *mut Object,
    view: *mut Object,
    mode: *mut Object,
    layer: metal::MetalLayer,
    drawable_size: (u32, u32),
    had_drawable: bool,
}

impl WindowState {
    fn create(
        width: u32,
        height: u32,
        title: &str,
        device: &metal::Device,
        vsync: bool,
        activate_application: bool,
    ) -> Result<Self, GpuError> {
        let width_f = f64::from(width);
        let height_f = f64::from(height);
        let content_rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: width_f,
                height: height_f,
            },
        };
        objc::rc::autoreleasepool(|| -> Result<Self, GpuError> {
            unsafe {
                let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
                if app.is_null() {
                    return Err(GpuError::Present(
                        "AppKit returned no NSApplication".to_owned(),
                    ));
                }
                if activate_application {
                    let _: () = msg_send![app, setActivationPolicy: NS_APPLICATION_ACTIVATION_POLICY_REGULAR];
                    let _: () = msg_send![app, finishLaunching];
                }

                let window_alloc: *mut Object = msg_send![class!(NSWindow), alloc];
                let style = NS_WINDOW_STYLE_TITLED
                    | NS_WINDOW_STYLE_CLOSABLE
                    | NS_WINDOW_STYLE_MINIATURIZABLE
                    | NS_WINDOW_STYLE_RESIZABLE;
                let window: *mut Object = msg_send![
                    window_alloc,
                    initWithContentRect: content_rect
                    styleMask: style
                    backing: NS_BACKING_STORE_BUFFERED
                    defer: NO
                ];
                if window.is_null() {
                    return Err(GpuError::Present(
                        "AppKit could not create the presenter window".to_owned(),
                    ));
                }
                let title_ns = owned_nsstring(title).map_err(GpuError::Present)?;
                let _: () = msg_send![window, setTitle: title_ns];
                let _: () = msg_send![window, setReleasedWhenClosed: NO];
                let _: () = msg_send![title_ns, release];

                let view_alloc: *mut Object = msg_send![class!(NSView), alloc];
                let view: *mut Object = msg_send![view_alloc, initWithFrame: content_rect];
                if view.is_null() {
                    let _: () = msg_send![window, release];
                    return Err(GpuError::Present(
                        "AppKit could not create the presenter view".to_owned(),
                    ));
                }

                let layer = metal::MetalLayer::new();
                layer.set_device(device);
                layer.set_pixel_format(metal::MTLPixelFormat::BGRA8Unorm);
                layer.set_framebuffer_only(true);
                layer.set_display_sync_enabled(vsync);
                layer.set_opaque(true);
                layer.set_masks_to_bounds(true);
                let layer_ptr = layer.as_ptr() as *mut Object;
                let _: () = msg_send![view, setLayer: layer_ptr];
                let _: () = msg_send![view, setWantsLayer: YES];
                let _: () = msg_send![window, setContentView: view];
                // The window retains its content view; release our creation reference.
                let _: () = msg_send![view, release];

                let _: () = msg_send![window, center];
                let _: () = msg_send![window, makeKeyAndOrderFront: std::ptr::null_mut::<Object>()];
                if activate_application {
                    let _: () = msg_send![app, activateIgnoringOtherApps: YES];
                }

                let mode = owned_nsstring("kCFRunLoopDefaultMode").map_err(GpuError::Present)?;
                Ok(Self {
                    app,
                    window,
                    view,
                    mode,
                    layer,
                    drawable_size: (0, 0),
                    had_drawable: false,
                })
            }
        })
    }

    /// Returns true while the window is still visible. Events are sent to NSApplication so the
    /// close button, resize and app-level shortcuts behave normally.
    fn pump_events(&self) -> bool {
        objc::rc::autoreleasepool(|| unsafe {
            for _ in 0..64 {
                let date: *mut Object =
                    msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.0f64];
                let event: *mut Object = msg_send![
                    self.app,
                    nextEventMatchingMask: u64::MAX
                    untilDate: date
                    inMode: self.mode
                    dequeue: YES
                ];
                if event.is_null() {
                    break;
                }
                let _: () = msg_send![self.app, sendEvent: event];
            }
            let visible: BOOL = msg_send![self.window, isVisible];
            visible == YES
        })
    }

    /// Read the view bounds and backing scale, returning the desired drawable size in pixels
    /// together with the content size in points and the backing scale.
    fn current_geometry(&self) -> ((u32, u32), (u32, u32), f64) {
        unsafe {
            let bounds: CGRect = msg_send![self.view, bounds];
            let scale: f64 = msg_send![self.window, backingScaleFactor];
            let scale = if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            };
            let clamp_dim = |value: f64| -> u32 {
                if value.is_finite() && value >= 1.0 {
                    value.round().min(f64::from(MAX_FRAME_DIMENSION)) as u32
                } else {
                    0
                }
            };
            let point_width = clamp_dim(bounds.size.width);
            let point_height = clamp_dim(bounds.size.height);
            let pixel_width = clamp_dim(bounds.size.width * scale);
            let pixel_height = clamp_dim(bounds.size.height * scale);
            (
                (pixel_width, pixel_height),
                (point_width, point_height),
                scale,
            )
        }
    }

    fn apply_drawable_size(&mut self, size: (u32, u32), scale: f64) -> bool {
        if size.0 == 0 || size.1 == 0 {
            return false;
        }
        if self.drawable_size == size {
            return false;
        }
        let cg_size = CGSize {
            width: f64::from(size.0),
            height: f64::from(size.1),
        };
        unsafe {
            let layer_ptr = self.layer.as_ptr() as *mut Object;
            let _: () = msg_send![layer_ptr, setDrawableSize: cg_size];
        }
        self.layer.set_contents_scale(scale);
        self.drawable_size = size;
        true
    }
}

impl Drop for WindowState {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![self.window, release];
            let _: () = msg_send![self.mode, release];
        }
    }
}

/// An on-screen Metal frame presenter. Create it on the main thread; all AppKit calls and
/// drawable acquisition happen on that thread. The source textures, pipeline, sampler and queue
/// live for the whole presenter lifetime.
pub struct MetalPresenter {
    _backend: Arc<MetalBackend>,
    window: WindowState,
    queue: metal::CommandQueue,
    pipeline: metal::RenderPipelineState,
    sampler: metal::SamplerState,
    sources: [MetalTexture; 2],
    pending: VecDeque<(metal::CommandBuffer, usize)>,
    next_slot: usize,
    width: u32,
    height: u32,
    stats: MetalPresenterStats,
    render_pass: metal::RenderPassDescriptor,
    descriptor_size: (u32, u32),
}

impl MetalPresenter {
    /// Allocate the reusable Metal objects and open the presenter window.
    pub fn new(
        backend: Arc<MetalBackend>,
        config: &MetalPresenterConfig,
    ) -> Result<Self, GpuError> {
        let expected = rgba8_byte_len(config.width, config.height)?;
        if expected == 0 {
            return Err(GpuError::InvalidSize(config.width, config.height));
        }
        let device = backend.device();

        let options = metal::CompileOptions::new();
        let library = device
            .new_library_with_source(PRESENT_MSL, &options)
            .map_err(|error| {
                GpuError::Shader(format!("Metal rejected the presenter shader: {error}"))
            })?;
        let vertex = library
            .get_function("present_vertex", None)
            .map_err(|error| GpuError::Shader(format!("missing present_vertex: {error}")))?;
        let fragment = library
            .get_function("present_fragment", None)
            .map_err(|error| GpuError::Shader(format!("missing present_fragment: {error}")))?;
        let descriptor = metal::RenderPipelineDescriptor::new();
        descriptor.set_vertex_function(Some(&vertex));
        descriptor.set_fragment_function(Some(&fragment));
        let attachment = descriptor.color_attachments().object_at(0).ok_or_else(|| {
            GpuError::Shader("presenter pipeline has no colour attachment 0".to_owned())
        })?;
        attachment.set_pixel_format(metal::MTLPixelFormat::BGRA8Unorm);
        let pipeline = device
            .new_render_pipeline_state(&descriptor)
            .map_err(|error| GpuError::Shader(format!("presenter pipeline failed: {error}")))?;

        let sampler_descriptor = metal::SamplerDescriptor::new();
        sampler_descriptor.set_min_filter(metal::MTLSamplerMinMagFilter::Linear);
        sampler_descriptor.set_mag_filter(metal::MTLSamplerMinMagFilter::Linear);
        sampler_descriptor.set_address_mode_s(metal::MTLSamplerAddressMode::ClampToEdge);
        sampler_descriptor.set_address_mode_t(metal::MTLSamplerAddressMode::ClampToEdge);
        sampler_descriptor.set_address_mode_r(metal::MTLSamplerAddressMode::ClampToEdge);
        let sampler = device.new_sampler(&sampler_descriptor);

        let spec = MetalTextureSpec {
            texture_type: MetalTextureType::D2,
            width: config.width,
            height: config.height,
            depth: 1,
            mip_levels: 1,
            array_length: 1,
            sample_count: 1,
            pixel_format: metal::MTLPixelFormat::RGBA8Unorm,
            storage: MetalResourceStorage::Shared,
            render_target: false,
            shader_write: false,
        };
        let source_a = backend.allocate_texture(&spec)?;
        let source_b = backend.allocate_texture(&spec)?;

        let window = WindowState::create(
            config.width,
            config.height,
            &config.title,
            device,
            config.vsync,
            config.activate_application,
        )?;
        let queue = device.new_command_queue();

        let render_pass =
            objc::rc::autoreleasepool(|| metal::RenderPassDescriptor::new().to_owned());
        let stats = MetalPresenterStats {
            texture_allocations: 2,
            pipeline_compiles: 1,
            render_pass_allocations: 1,
            drawable_width: config.width,
            drawable_height: config.height,
            window_width: config.width,
            window_height: config.height,
            ..Default::default()
        };

        let mut presenter = Self {
            _backend: backend,
            window,
            queue,
            pipeline,
            sampler,
            sources: [source_a, source_b],
            pending: VecDeque::with_capacity(MAX_FRAMES_IN_FLIGHT),
            next_slot: 0,
            width: config.width,
            height: config.height,
            stats,
            render_pass,
            descriptor_size: (config.width, config.height),
        };
        // First geometry read does not count as a resize.
        let _ = presenter.update_drawable_size();
        Ok(presenter)
    }

    /// Source frame size in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// True while the presenter window is still visible.
    pub fn pump_events(&self) -> bool {
        self.window.pump_events()
    }

    /// Cumulative counters and CPU timings.
    pub fn stats(&self) -> MetalPresenterStats {
        self.stats
    }

    /// Number of committed command buffers that have not been waited on yet.
    pub fn frames_in_flight(&self) -> usize {
        self.pending.len()
    }

    fn update_drawable_size(&mut self) -> (u32, u32) {
        let (size, window_points, scale) = self.window.current_geometry();
        self.stats.window_width = window_points.0;
        self.stats.window_height = window_points.1;
        if size.0 == 0 || size.1 == 0 {
            return (0, 0);
        }
        let resized = self.window.apply_drawable_size(size, scale);
        if resized {
            if self.window.had_drawable {
                self.stats.resizes = self.stats.resizes.saturating_add(1);
            }
            self.window.had_drawable = true;
        }
        self.stats.drawable_width = size.0;
        self.stats.drawable_height = size.1;
        size
    }

    fn elapsed_add(slot: &mut u64, started: Instant) {
        *slot = slot.saturating_add(elapsed_ns(started));
    }

    fn wait_oldest(&mut self) -> Result<(), GpuError> {
        let Some((command_buffer, _)) = self.pending.pop_front() else {
            return Ok(());
        };
        let started = Instant::now();
        command_buffer.wait_until_completed();
        let status = command_buffer.status();
        Self::elapsed_add(&mut self.stats.wait_ns, started);
        self.stats.waits = self.stats.waits.saturating_add(1);
        if status != metal::MTLCommandBufferStatus::Completed {
            return Err(GpuError::Submission(format!(
                "presented frame did not complete: {status:?}"
            )));
        }
        if let Some(gpu_ns) = command_buffer_gpu_time_ns(&command_buffer) {
            self.stats.gpu_time_ns = self.stats.gpu_time_ns.saturating_add(gpu_ns);
            self.stats.gpu_timed_frames = self.stats.gpu_timed_frames.saturating_add(1);
        }
        Ok(())
    }

    fn wait_slot_free(&mut self, slot: usize) -> Result<(), GpuError> {
        while self
            .pending
            .iter()
            .any(|(_, pending_slot)| *pending_slot == slot)
        {
            self.wait_oldest()?;
        }
        if self.pending.len() >= MAX_FRAMES_IN_FLIGHT {
            self.wait_oldest()?;
        }
        Ok(())
    }

    /// Present one tightly packed RGBA8 frame with arbitrary dimensions. When the dimensions
    /// differ from the current source textures, pending frames complete and both source textures
    /// are reallocated for the new size; the window keeps its drawable and scales the frame.
    pub fn present_frame(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<PresentOutcome, GpuError> {
        let expected = rgba8_byte_len(width, height)?;
        if pixels.len() != expected {
            return Err(GpuError::Resource(format!(
                "presenter frame has {} bytes; a {}x{} RGBA8 frame needs {expected}",
                pixels.len(),
                width,
                height
            )));
        }
        if (width, height) != (self.width, self.height) {
            self.wait_all()?;
            let spec = MetalTextureSpec {
                texture_type: MetalTextureType::D2,
                width,
                height,
                depth: 1,
                mip_levels: 1,
                array_length: 1,
                sample_count: 1,
                pixel_format: metal::MTLPixelFormat::RGBA8Unorm,
                storage: MetalResourceStorage::Shared,
                render_target: false,
                shader_write: false,
            };
            let source_a = self._backend.allocate_texture(&spec)?;
            let source_b = self._backend.allocate_texture(&spec)?;
            self.sources = [source_a, source_b];
            self.next_slot = 0;
            self.width = width;
            self.height = height;
            self.stats.texture_allocations = self.stats.texture_allocations.saturating_add(2);
        }
        self.present(pixels)
    }

    /// Upload one tightly packed RGBA8 frame and present it. Returns `presented = false` when
    /// the window has no drawable or zero size; that frame is counted as dropped, not an error.
    pub fn present(&mut self, pixels: &[u8]) -> Result<PresentOutcome, GpuError> {
        let expected = rgba8_byte_len(self.width, self.height)?;
        if pixels.len() != expected {
            return Err(GpuError::Resource(format!(
                "presenter frame has {} bytes; a {}x{} RGBA8 frame needs {expected}",
                pixels.len(),
                self.width,
                self.height
            )));
        }
        self.stats.submitted = self.stats.submitted.saturating_add(1);

        let drawable_size = self.update_drawable_size();
        if drawable_size.0 == 0 || drawable_size.1 == 0 {
            self.stats.dropped = self.stats.dropped.saturating_add(1);
            self.stats.drawable_misses = self.stats.drawable_misses.saturating_add(1);
            return Ok(PresentOutcome {
                presented: false,
                drawable_width: 0,
                drawable_height: 0,
            });
        }

        let slot = self.next_slot;
        self.wait_slot_free(slot)?;

        let upload_started = Instant::now();
        self.sources[slot].upload_rgba8(pixels)?;
        Self::elapsed_add(&mut self.stats.upload_ns, upload_started);

        let encode_started = Instant::now();
        let encoded = Self::encode_present_frame(
            &self.window,
            &self.queue,
            &self.pipeline,
            &self.sampler,
            self.sources[slot].texture_ref(),
            &self.render_pass,
        )?;

        let Some(command_buffer) = encoded else {
            Self::elapsed_add(&mut self.stats.encode_ns, encode_started);
            self.stats.dropped = self.stats.dropped.saturating_add(1);
            self.stats.drawable_misses = self.stats.drawable_misses.saturating_add(1);
            return Ok(PresentOutcome {
                presented: false,
                drawable_width: drawable_size.0,
                drawable_height: drawable_size.1,
            });
        };

        Self::elapsed_add(&mut self.stats.encode_ns, encode_started);
        self.stats.presented = self.stats.presented.saturating_add(1);
        self.pending.push_back((command_buffer, slot));
        self.next_slot = (slot + 1) % 2;
        self.descriptor_size = drawable_size;
        Ok(PresentOutcome {
            presented: true,
            drawable_width: drawable_size.0,
            drawable_height: drawable_size.1,
        })
    }

    /// Present a guest GPU texture directly, without an upload or CPU readback. The source
    /// geometry and colour format are validated first; the drawable is sampled in one render pass.
    pub fn present_texture(&mut self, source: &MetalTexture) -> Result<PresentOutcome, GpuError> {
        if !source.supports_presentation() {
            return Err(GpuError::Resource(format!(
                "texture {}x{} depth={} array={} samples={} format={:?} cannot be presented",
                source.width(),
                source.height(),
                source.depth(),
                source.array_length(),
                source.sample_count(),
                source.pixel_format()
            )));
        }
        self.stats.submitted = self.stats.submitted.saturating_add(1);
        let drawable_size = self.update_drawable_size();
        if drawable_size.0 == 0 || drawable_size.1 == 0 {
            self.stats.dropped = self.stats.dropped.saturating_add(1);
            self.stats.drawable_misses = self.stats.drawable_misses.saturating_add(1);
            return Ok(PresentOutcome {
                presented: false,
                drawable_width: 0,
                drawable_height: 0,
            });
        }
        let slot = self.next_slot;
        self.wait_slot_free(slot)?;
        let encode_started = Instant::now();
        let encoded = Self::encode_present_frame(
            &self.window,
            &self.queue,
            &self.pipeline,
            &self.sampler,
            source.texture_ref(),
            &self.render_pass,
        )?;
        let Some(command_buffer) = encoded else {
            Self::elapsed_add(&mut self.stats.encode_ns, encode_started);
            self.stats.dropped = self.stats.dropped.saturating_add(1);
            self.stats.drawable_misses = self.stats.drawable_misses.saturating_add(1);
            return Ok(PresentOutcome {
                presented: false,
                drawable_width: drawable_size.0,
                drawable_height: drawable_size.1,
            });
        };
        Self::elapsed_add(&mut self.stats.encode_ns, encode_started);
        self.stats.presented = self.stats.presented.saturating_add(1);
        self.pending.push_back((command_buffer, slot));
        self.next_slot = (slot + 1) % 2;
        self.descriptor_size = drawable_size;
        Ok(PresentOutcome {
            presented: true,
            drawable_width: drawable_size.0,
            drawable_height: drawable_size.1,
        })
    }

    fn encode_present_frame(
        window: &WindowState,
        queue: &metal::CommandQueue,
        pipeline: &metal::RenderPipelineState,
        sampler: &metal::SamplerState,
        source: &metal::TextureRef,
        pass: &metal::RenderPassDescriptorRef,
    ) -> Result<Option<metal::CommandBuffer>, GpuError> {
        objc::rc::autoreleasepool(|| {
            let Some(drawable) = window.layer.next_drawable() else {
                return Ok(None);
            };
            let attachment = pass.color_attachments().object_at(0).ok_or_else(|| {
                GpuError::Submission("presenter render pass has no colour attachment 0".to_owned())
            })?;
            attachment.set_texture(Some(drawable.texture()));
            attachment.set_load_action(metal::MTLLoadAction::Clear);
            attachment.set_store_action(metal::MTLStoreAction::Store);
            attachment.set_clear_color(metal::MTLClearColor::new(0.0, 0.0, 0.0, 1.0));

            let command_buffer = queue.new_command_buffer().to_owned();
            let encoder = command_buffer.new_render_command_encoder(pass);
            encoder.set_render_pipeline_state(pipeline);
            encoder.set_fragment_texture(0, Some(source));
            encoder.set_fragment_sampler_state(0, Some(sampler));
            encoder.draw_primitives(metal::MTLPrimitiveType::Triangle, 0, 3);
            encoder.end_encoding();
            command_buffer.present_drawable(drawable);
            command_buffer.commit();
            Ok(Some(command_buffer))
        })
    }

    /// Current drawable descriptor size observed on the last presented/zero-size frame.
    pub fn drawable_size(&self) -> (u32, u32) {
        self.descriptor_size
    }

    /// Wait for every committed frame to complete and check its Metal status.
    pub fn wait_all(&mut self) -> Result<(), GpuError> {
        while !self.pending.is_empty() {
            self.wait_oldest()?;
        }
        Ok(())
    }
}

impl Drop for MetalPresenter {
    fn drop(&mut self) {
        let _ = self.wait_all();
    }
}

fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checksum(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    #[test]
    fn rgba8_frame_lengths_are_checked() {
        assert_eq!(rgba8_byte_len(640, 360), Ok(640 * 360 * 4));
        assert_eq!(rgba8_byte_len(0, 360), Err(GpuError::InvalidSize(0, 360)));
        assert!(matches!(
            rgba8_byte_len(MAX_FRAME_DIMENSION + 1, 1),
            Err(GpuError::InvalidSize(..))
        ));
    }

    #[test]
    fn synthetic_frames_are_deterministic_and_animate() {
        let a = synthetic_frame(64, 36, 0).expect("frame 0");
        let b = synthetic_frame(64, 36, 0).expect("frame 0 again");
        let c = synthetic_frame(64, 36, 1).expect("frame 1");
        assert_eq!(a.len(), 64 * 36 * 4);
        assert_eq!(a, b, "same frame number must produce the same bytes");
        assert_ne!(a, c, "the next frame must animate");
        assert!(a.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
        assert_ne!(checksum(&a), 0);
        assert_ne!(checksum(&a), checksum(&c));
    }

    #[test]
    fn synthetic_frame_rejects_short_buffers() {
        let mut buffer = vec![0_u8; 15];
        assert!(matches!(
            fill_synthetic_frame(&mut buffer, 4, 1, 0),
            Err(GpuError::Resource(_))
        ));
    }

    #[test]
    fn presenter_shader_names_and_drawable_format_are_expected() {
        assert!(PRESENT_MSL.contains("vertex PresentOut present_vertex"));
        assert!(PRESENT_MSL.contains("fragment float4 present_fragment"));
        assert_eq!(MAX_FRAMES_IN_FLIGHT, 2);
    }

    #[test]
    fn library_default_does_not_take_over_appkit() {
        let config = MetalPresenterConfig::new(320, 180);
        assert!(!config.activate_application);
        assert!(config.vsync);
    }
}
