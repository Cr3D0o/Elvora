//! The native Rust Metal compute pipeline for ASTRIX Vision.
//!
//! This module owns every frame-generation decision and GPU operation: scene analysis consumes
//! the Swift host's pixels, the bounded texture pool and flow textures are allocated here, the
//! optical-flow and interpolation kernels are encoded here, and the completion handler updates
//! counters and hands source/generated textures back to the host. The Swift host contains only
//! ScreenCaptureKit capture and the Metal/AppKit preview UI.
#![allow(clippy::missing_const_for_thread_local)] // Inline const blocks need Rust 1.79; MSRV is 1.75.

use crate::shaders::SHADERS;
use crate::types::{
    PipelineSample, PresentCallback, PresentedFrame, StateCallback, STATE_FAILED, STATE_OFF,
};
use block::ConcreteBlock;
use metal::foreign_types::{ForeignType, ForeignTypeRef};
use metal::{
    CommandBufferRef, Device, DeviceRef, MTLCommandBufferStatus, MTLOrigin, MTLPixelFormat,
    MTLSize, MTLStorageMode, MTLTextureType, MTLTextureUsage, Texture, TextureDescriptor,
    TextureRef,
};
use objc::{msg_send, sel, sel_impl};
use std::cell::Cell;
use std::ffi::{c_void, CString};
use std::os::raw::c_char;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVMetalTextureCacheCreate(
        allocator: *const c_void,
        cache_attributes: *const c_void,
        metal_device: *mut c_void,
        texture_attributes: *const c_void,
        cache_out: *mut *mut c_void,
    ) -> i32;
    fn CVMetalTextureCacheCreateTextureFromImage(
        allocator: *const c_void,
        texture_cache: *mut c_void,
        source_image: *mut c_void,
        texture_attributes: *const c_void,
        pixel_format: usize,
        width: usize,
        height: usize,
        plane_index: usize,
        texture_out: *mut *mut c_void,
    ) -> i32;
    fn CVMetalTextureGetTexture(image: *mut c_void) -> *mut c_void;
    fn CVMetalTextureCacheFlush(cache: *mut c_void, options: u64);
    fn CVPixelBufferGetWidth(pixel_buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(pixel_buffer: *mut c_void) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRetain(value: *const c_void) -> *const c_void;
    fn CFRelease(value: *const c_void);
}

const FLOW_DIVISOR: u32 = 4;
const MAX_DIMENSION: usize = 16_384;

#[repr(C)]
#[derive(Clone, Copy)]
struct FlowParams {
    width: u32,
    height: u32,
    flow_width: u32,
    flow_height: u32,
    radius: i32,
    step: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct InterpolateParams {
    width: u32,
    height: u32,
    flow_width: u32,
    flow_height: u32,
    phase: f32,
    scene_cut: u32,
}

struct TextureCache {
    raw: *mut c_void,
}

unsafe impl Send for TextureCache {}

impl TextureCache {
    fn new(device: &Device) -> Result<Self, String> {
        let mut raw = std::ptr::null_mut();
        let status = unsafe {
            CVMetalTextureCacheCreate(
                std::ptr::null(),
                std::ptr::null(),
                device.as_ptr() as *mut c_void,
                std::ptr::null(),
                &mut raw,
            )
        };
        if status != 0 || raw.is_null() {
            return Err(format!(
                "CVMetalTextureCacheCreate failed with status {status}"
            ));
        }
        Ok(Self { raw })
    }

    fn flush(&self) {
        unsafe { CVMetalTextureCacheFlush(self.raw, 0) }
    }
}

impl Drop for TextureCache {
    fn drop(&mut self) {
        unsafe { CFRelease(self.raw) }
    }
}

struct RawPixelBuffer {
    raw: *mut c_void,
}

unsafe impl Send for RawPixelBuffer {}

impl RawPixelBuffer {
    fn retain(raw: *mut c_void) -> Self {
        unsafe {
            CFRetain(raw);
        }
        Self { raw }
    }
}

impl Drop for RawPixelBuffer {
    fn drop(&mut self) {
        unsafe { CFRelease(self.raw) }
    }
}

struct CvMetalTexture {
    raw: *mut c_void,
}

unsafe impl Send for CvMetalTexture {}

impl CvMetalTexture {
    fn new(
        cache: &TextureCache,
        pixel_buffer: &RawPixelBuffer,
        width: usize,
        height: usize,
    ) -> Result<Self, String> {
        let mut raw = std::ptr::null_mut();
        let status = unsafe {
            CVMetalTextureCacheCreateTextureFromImage(
                std::ptr::null(),
                cache.raw,
                pixel_buffer.raw,
                std::ptr::null(),
                MTLPixelFormat::BGRA8Unorm as usize,
                width,
                height,
                0,
                &mut raw,
            )
        };
        if status != 0 || raw.is_null() {
            return Err(format!(
                "CVMetalTextureCacheCreateTextureFromImage failed with status {status}"
            ));
        }
        let texture = unsafe { CVMetalTextureGetTexture(raw) };
        if texture.is_null() {
            unsafe { CFRelease(raw) };
            return Err("CVMetalTextureGetTexture returned no texture".to_owned());
        }
        Ok(Self { raw })
    }

    fn texture_ref(&self) -> &TextureRef {
        let raw = unsafe { CVMetalTextureGetTexture(self.raw) };
        unsafe { &*(raw as *const TextureRef) }
    }
}

impl Drop for CvMetalTexture {
    fn drop(&mut self) {
        unsafe { CFRelease(self.raw) }
    }
}

thread_local! {
    static THREAD_CALLBACK_DEPTH: Cell<usize> = Cell::new(0);
}

struct ThreadCallbackGuard;

impl ThreadCallbackGuard {
    fn enter() -> Self {
        THREAD_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for ThreadCallbackGuard {
    fn drop(&mut self) {
        THREAD_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

struct GateState {
    active: bool,
    active_calls: usize,
}

/// Synchronizes Swift callback lifetimes with pipeline destruction. Callbacks never run with the
/// gate lock held, and deactivation waits for every callback already in progress.
pub(crate) struct CallbackGate {
    context: *mut c_void,
    present: PresentCallback,
    state: StateCallback,
    inner: Mutex<GateState>,
    condvar: Condvar,
}

unsafe impl Send for CallbackGate {}
unsafe impl Sync for CallbackGate {}

impl CallbackGate {
    fn new(context: *mut c_void, present: PresentCallback, state: StateCallback) -> Self {
        Self {
            context,
            present,
            state,
            inner: Mutex::new(GateState {
                active: true,
                active_calls: 0,
            }),
            condvar: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn begin(&self) -> bool {
        let mut state = self.lock();
        if !state.active {
            return false;
        }
        state.active_calls = state.active_calls.saturating_add(1);
        true
    }

    fn finish(&self) {
        let mut state = self.lock();
        state.active_calls = state.active_calls.saturating_sub(1);
        if state.active_calls == 0 {
            self.condvar.notify_all();
        }
    }

    fn dispatch_present(&self, frame: PresentedFrame) -> bool {
        if !self.begin() {
            return false;
        }
        let _guard = ThreadCallbackGuard::enter();
        let invoked = self.present.is_some();
        if let Some(callback) = self.present {
            unsafe { callback(self.context, &frame) }
        }
        drop(_guard);
        self.finish();
        invoked
    }

    fn dispatch_state(&self, state: i32, detail: &str) {
        if !self.begin() {
            return;
        }
        let _guard = ThreadCallbackGuard::enter();
        if let Some(callback) = self.state {
            let message =
                CString::new(detail).unwrap_or_else(|_| CString::new("").expect("empty CString"));
            unsafe { callback(self.context, state, message.as_ptr() as *const c_char) }
        }
        drop(_guard);
        self.finish();
    }

    fn deactivate(&self) {
        // A Swift callback can release the last pipeline reference synchronously. Wait for other
        // callback threads, but not for the callback that is running the deactivation itself.
        let own_thread_calls = THREAD_CALLBACK_DEPTH.with(Cell::get);
        let mut state = self.lock();
        state.active = false;
        while state.active_calls > own_thread_calls {
            state = self
                .condvar
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

struct SharedState {
    busy: bool,
    stopped: bool,
    generation_enabled: bool,
    source_frames: u64,
    generated_frames: u64,
    dropped_frames: u64,
    duplicate_frames: u64,
    scene_cuts: u64,
    last_gpu_ms: f64,
    in_flight: Option<metal::CommandBuffer>,
}

struct Shared {
    state: Mutex<SharedState>,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(SharedState {
                busy: false,
                stopped: false,
                generation_enabled: true,
                source_frames: 0,
                generated_frames: 0,
                dropped_frames: 0,
                duplicate_frames: 0,
                scene_cuts: 0,
                last_gpu_ms: 0.0,
                in_flight: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SharedState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn set_busy(&self, value: bool) {
        self.lock().busy = value;
    }

    fn count_drop(&self) {
        let mut state = self.lock();
        state.dropped_frames = state.dropped_frames.saturating_add(1);
    }
}

struct PoolSlot {
    texture: Texture,
    references: usize,
}

struct PoolState {
    slots: Vec<PoolSlot>,
    limit: usize,
}

struct PoolInner {
    width: u32,
    height: u32,
    state: Mutex<PoolState>,
}

/// A bounded set of BGRA textures. Reference counts let the previous flow reference and the
/// presenter share a texture without recycling it early. A full pool drops the new frame rather
/// than allocating without bound.
#[derive(Clone)]
struct TexturePool {
    inner: Arc<PoolInner>,
}

impl TexturePool {
    fn new(width: u32, height: u32, limit: usize) -> Self {
        // The device is retained by the GPU context for the worker's lifetime. Keeping the
        // dimensions and limit here is enough; slots are created lazily on acquire.
        Self {
            inner: Arc::new(PoolInner {
                width,
                height,
                state: Mutex::new(PoolState {
                    slots: Vec::new(),
                    limit,
                }),
            }),
        }
    }

    fn width(&self) -> u32 {
        self.inner.width
    }

    fn height(&self) -> u32 {
        self.inner.height
    }

    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn acquire(&self, device: &Device) -> Option<usize> {
        let mut state = self.lock();
        if let Some(index) = state.slots.iter().position(|slot| slot.references == 0) {
            state.slots[index].references = 1;
            return Some(index);
        }
        if state.slots.len() >= state.limit {
            return None;
        }
        let descriptor = TextureDescriptor::new();
        descriptor.set_texture_type(MTLTextureType::D2);
        descriptor.set_pixel_format(MTLPixelFormat::BGRA8Unorm);
        descriptor.set_width(u64::from(self.inner.width));
        descriptor.set_height(u64::from(self.inner.height));
        descriptor.set_mipmap_level_count(1);
        descriptor.set_usage(MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite);
        descriptor.set_storage_mode(MTLStorageMode::Private);
        let texture = device.new_texture(&descriptor);
        if texture.as_ptr().is_null() {
            return None;
        }
        state.slots.push(PoolSlot {
            texture,
            references: 1,
        });
        Some(state.slots.len() - 1)
    }

    fn retain(&self, index: usize) {
        let mut state = self.lock();
        if let Some(slot) = state.slots.get_mut(index) {
            slot.references = slot.references.saturating_add(1);
        }
    }

    fn release(&self, index: usize) {
        let mut state = self.lock();
        if let Some(slot) = state.slots.get_mut(index) {
            if slot.references > 0 {
                slot.references -= 1;
            }
        }
    }

    fn texture(&self, index: usize) -> Option<Texture> {
        self.lock()
            .slots
            .get(index)
            .map(|slot| slot.texture.clone())
    }

    fn texture_ptr(&self, index: usize) -> Option<*const c_void> {
        self.lock()
            .slots
            .get(index)
            .map(|slot| slot.texture.as_ptr() as *const c_void)
    }
}

struct FrameLease {
    pool: TexturePool,
    index: usize,
}

impl FrameLease {
    fn release(self) {
        self.pool.release(self.index);
    }
}

pub(crate) unsafe fn release_lease(lease: *mut c_void) {
    if lease.is_null() {
        return;
    }
    let lease = Box::from_raw(lease as *mut FrameLease);
    lease.release();
}

struct Gpu {
    device: Device,
    queue: metal::CommandQueue,
    cache: TextureCache,
    flow_pipeline: metal::ComputePipelineState,
    interpolate_pipeline: metal::ComputePipelineState,
}

impl Gpu {
    fn new(device_ptr: *mut c_void) -> Result<Self, String> {
        if device_ptr.is_null() {
            return Err("Metal device pointer was null".to_owned());
        }
        let device_ref: &DeviceRef = unsafe { &*(device_ptr as *const DeviceRef) };
        let device = device_ref.to_owned();
        let queue = device.new_command_queue();
        let cache = TextureCache::new(&device)?;
        let options = metal::CompileOptions::new();
        let library = device
            .new_library_with_source(SHADERS, &options)
            .map_err(|error| format!("ASTRIX Vision Metal library: {error}"))?;
        let flow_function = library
            .get_function("vision_flow", None)
            .map_err(|error| format!("ASTRIX Vision flow kernel: {error}"))?;
        let interpolate_function = library
            .get_function("vision_interpolate", None)
            .map_err(|error| format!("ASTRIX Vision interpolation kernel: {error}"))?;
        let flow_pipeline = device
            .new_compute_pipeline_state_with_function(&flow_function)
            .map_err(|error| format!("ASTRIX Vision flow pipeline: {error}"))?;
        let interpolate_pipeline = device
            .new_compute_pipeline_state_with_function(&interpolate_function)
            .map_err(|error| format!("ASTRIX Vision interpolation pipeline: {error}"))?;
        Ok(Self {
            device,
            queue,
            cache,
            flow_pipeline,
            interpolate_pipeline,
        })
    }
}

struct FlowTextures {
    forward: Texture,
    backward: Texture,
}

struct WorkerState {
    pool: Option<TexturePool>,
    previous_slot: Option<usize>,
    flow: Option<FlowTextures>,
    flow_width: u32,
    flow_height: u32,
}

impl WorkerState {
    fn new() -> Self {
        Self {
            pool: None,
            previous_slot: None,
            flow: None,
            flow_width: 0,
            flow_height: 0,
        }
    }

    fn clear(&mut self, gpu: &Gpu) {
        if let (Some(pool), Some(previous)) = (&self.pool, self.previous_slot) {
            pool.release(previous);
        }
        self.pool = None;
        self.previous_slot = None;
        self.flow = None;
        self.flow_width = 0;
        self.flow_height = 0;
        gpu.cache.flush();
    }

    fn ensure_pool(&mut self, width: u32, height: u32) {
        if let Some(pool) = &self.pool {
            if pool.width() == width && pool.height() == height {
                return;
            }
        }
        if let (Some(pool), Some(previous)) = (&self.pool, self.previous_slot) {
            pool.release(previous);
        }
        self.previous_slot = None;
        self.flow = None;
        self.flow_width = 0;
        self.flow_height = 0;
        let limit = if width > 1280 { 6 } else { 8 };
        self.pool = Some(TexturePool::new(width, height, limit));
    }

    fn ensure_flow(&mut self, gpu: &Gpu, width: u32, height: u32) -> bool {
        let wanted_width = width.div_ceil(FLOW_DIVISOR).max(1);
        let wanted_height = height.div_ceil(FLOW_DIVISOR).max(1);
        if self.flow_width == wanted_width
            && self.flow_height == wanted_height
            && self.flow.is_some()
        {
            return true;
        }
        let descriptor = TextureDescriptor::new();
        descriptor.set_texture_type(MTLTextureType::D2);
        descriptor.set_pixel_format(MTLPixelFormat::RG16Float);
        descriptor.set_width(u64::from(wanted_width));
        descriptor.set_height(u64::from(wanted_height));
        descriptor.set_mipmap_level_count(1);
        descriptor.set_usage(MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite);
        descriptor.set_storage_mode(MTLStorageMode::Private);
        let forward = gpu.device.new_texture(&descriptor);
        let backward = gpu.device.new_texture(&descriptor);
        if forward.as_ptr().is_null() || backward.as_ptr().is_null() {
            self.flow = None;
            self.flow_width = 0;
            self.flow_height = 0;
            return false;
        }
        self.flow = Some(FlowTextures { forward, backward });
        self.flow_width = wanted_width;
        self.flow_height = wanted_height;
        true
    }

    fn render(
        &mut self,
        gpu: &Gpu,
        shared: &Arc<Shared>,
        gate: &Arc<CallbackGate>,
        frame: RenderFrame,
    ) {
        if shared.lock().stopped {
            shared.set_busy(false);
            return;
        }

        let width = unsafe { CVPixelBufferGetWidth(frame.pixel_buffer.raw) };
        let height = unsafe { CVPixelBufferGetHeight(frame.pixel_buffer.raw) };
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
            gate.dispatch_state(STATE_FAILED, "the captured frame had no dimensions");
            shared.set_busy(false);
            return;
        }
        let (Ok(width_u32), Ok(height_u32)) = (u32::try_from(width), u32::try_from(height)) else {
            gate.dispatch_state(STATE_FAILED, "the captured frame dimensions overflowed");
            shared.set_busy(false);
            return;
        };

        let source = match CvMetalTexture::new(&gpu.cache, &frame.pixel_buffer, width, height) {
            Ok(source) => source,
            Err(_) => {
                shared.count_drop();
                gate.dispatch_state(
                    STATE_FAILED,
                    "could not create a Metal texture from the captured frame",
                );
                shared.set_busy(false);
                return;
            }
        };

        self.ensure_pool(width_u32, height_u32);
        let Some(pool) = self.pool.clone() else {
            shared.count_drop();
            shared.set_busy(false);
            return;
        };
        let Some(current_index) = pool.acquire(&gpu.device) else {
            shared.count_drop();
            shared.set_busy(false);
            return;
        };
        let Some(current_texture) = pool.texture(current_index) else {
            pool.release(current_index);
            shared.count_drop();
            shared.set_busy(false);
            return;
        };

        let command_buffer = gpu.queue.new_command_buffer().to_owned();
        command_buffer.set_label("ASTRIX Vision commands");
        {
            let blit = command_buffer.new_blit_command_encoder();
            if blit.as_ptr().is_null() {
                pool.release(current_index);
                shared.count_drop();
                shared.set_busy(false);
                return;
            }
            blit.set_label("ASTRIX Vision blit");
            blit.copy_from_texture(
                source.texture_ref(),
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
                MTLSize::new(width as u64, height as u64, 1),
                &current_texture,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
            blit.end_encoding();
        }

        let previous = self.previous_slot;
        let generate = shared.lock().generation_enabled;
        let mut generated_index: Option<usize> = None;
        if let Some(previous_index) = previous {
            if !frame.scene_cut && generate {
                self.ensure_flow(gpu, width_u32, height_u32);
                if let Some(flow) = self.flow.as_ref() {
                    if let Some(generated) = pool.acquire(&gpu.device) {
                        let previous_texture = pool.texture(previous_index);
                        let generated_texture = pool.texture(generated);
                        let encoded = match (previous_texture, generated_texture) {
                            (Some(previous_texture), Some(generated_texture)) => {
                                encode_flow(
                                    &command_buffer,
                                    &gpu.flow_pipeline,
                                    &previous_texture,
                                    &current_texture,
                                    &flow.forward,
                                    width_u32,
                                    height_u32,
                                    self.flow_width,
                                    self.flow_height,
                                    FLOW_DIVISOR as i32,
                                ) && encode_flow(
                                    &command_buffer,
                                    &gpu.flow_pipeline,
                                    &current_texture,
                                    &previous_texture,
                                    &flow.backward,
                                    width_u32,
                                    height_u32,
                                    self.flow_width,
                                    self.flow_height,
                                    FLOW_DIVISOR as i32,
                                ) && encode_interpolation(
                                    &command_buffer,
                                    &gpu.interpolate_pipeline,
                                    &previous_texture,
                                    &current_texture,
                                    &flow.forward,
                                    &flow.backward,
                                    &generated_texture,
                                    width_u32,
                                    height_u32,
                                    self.flow_width,
                                    self.flow_height,
                                )
                            }
                            _ => false,
                        };
                        if encoded {
                            generated_index = Some(generated);
                        } else {
                            pool.release(generated);
                            shared.count_drop();
                        }
                    } else {
                        shared.count_drop();
                    }
                } else {
                    shared.count_drop();
                }
            }
        }

        let started = Instant::now();
        let shared_clone = Arc::clone(shared);
        let gate_clone = Arc::clone(gate);
        let pool_clone = pool.clone();
        let timestamp_value = frame.timestamp_value;
        let timestamp_timescale = frame.timestamp_timescale;
        let sequence = frame.sequence;
        let scene_cut = frame.scene_cut;
        let source_hold = source;
        let pixel_hold = frame.pixel_buffer;
        let handler = ConcreteBlock::new(move |command_buffer: &CommandBufferRef| {
            let status = command_buffer.status();
            let finished = status == MTLCommandBufferStatus::Completed;
            let mut gpu_ms = started.elapsed().as_secs_f64() * 1000.0;
            if finished {
                let gpu_start: f64 = unsafe { msg_send![command_buffer, GPUStartTime] };
                let gpu_end: f64 = unsafe { msg_send![command_buffer, GPUEndTime] };
                if gpu_end > gpu_start {
                    gpu_ms = (gpu_end - gpu_start) * 1000.0;
                }
            }

            let mut present_generated = false;
            let mut present_source = false;
            {
                let mut state = shared_clone.lock();
                state.in_flight = None;
                if finished {
                    state.source_frames = state.source_frames.saturating_add(1);
                    if generated_index.is_some() {
                        state.generated_frames = state.generated_frames.saturating_add(1);
                    }
                    if scene_cut {
                        state.scene_cuts = state.scene_cuts.saturating_add(1);
                    }
                    state.last_gpu_ms = gpu_ms;
                    if !state.stopped {
                        present_generated = generated_index.is_some();
                        present_source = true;
                    }
                } else {
                    state.dropped_frames = state.dropped_frames.saturating_add(1);
                }
                state.busy = false;
            }

            if finished && present_source {
                if present_generated {
                    if let Some(index) = generated_index {
                        dispatch_frame(
                            &gate_clone,
                            &pool_clone,
                            index,
                            true,
                            timestamp_value,
                            timestamp_timescale,
                            sequence,
                        );
                    }
                }
                dispatch_frame(
                    &gate_clone,
                    &pool_clone,
                    current_index,
                    false,
                    timestamp_value,
                    timestamp_timescale,
                    sequence,
                );
            } else {
                if let Some(index) = generated_index {
                    pool_clone.release(index);
                }
                pool_clone.release(current_index);
            }
            // Keep the pixel buffer and CoreVideo source alive until the GPU completion runs.
            let _ = (&source_hold, &pixel_hold);
        })
        .copy();
        command_buffer.add_completed_handler(&handler);

        // Keep one reference for the next flow pair, then release the old previous reference.
        pool.retain(current_index);
        if let Some(previous_index) = previous {
            pool.release(previous_index);
        }
        self.previous_slot = Some(current_index);
        {
            let mut state = shared.lock();
            state.in_flight = Some(command_buffer.clone());
        }
        command_buffer.commit();
    }
}

struct RenderFrame {
    pixel_buffer: RawPixelBuffer,
    timestamp_value: i64,
    timestamp_timescale: i32,
    sequence: u64,
    scene_cut: bool,
}

enum Message {
    Frame(RenderFrame),
    Stop(Sender<()>),
}

fn dispatch_frame(
    gate: &CallbackGate,
    pool: &TexturePool,
    index: usize,
    generated: bool,
    timestamp_value: i64,
    timestamp_timescale: i32,
    sequence: u64,
) {
    let Some(texture) = pool.texture_ptr(index) else {
        pool.release(index);
        return;
    };
    let lease = Box::into_raw(Box::new(FrameLease {
        pool: pool.clone(),
        index,
    })) as *mut c_void;
    let frame = PresentedFrame {
        texture,
        timestamp_value,
        timestamp_timescale,
        source_sequence: sequence,
        generated,
        lease,
    };
    if !gate.dispatch_present(frame) {
        unsafe { release_lease(lease) }
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_flow(
    command_buffer: &CommandBufferRef,
    pipeline: &metal::ComputePipelineState,
    previous: &Texture,
    current: &Texture,
    output: &Texture,
    width: u32,
    height: u32,
    flow_width: u32,
    flow_height: u32,
    step: i32,
) -> bool {
    let encoder = command_buffer.new_compute_command_encoder();
    if encoder.as_ptr().is_null() {
        return false;
    }
    encoder.set_label("ASTRIX Vision optical flow");
    encoder.set_compute_pipeline_state(pipeline);
    encoder.set_texture(0, Some(previous));
    encoder.set_texture(1, Some(current));
    encoder.set_texture(2, Some(output));
    let params = FlowParams {
        width,
        height,
        flow_width,
        flow_height,
        radius: 3,
        step,
    };
    encoder.set_bytes(
        0,
        std::mem::size_of::<FlowParams>() as metal::NSUInteger,
        (&params as *const FlowParams).cast(),
    );
    encoder.dispatch_threads(
        MTLSize::new(u64::from(flow_width), u64::from(flow_height), 1),
        MTLSize::new(8, 8, 1),
    );
    encoder.end_encoding();
    true
}

#[allow(clippy::too_many_arguments)]
fn encode_interpolation(
    command_buffer: &CommandBufferRef,
    pipeline: &metal::ComputePipelineState,
    previous: &Texture,
    current: &Texture,
    forward: &Texture,
    backward: &Texture,
    output: &Texture,
    width: u32,
    height: u32,
    flow_width: u32,
    flow_height: u32,
) -> bool {
    let encoder = command_buffer.new_compute_command_encoder();
    if encoder.as_ptr().is_null() {
        return false;
    }
    encoder.set_label("ASTRIX Vision interpolation");
    encoder.set_compute_pipeline_state(pipeline);
    encoder.set_texture(0, Some(previous));
    encoder.set_texture(1, Some(current));
    encoder.set_texture(2, Some(forward));
    encoder.set_texture(3, Some(backward));
    encoder.set_texture(4, Some(output));
    let params = InterpolateParams {
        width,
        height,
        flow_width,
        flow_height,
        phase: 0.5,
        scene_cut: 0,
    };
    encoder.set_bytes(
        0,
        std::mem::size_of::<InterpolateParams>() as metal::NSUInteger,
        (&params as *const InterpolateParams).cast(),
    );
    encoder.dispatch_threads(
        MTLSize::new(u64::from(width), u64::from(height), 1),
        MTLSize::new(16, 16, 1),
    );
    encoder.end_encoding();
    true
}

/// The ASTRIX Vision engine instance. All GPU objects, worker state and bounded queue belong to
/// this handle; Swift only sends retained BGRA pixel buffers and receives pooled Metal textures.
pub struct Pipeline {
    sender: Sender<Message>,
    shared: Arc<Shared>,
    gate: Arc<CallbackGate>,
    worker: Mutex<Option<JoinHandle<()>>>,
    shutdown_lock: Mutex<()>,
}

impl Pipeline {
    pub(crate) fn new(
        device: *mut c_void,
        context: *mut c_void,
        present: PresentCallback,
        state: StateCallback,
    ) -> Result<Self, String> {
        let gpu = objc::rc::autoreleasepool(|| Gpu::new(device))?;
        let shared = Arc::new(Shared::new());
        let gate = Arc::new(CallbackGate::new(context, present, state));
        let (sender, receiver): (Sender<Message>, Receiver<Message>) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker_gate = Arc::clone(&gate);
        let worker = thread::Builder::new()
            .name("astrix-vision-engine".to_owned())
            .spawn(move || worker_loop(gpu, receiver, worker_shared, worker_gate))
            .map_err(|error| format!("could not start ASTRIX Vision worker: {error}"))?;
        Ok(Self {
            sender,
            shared,
            gate,
            worker: Mutex::new(Some(worker)),
            shutdown_lock: Mutex::new(()),
        })
    }

    pub(crate) fn process(
        &self,
        pixel_buffer: *mut c_void,
        timestamp_value: i64,
        timestamp_timescale: i32,
        sequence: u64,
        scene_cut: bool,
        duplicate: bool,
    ) {
        if pixel_buffer.is_null() {
            return;
        }
        let mut state = self.shared.lock();
        if state.stopped {
            return;
        }
        if duplicate {
            state.duplicate_frames = state.duplicate_frames.saturating_add(1);
            return;
        }
        if state.busy {
            state.dropped_frames = state.dropped_frames.saturating_add(1);
            return;
        }
        state.busy = true;
        drop(state);

        let frame = RenderFrame {
            pixel_buffer: RawPixelBuffer::retain(pixel_buffer),
            timestamp_value,
            timestamp_timescale,
            sequence,
            scene_cut,
        };
        if self.sender.send(Message::Frame(frame)).is_err() {
            let mut state = self.shared.lock();
            state.busy = false;
            state.dropped_frames = state.dropped_frames.saturating_add(1);
        }
    }

    pub(crate) fn set_generation_enabled(&self, enabled: bool) {
        self.shared.lock().generation_enabled = enabled;
    }

    pub(crate) fn sample(&self) -> PipelineSample {
        let state = self.shared.lock();
        PipelineSample {
            source_frames: state.source_frames,
            generated_frames: state.generated_frames,
            dropped_frames: state.dropped_frames,
            duplicate_frames: state.duplicate_frames,
            scene_cuts: state.scene_cuts,
            gpu_ms: state.last_gpu_ms,
        }
    }

    pub(crate) fn shutdown(&self, emit_state: bool) {
        {
            let _guard = self
                .shutdown_lock
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.shared.lock().stopped = true;
            let worker = self
                .worker
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(worker) = worker {
                let (done_tx, done_rx) = mpsc::channel();
                if self.sender.send(Message::Stop(done_tx)).is_ok() {
                    let _ = done_rx.recv();
                }
                let _ = worker.join();
            }

            let pending = self.shared.lock().in_flight.clone();
            if let Some(buffer) = pending {
                // Metal retains resources while a timed-out buffer runs; the bound mirrors the
                // old Swift host's two-second stop wait.
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    let status = buffer.status();
                    if status == MTLCommandBufferStatus::Completed
                        || status == MTLCommandBufferStatus::Error
                    {
                        break;
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                self.shared.lock().in_flight = None;
            }
        }
        if emit_state {
            self.gate.dispatch_state(STATE_OFF, "ASTRIX Vision stopped");
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.shutdown(false);
        self.gate.deactivate();
    }
}

fn worker_loop(
    gpu: Gpu,
    receiver: Receiver<Message>,
    shared: Arc<Shared>,
    gate: Arc<CallbackGate>,
) {
    let mut state = WorkerState::new();
    while let Ok(message) = receiver.recv() {
        match message {
            Message::Frame(frame) => {
                objc::rc::autoreleasepool(|| {
                    state.render(&gpu, &shared, &gate, frame);
                });
            }
            Message::Stop(done) => {
                objc::rc::autoreleasepool(|| {
                    state.clear(&gpu);
                });
                let _ = done.send(());
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_parameter_layouts_match_metal() {
        assert_eq!(std::mem::size_of::<FlowParams>(), 24);
        assert_eq!(std::mem::size_of::<InterpolateParams>(), 24);
    }

    #[test]
    fn releases_invalid_or_null_lease_safely() {
        unsafe {
            release_lease(std::ptr::null_mut());
        }
    }
}
