//! The native Metal device boundary.
//!
//! This owns the one `MTLDevice` the engine will use. Part 2 builds the D3D12.X device on top of
//! it; Part 3 adds real buffers and textures; Part 4 adds a real command queue and command-buffer
//! submission; Part 6 adds the real Metal compiler, compute pipelines and texture readback. No
//! second device or software shader substitute exists here.

use crate::gpu::{GpuError, Rgba8};
use crate::shader_cache::{
    ShaderCache, ShaderCacheConfig, ShaderCacheKey, ShaderCacheStats, ShaderDeviceIdentity,
    ShaderIdentity, ShaderStage,
};
use metal::foreign_types::ForeignType;
use objc::{msg_send, sel, sel_impl};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The storage mode requested for a native resource. D3D12 DEFAULT heaps map to `Private`;
/// UPLOAD and READBACK heaps map to `Shared` so the CPU can address them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MetalResourceStorage {
    Private,
    Shared,
}

/// Facts reported by the actual `MTLDevice`. They are read from Metal, never guessed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetalInfo {
    pub name: String,
    pub unified_memory: bool,
    pub low_power: bool,
    pub removable: bool,
    pub headless: bool,
    pub max_buffer_length: u64,
    pub recommended_max_working_set_size: u64,
}

/// A genuine `MTLBuffer` created by this backend. The wrapper reports the allocation's real
/// length and GPU address; a shared buffer also exposes Metal's CPU-visible contents pointer.
pub struct MetalBuffer {
    buffer: metal::Buffer,
    storage: MetalResourceStorage,
}

impl MetalBuffer {
    pub fn len(&self) -> u64 {
        self.buffer.length()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn gpu_address(&self) -> u64 {
        self.buffer.gpu_address()
    }

    /// The CPU-visible Metal address for a shared buffer. Private buffers have no CPU mapping.
    pub fn contents(&self) -> Option<*mut std::ffi::c_void> {
        if self.storage != MetalResourceStorage::Shared {
            return None;
        }
        let pointer = self.buffer.contents();
        (!pointer.is_null()).then_some(pointer)
    }

    pub fn is_shared(&self) -> bool {
        self.storage == MetalResourceStorage::Shared
    }

    /// Copy bytes into a shared buffer at `offset`. Private buffers have no CPU mapping and are
    /// refused; a range outside the real Metal allocation is refused before any write.
    pub fn write(&self, offset: u64, bytes: &[u8]) -> Result<(), GpuError> {
        let Some(contents) = self.contents() else {
            return Err(GpuError::Resource(
                "cannot write a private Metal buffer from the CPU".to_owned(),
            ));
        };
        let Some(end) = offset.checked_add(bytes.len() as u64) else {
            return Err(GpuError::Resource(
                "Metal buffer write offset overflows".to_owned(),
            ));
        };
        if end > self.len() {
            return Err(GpuError::Resource(format!(
                "Metal buffer write {offset}..{end} exceeds the {}-byte buffer",
                self.len()
            )));
        }
        if !bytes.is_empty() {
            let offset = usize::try_from(offset).map_err(|_| {
                GpuError::Resource("Metal buffer write offset is too large".to_owned())
            })?;
            // SAFETY: `contents` is the CPU-visible mapping of this live shared MTLBuffer and
            // the range `offset..offset + bytes.len()` was checked against its real length.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    contents.cast::<u8>().add(offset),
                    bytes.len(),
                );
            }
        }
        Ok(())
    }

    pub(crate) fn buffer_ref(&self) -> &metal::BufferRef {
        &self.buffer
    }
}

/// The description of one native texture allocation. It deliberately contains only fields that
/// have a direct Metal mapping; format and usage validation happens in the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetalTextureType {
    D1,
    D1Array,
    D2,
    D2Array,
    D3,
}

#[derive(Clone, Copy, Debug)]
pub struct MetalTextureSpec {
    pub texture_type: MetalTextureType,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_levels: u32,
    pub array_length: u32,
    pub sample_count: u32,
    pub pixel_format: metal::MTLPixelFormat,
    pub storage: MetalResourceStorage,
    pub render_target: bool,
    pub shader_write: bool,
}

/// A genuine `MTLTexture`. Every getter reads the created Metal object rather than echoing the
/// requested descriptor, so a driver substitution cannot masquerade as the requested texture.
pub struct MetalTexture {
    texture: metal::Texture,
    storage: MetalResourceStorage,
    render_target: bool,
}

/// One full-view render-target clear encoded into a batched Metal render command buffer.
#[derive(Clone, Copy)]
pub struct MetalRenderTargetClear<'a> {
    pub texture: &'a MetalTexture,
    pub color: [f32; 4],
}

/// A real `MTLRenderPipelineState` compiled from guest-lowered Metal Shading Language. Only
/// pipelines whose MSL was produced by the bounded native lowering are created through this
/// type; a compiler failure never gives back a placeholder object.
pub struct MetalGuestRenderPipeline {
    pipeline: metal::RenderPipelineState,
    pixel_format: metal::MTLPixelFormat,
}

impl MetalGuestRenderPipeline {
    pub fn pixel_format(&self) -> metal::MTLPixelFormat {
        self.pixel_format
    }

    pub(crate) fn pipeline_ref(&self) -> &metal::RenderPipelineStateRef {
        &self.pipeline
    }
}

/// D3D12 colour-target blend state for one lowered draw pipeline. The fields hold
/// `D3D12_BLEND` and `D3D12_BLEND_OP` enum values; lowering validates them before compile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetalDrawBlend {
    pub enabled: bool,
    pub source_rgb: u32,
    pub destination_rgb: u32,
    pub operation_rgb: u32,
    pub source_alpha: u32,
    pub destination_alpha: u32,
    pub operation_alpha: u32,
}

/// A validated D3D12 viewport mapped onto a Metal viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetalDrawViewport {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub znear: f64,
    pub zfar: f64,
}

/// A validated pixel scissor rectangle in attachment coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetalDrawScissor {
    pub x: u64,
    pub y: u64,
    pub width: u64,
    pub height: u64,
}

/// The shader stage a constant buffer binding belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetalDrawStage {
    Vertex,
    Fragment,
}

/// One constant buffer binding for a guest draw. `length` is the number of bytes the shader
/// reads from the binding; it is validated against the real Metal buffer length.
#[derive(Clone, Copy)]
pub struct MetalDrawConstant<'a> {
    pub stage: MetalDrawStage,
    pub index: u64,
    pub buffer: &'a MetalBuffer,
    pub offset: u64,
    pub length: u64,
}

/// One lowered guest draw: a real triangle-list instanced draw into one colour attachment.
/// The target is loaded (not cleared), so a clear encoded earlier on the same queue stays in
/// effect. The vertex stream is read up to `vertex_input_end` bytes per vertex at
/// `stride_floats` float intervals.
pub struct MetalGuestDraw<'a> {
    pub pipeline: &'a MetalGuestRenderPipeline,
    pub target: &'a MetalTexture,
    pub vertex_buffer: &'a MetalBuffer,
    pub vertex_buffer_offset: u64,
    pub vertex_count: u32,
    pub instance_count: u32,
    pub start_vertex: u32,
    pub start_instance: u32,
    pub stride_floats: u32,
    pub vertex_input_end: u32,
    pub viewport: MetalDrawViewport,
    pub scissor: MetalDrawScissor,
    pub constants: &'a [MetalDrawConstant<'a>],
}

impl MetalTexture {
    pub fn width(&self) -> u32 {
        u32::try_from(self.texture.width()).unwrap_or(0)
    }

    pub fn height(&self) -> u32 {
        u32::try_from(self.texture.height()).unwrap_or(0)
    }

    pub fn depth(&self) -> u32 {
        u32::try_from(self.texture.depth()).unwrap_or(0)
    }

    pub fn mip_levels(&self) -> u32 {
        u32::try_from(self.texture.mipmap_level_count()).unwrap_or(0)
    }

    pub fn array_length(&self) -> u32 {
        u32::try_from(self.texture.array_length()).unwrap_or(0)
    }

    pub fn sample_count(&self) -> u32 {
        u32::try_from(self.texture.sample_count()).unwrap_or(0)
    }

    pub fn pixel_format(&self) -> metal::MTLPixelFormat {
        self.texture.pixel_format()
    }

    pub fn storage(&self) -> MetalResourceStorage {
        self.storage
    }

    pub fn is_shared(&self) -> bool {
        self.storage == MetalResourceStorage::Shared
    }

    /// True when the texture was allocated with the Metal render-target usage bit.
    pub fn is_render_target(&self) -> bool {
        self.render_target
    }

    /// True when a full-view render pass can clear this texture: a non-empty 2D target with
    /// the render-target usage bit and a Metal-renderable pixel format. The D3D12 layer's
    /// `clear_format_supported` accepts exactly the D3D12 formats that map onto this list.
    pub fn supports_clear(&self) -> bool {
        self.render_target
            && self.texture.texture_type() == metal::MTLTextureType::D2
            && self.width() > 0
            && self.height() > 0
            && self.sample_count() == 1
            && matches!(
                self.pixel_format(),
                metal::MTLPixelFormat::RGBA8Unorm
                    | metal::MTLPixelFormat::RGBA8Unorm_sRGB
                    | metal::MTLPixelFormat::BGRA8Unorm
                    | metal::MTLPixelFormat::BGRA8Unorm_sRGB
                    | metal::MTLPixelFormat::RGBA16Float
                    | metal::MTLPixelFormat::RGBA32Float
                    | metal::MTLPixelFormat::RGB10A2Unorm
                    | metal::MTLPixelFormat::RG16Float
                    | metal::MTLPixelFormat::RG32Float
                    | metal::MTLPixelFormat::R8Unorm
                    | metal::MTLPixelFormat::R16Float
                    | metal::MTLPixelFormat::R32Float
            )
    }

    pub(crate) fn texture_ref(&self) -> &metal::TextureRef {
        &self.texture
    }

    /// True when this texture has the single-sample 2D geometry and colour format that the
    /// presentation pass can sample.
    pub fn supports_presentation(&self) -> bool {
        self.texture.texture_type() == metal::MTLTextureType::D2
            && self.depth() == 1
            && self.array_length() == 1
            && self.mip_levels() == 1
            && self.sample_count() == 1
            && self.width() > 0
            && self.height() > 0
            && self.width() <= 16_384
            && self.height() <= 16_384
            && matches!(
                self.pixel_format(),
                metal::MTLPixelFormat::RGBA8Unorm
                    | metal::MTLPixelFormat::BGRA8Unorm
                    | metal::MTLPixelFormat::RGBA16Float
                    | metal::MTLPixelFormat::RGB10A2Unorm
            )
    }

    /// Upload tightly packed RGBA8 pixels to a shared texture. The region is the whole texture,
    /// and the length is checked before Metal sees the pointer.
    pub fn upload_rgba8(&self, pixels: &[u8]) -> Result<(), GpuError> {
        let (width, height) = self.rgba8_region("upload")?;
        let expected = usize::try_from(width)
            .ok()
            .and_then(|width| {
                usize::try_from(height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| GpuError::Resource("RGBA8 texture size overflowed".to_owned()))?;
        if pixels.len() != expected {
            return Err(GpuError::Resource(format!(
                "RGBA8 upload has {} bytes; the {}x{} texture needs {expected}",
                pixels.len(),
                width,
                height
            )));
        }
        let region = metal::MTLRegion::new_2d(0, 0, u64::from(width), u64::from(height));
        self.texture
            .replace_region(region, 0, pixels.as_ptr().cast(), u64::from(width) * 4);
        Ok(())
    }

    /// Read tightly packed RGBA8 pixels back from a shared texture.
    pub fn read_rgba8(&self, pixels: &mut [u8]) -> Result<(), GpuError> {
        let (width, height) = self.rgba8_region("readback")?;
        let expected = usize::try_from(width)
            .ok()
            .and_then(|width| {
                usize::try_from(height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| GpuError::Resource("RGBA8 texture size overflowed".to_owned()))?;
        if pixels.len() != expected {
            return Err(GpuError::Resource(format!(
                "RGBA8 readback buffer has {} bytes; the {}x{} texture needs {expected}",
                pixels.len(),
                width,
                height
            )));
        }
        let region = metal::MTLRegion::new_2d(0, 0, u64::from(width), u64::from(height));
        self.texture
            .get_bytes(pixels.as_mut_ptr().cast(), u64::from(width) * 4, region, 0);
        Ok(())
    }

    fn rgba8_region(&self, operation: &str) -> Result<(u32, u32), GpuError> {
        if self.storage != MetalResourceStorage::Shared {
            return Err(GpuError::Resource(format!(
                "RGBA8 {operation} requires a shared texture, not {:?}",
                self.storage
            )));
        }
        if self.pixel_format() != metal::MTLPixelFormat::RGBA8Unorm {
            return Err(GpuError::Resource(format!(
                "RGBA8 {operation} requires RGBA8Unorm, not {:?}",
                self.pixel_format()
            )));
        }
        if self.width() == 0 || self.height() == 0 {
            return Err(GpuError::Resource(
                "RGBA8 texture has a zero dimension".to_owned(),
            ));
        }
        Ok((self.width(), self.height()))
    }
}

/// One frame produced by the offscreen presentation pass: a real full-screen sampled draw of a
/// source texture into a shared RGBA8 drawable stand-in. CPU readback is only for this diagnostic
/// path; the windowed presenter keeps frames on the GPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetalPresentedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub checksum: u64,
    pub first_pixel: [u8; 4],
}

/// The result state of one submitted `MTLCommandBuffer`. This is a small, stable platform type so
/// the D3D12 layer does not depend on the Objective-C enum directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetalCommandStatus {
    NotEnqueued,
    Enqueued,
    Committed,
    Scheduled,
    Completed,
    Error,
}

impl MetalCommandStatus {
    pub fn is_completed(self) -> bool {
        self == Self::Completed
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NotEnqueued => "NotEnqueued",
            Self::Enqueued => "Enqueued",
            Self::Committed => "Committed",
            Self::Scheduled => "Scheduled",
            Self::Completed => "Completed",
            Self::Error => "Error",
        }
    }
}

impl From<metal::MTLCommandBufferStatus> for MetalCommandStatus {
    fn from(status: metal::MTLCommandBufferStatus) -> Self {
        match status {
            metal::MTLCommandBufferStatus::NotEnqueued => Self::NotEnqueued,
            metal::MTLCommandBufferStatus::Enqueued => Self::Enqueued,
            metal::MTLCommandBufferStatus::Committed => Self::Committed,
            metal::MTLCommandBufferStatus::Scheduled => Self::Scheduled,
            metal::MTLCommandBufferStatus::Completed => Self::Completed,
            metal::MTLCommandBufferStatus::Error => Self::Error,
        }
    }
}

/// A real command-buffer submission result. The status is read back from Metal after
/// `wait_until_completed`; a caller must check `status.is_completed()` before claiming success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetalSubmission {
    pub status: MetalCommandStatus,
    /// True when the call committed a new Metal command buffer. A no-op signal or wait that
    /// was already satisfied returns a Completed result without a native submission.
    pub committed: bool,
}

impl MetalSubmission {
    pub fn is_completed(self) -> bool {
        self.status.is_completed()
    }

    pub fn label(self) -> &'static str {
        self.status.label()
    }
}

struct FenceWaiter {
    value: u64,
    callback: Box<dyn FnOnce() + Send + 'static>,
}

/// A real `MTLSharedEvent` fence. The event is the native completion object; the value is read
/// back from Metal and is never advanced by a failed command buffer. Waiters are registered
/// without polling and run exactly once when the event reaches their requested value.
pub struct MetalFence {
    event: metal::SharedEvent,
    initial_value: u64,
    shared: bool,
    error: Mutex<Option<String>>,
    waiters: Mutex<Vec<FenceWaiter>>,
    wait_lock: Mutex<()>,
    wait_condition: Condvar,
}

impl MetalFence {
    pub fn initial_value(&self) -> u64 {
        self.initial_value
    }

    pub fn is_shared(&self) -> bool {
        self.shared
    }

    /// The value currently published by the real shared event. CPU and GPU signals both update
    /// this value; a failed native submission records an error and publishes the terminal D3D12
    /// device-removal value (`UINT64_MAX`) so waiters are released.
    pub fn completed_value(&self) -> u64 {
        self.event.signaled_value()
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|error| error.clone())
    }

    /// Signal from the CPU. Fence values are monotonic: a lower value is refused and an equal
    /// value is a harmless no-op that still lets already-registered waiters run.
    pub fn signal_cpu(&self, value: u64) -> Result<u64, GpuError> {
        if let Some(error) = self.error() {
            return Err(GpuError::Synchronization(error));
        }
        let current = self.completed_value();
        if value < current {
            return Err(GpuError::Synchronization(format!(
                "fence value {value} is lower than the completed value {current}"
            )));
        }
        // Publish the event and wake `wait_until` under the same mutex it holds while checking
        // the predicate. Without that serialization a completion between its check and its
        // `wait_timeout` call could be lost until the timeout expired.
        {
            let _guard = self.wait_lock.lock().map_err(|_| {
                GpuError::Synchronization("the fence wait lock is poisoned".to_owned())
            })?;
            if value > current {
                self.event.set_signaled_value(value);
            }
            self.wait_condition.notify_all();
        }
        self.notify_waiters();
        Ok(value)
    }

    /// Register a non-blocking completion callback. The callback is invoked immediately when the
    /// value is already reached, and exactly once otherwise. A device-removal error publishes
    /// `UINT64_MAX`, so every registered callback is released exactly once as D3D12 requires.
    pub fn register_waiter(
        &self,
        value: u64,
        callback: impl FnOnce() + Send + 'static,
    ) -> Result<(), GpuError> {
        if let Some(error) = self.error() {
            return Err(GpuError::Synchronization(error));
        }
        let mut waiters = self.waiters.lock().map_err(|_| {
            GpuError::Synchronization("the fence waiter table is poisoned".to_owned())
        })?;
        if self.completed_value() >= value {
            drop(waiters);
            callback();
            return Ok(());
        }
        waiters.push(FenceWaiter {
            value,
            callback: Box::new(callback),
        });
        // A Metal completion can race the first check between taking the lock and pushing the
        // waiter. Re-check after the push; `notify_waiters` either drains this waiter or the
        // completion handler will observe it on its next pass.
        let reached = self.completed_value() >= value;
        drop(waiters);
        if reached {
            self.notify_waiters();
        }
        Ok(())
    }

    /// Block until the real event reaches `value`, or the timeout expires. The condvar is
    /// notified by CPU signals and by Metal completion handlers; this does not spin.
    pub fn wait_until(&self, value: u64, timeout: Duration) -> Result<bool, GpuError> {
        let deadline = Instant::now() + timeout;
        let mut guard = self
            .wait_lock
            .lock()
            .map_err(|_| GpuError::Synchronization("the fence wait lock is poisoned".to_owned()))?;
        loop {
            if let Some(error) = self.error() {
                return Err(GpuError::Synchronization(error));
            }
            if self.completed_value() >= value {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            let remaining = deadline.saturating_duration_since(now);
            let (next, _) = self
                .wait_condition
                .wait_timeout(guard, remaining)
                .map_err(|_| {
                    GpuError::Synchronization("the fence wait lock is poisoned".to_owned())
                })?;
            guard = next;
        }
    }

    fn event(&self) -> &metal::SharedEvent {
        &self.event
    }

    fn record_error(&self, message: impl Into<String>) {
        // D3D12 defines device removal as all fences reaching UINT64_MAX. Publish that terminal
        // value and wake every registered event waiter; otherwise an INFINITE guest
        // WaitForSingleObject could never return after a failed command buffer. `wait_until`
        // still reports the error explicitly, while `GetCompletedValue` and guest event
        // callbacks observe the terminal value.
        if let Ok(_guard) = self.wait_lock.lock() {
            if let Ok(mut error) = self.error.lock() {
                if error.is_none() {
                    *error = Some(message.into());
                }
            }
            self.event.set_signaled_value(u64::MAX);
            self.wait_condition.notify_all();
        }
        self.notify_waiters();
    }

    /// Called from a real Metal completion handler. The native event must already have reached
    /// `value`; otherwise the submission is treated as a synchronization failure.
    fn mark_gpu_completed(&self, value: u64, status: MetalCommandStatus) {
        if status != MetalCommandStatus::Completed {
            self.record_error(format!(
                "Metal command buffer finished with status {} instead of Completed",
                status.label()
            ));
            return;
        }
        let reached = {
            let Ok(_guard) = self.wait_lock.lock() else {
                self.record_error("the fence wait lock is poisoned".to_owned());
                return;
            };
            let actual = self.completed_value();
            if actual < value {
                drop(_guard);
                self.record_error(format!(
                    "Metal completed but the shared event is {actual}, below the requested fence value {value}"
                ));
                return;
            }
            self.wait_condition.notify_all();
            true
        };
        if reached {
            self.notify_waiters();
        }
    }

    fn notify_waiters(&self) {
        let completed = self.completed_value();
        let mut ready = Vec::new();
        if let Ok(mut waiters) = self.waiters.lock() {
            let pending = std::mem::take(&mut *waiters);
            let mut remaining = Vec::with_capacity(pending.len());
            for waiter in pending {
                if waiter.value <= completed {
                    ready.push(waiter.callback);
                } else {
                    remaining.push(waiter);
                }
            }
            *waiters = remaining;
        }
        if let Ok(_guard) = self.wait_lock.lock() {
            self.wait_condition.notify_all();
        }
        for callback in ready {
            callback();
        }
    }
}

/// One buffer-to-buffer copy encoded into a batched Metal blit command buffer. Offsets and
/// length are validated against the real Metal buffer lengths before any native work is
/// committed.
#[derive(Clone, Copy)]
pub struct MetalBufferCopy<'a> {
    pub source: &'a MetalBuffer,
    pub source_offset: u64,
    pub destination: &'a MetalBuffer,
    pub destination_offset: u64,
    pub length: u64,
}

/// A genuine `MTLCommandQueue` created from the backend's one system device. D3D12 queue types
/// are guest metadata: Metal has one queue object regardless of DIRECT/COMPUTE/COPY.
pub struct MetalCommandQueue {
    queue: metal::CommandQueue,
    /// Asynchronous fence command buffers that have not yet reached a Metal completion
    /// handler. This is used to refuse premature guest resource destruction while GPU work is
    /// still outstanding; it is not a fabricated fence value.
    pending: Arc<std::sync::atomic::AtomicU64>,
    /// First asynchronous copy command-buffer failure reported by Metal's completion handler.
    last_error: Arc<std::sync::Mutex<Option<String>>>,
}

impl MetalCommandQueue {
    /// The genuine native queue owned by this command-queue object. A compute submission uses
    /// this object rather than creating a parallel queue subsystem.
    pub(crate) fn raw(&self) -> &metal::CommandQueue {
        &self.queue
    }

    /// Number of committed fence command buffers whose Metal completion handler has not run.
    /// A zero value means no asynchronous queue work is outstanding on this queue.
    pub fn pending_submissions(&self) -> u64 {
        self.pending.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Return and clear the first asynchronous copy failure reported by a completion handler.
    pub fn take_last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }

    /// Submit an empty command buffer and wait for completion. This is a real Metal submission,
    /// not a synthetic success; callers must inspect the returned status.
    pub fn submit_empty(&self) -> Result<MetalSubmission, GpuError> {
        let command_buffer = self.queue.new_command_buffer();
        command_buffer.commit();
        command_buffer.wait_until_completed();
        Ok(MetalSubmission {
            status: command_buffer.status().into(),
            committed: true,
        })
    }

    /// Submit a real Metal blit fill over `range` in a caller-owned shared or private buffer.
    /// The command buffer is committed and waited on before its actual status is returned.
    pub fn submit_fill(
        &self,
        buffer: &MetalBuffer,
        range: std::ops::Range<u64>,
        value: u8,
    ) -> Result<MetalSubmission, GpuError> {
        let length = buffer.len();
        if range.start > range.end || range.end > length || range.start == range.end {
            return Err(GpuError::Submission(format!(
                "blit range {}..{} is outside a {length}-byte buffer",
                range.start, range.end
            )));
        }
        let command_buffer = self.queue.new_command_buffer();
        let encoder = command_buffer.new_blit_command_encoder();
        encoder.fill_buffer(
            &buffer.buffer,
            metal::NSRange::new(range.start, range.end - range.start),
            value,
        );
        encoder.end_encoding();
        command_buffer.commit();
        command_buffer.wait_until_completed();
        Ok(MetalSubmission {
            status: command_buffer.status().into(),
            committed: true,
        })
    }

    /// Encode several buffer-to-buffer copies in one blit command buffer and commit it without
    /// blocking the CPU. Every copy is checked before Metal sees it, and the queue's pending
    /// counter stays raised until Metal invokes the completion handler so a guest resource or
    /// queue release cannot race the in-flight copy.
    pub fn submit_buffer_copies(
        &self,
        copies: &[MetalBufferCopy<'_>],
    ) -> Result<MetalSubmission, GpuError> {
        if copies.is_empty() {
            return Err(GpuError::Submission(
                "a blit submission needs at least one buffer copy".to_owned(),
            ));
        }
        for copy in copies {
            if copy.length == 0 {
                return Err(GpuError::Submission(
                    "a buffer copy cannot have zero length".to_owned(),
                ));
            }
            let source_end = copy.source_offset.checked_add(copy.length).ok_or_else(|| {
                GpuError::Submission("buffer copy source range overflows".to_owned())
            })?;
            let destination_end = copy
                .destination_offset
                .checked_add(copy.length)
                .ok_or_else(|| {
                    GpuError::Submission("buffer copy destination range overflows".to_owned())
                })?;
            if source_end > copy.source.len() || destination_end > copy.destination.len() {
                return Err(GpuError::Submission(format!(
                    "buffer copy source {}..{} or destination {}..{} is outside {}-byte and {}-byte buffers",
                    copy.source_offset,
                    source_end,
                    copy.destination_offset,
                    destination_end,
                    copy.source.len(),
                    copy.destination.len()
                )));
            }
        }
        let command_buffer = self.queue.new_command_buffer();
        let encoder = command_buffer.new_blit_command_encoder();
        for copy in copies {
            encoder.copy_from_buffer(
                &copy.source.buffer,
                copy.source_offset,
                &copy.destination.buffer,
                copy.destination_offset,
                copy.length,
            );
        }
        encoder.end_encoding();
        let pending = Arc::clone(&self.pending);
        let last_error = Arc::clone(&self.last_error);
        let queue = self.queue.clone();
        pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let handler = block::ConcreteBlock::new(move |command_buffer: &metal::CommandBufferRef| {
            let status = MetalCommandStatus::from(command_buffer.status());
            if !status.is_completed() {
                if let Ok(mut guard) = last_error.lock() {
                    if guard.is_none() {
                        *guard = Some(format!(
                            "Metal buffer copy command buffer did not complete: {status:?}"
                        ));
                    }
                }
            }
            pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            let _ = &queue;
        })
        .copy();
        command_buffer.add_completed_handler(&handler);
        command_buffer.commit();
        Ok(MetalSubmission {
            status: command_buffer.status().into(),
            committed: true,
        })
    }

    /// Encode several full-view render-target clears in one render command buffer, each as a
    /// real render pass with load action Clear and store action Store, and commit it without
    /// blocking the CPU. Every target is checked before Metal sees it, and the queue's pending
    /// counter stays raised until Metal invokes the completion handler so a guest resource or
    /// queue release cannot race the in-flight clear.
    pub fn submit_render_target_clears(
        &self,
        clears: &[MetalRenderTargetClear<'_>],
    ) -> Result<MetalSubmission, GpuError> {
        if clears.is_empty() {
            return Err(GpuError::Submission(
                "a clear submission needs at least one render-target clear".to_owned(),
            ));
        }
        for clear in clears {
            if !clear.texture.supports_clear() {
                return Err(GpuError::Submission(format!(
                    "texture {}x{} format={:?} render_target={} cannot be cleared by a Metal render pass",
                    clear.texture.width(),
                    clear.texture.height(),
                    clear.texture.pixel_format(),
                    clear.texture.is_render_target()
                )));
            }
            if !clear.color.iter().all(|value| value.is_finite()) {
                return Err(GpuError::Submission(
                    "render-target clear colour is not finite".to_owned(),
                ));
            }
        }
        let command_buffer = self.queue.new_command_buffer();
        for clear in clears {
            let pass = metal::RenderPassDescriptor::new();
            let attachment = pass.color_attachments().object_at(0).ok_or_else(|| {
                GpuError::Submission("clear pass has no colour attachment 0".to_owned())
            })?;
            attachment.set_texture(Some(clear.texture.texture_ref()));
            attachment.set_load_action(metal::MTLLoadAction::Clear);
            attachment.set_store_action(metal::MTLStoreAction::Store);
            attachment.set_clear_color(metal::MTLClearColor::new(
                f64::from(clear.color[0]),
                f64::from(clear.color[1]),
                f64::from(clear.color[2]),
                f64::from(clear.color[3]),
            ));
            let encoder = command_buffer.new_render_command_encoder(pass);
            encoder.end_encoding();
        }
        let pending = Arc::clone(&self.pending);
        let last_error = Arc::clone(&self.last_error);
        let queue = self.queue.clone();
        pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let handler = block::ConcreteBlock::new(move |command_buffer: &metal::CommandBufferRef| {
            let status = MetalCommandStatus::from(command_buffer.status());
            if !status.is_completed() {
                if let Ok(mut guard) = last_error.lock() {
                    if guard.is_none() {
                        *guard = Some(format!(
                            "Metal render-target clear command buffer did not complete: {status:?}"
                        ));
                    }
                }
            }
            pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            let _ = &queue;
        })
        .copy();
        command_buffer.add_completed_handler(&handler);
        command_buffer.commit();
        Ok(MetalSubmission {
            status: command_buffer.status().into(),
            committed: true,
        })
    }

    /// Encode several lowered guest draws in one render command buffer and commit it without
    /// blocking the CPU. Every draw is validated against its real Metal objects first: colour
    /// format, scissor bounds, vertex-buffer range and constant-buffer ranges. Any failure
    /// leaves Metal untouched. Each draw uses a Load/Store render pass on its target, so the
    /// clear submitted earlier on this queue is preserved and the draw result is kept.
    pub fn submit_guest_draws(&self, draws: &[MetalGuestDraw<'_>]) -> Result<MetalSubmission, GpuError> {
        if draws.is_empty() {
            return Err(GpuError::Submission(
                "a guest draw submission needs at least one draw".to_owned(),
            ));
        }
        for draw in draws {
            if draw.vertex_count == 0 || draw.instance_count == 0 || draw.stride_floats == 0 {
                return Err(GpuError::Submission(
                    "a guest draw needs non-zero vertex, instance and stride counts".to_owned(),
                ));
            }
            if draw.vertex_input_end == 0 {
                return Err(GpuError::Submission(
                    "a guest draw fetches no vertex bytes".to_owned(),
                ));
            }
            let target = draw.target;
            if !target.is_render_target()
                || target.texture.texture_type() != metal::MTLTextureType::D2
                || target.width() == 0
                || target.height() == 0
                || target.sample_count() != 1
            {
                return Err(GpuError::Submission(format!(
                    "texture {}x{} format={:?} cannot be a Metal colour attachment",
                    target.width(),
                    target.height(),
                    target.pixel_format()
                )));
            }
            if target.pixel_format() != draw.pipeline.pixel_format() {
                return Err(GpuError::Submission(format!(
                    "pipeline colour format {:?} does not match target format {:?}",
                    draw.pipeline.pixel_format(),
                    target.pixel_format()
                )));
            }
            let vp = draw.viewport;
            if ![vp.x, vp.y, vp.width, vp.height, vp.znear, vp.zfar]
                .iter()
                .all(|value| value.is_finite())
                || vp.width <= 0.0
                || vp.height <= 0.0
            {
                return Err(GpuError::Submission(
                    "guest draw viewport is not finite and positive".to_owned(),
                ));
            }
            let scissor = draw.scissor;
            if scissor.width == 0
                || scissor.height == 0
                || scissor
                    .x
                    .checked_add(scissor.width)
                    .is_none_or(|end| end > u64::from(target.width()))
                || scissor
                    .y
                    .checked_add(scissor.height)
                    .is_none_or(|end| end > u64::from(target.height()))
            {
                return Err(GpuError::Submission(format!(
                    "guest draw scissor {}x{}+{}+{} is outside the {}x{} target",
                    scissor.width, scissor.height, scissor.x, scissor.y, target.width(), target.height()
                )));
            }
            if !draw.vertex_buffer_offset.is_multiple_of(4) {
                return Err(GpuError::Submission(
                    "guest draw vertex-buffer offset is not 4-byte aligned".to_owned(),
                ));
            }
            let stride = u64::from(draw.stride_floats).checked_mul(4).ok_or_else(|| {
                GpuError::Submission("guest draw vertex stride overflows".to_owned())
            })?;
            let last_vertex = u64::from(draw.start_vertex)
                .checked_add(u64::from(draw.vertex_count) - 1)
                .ok_or_else(|| GpuError::Submission("guest draw vertex range overflows".to_owned()))?;
            let vertex_end = last_vertex
                .checked_mul(stride)
                .and_then(|value| value.checked_add(u64::from(draw.vertex_input_end)))
                .and_then(|value| draw.vertex_buffer_offset.checked_add(value))
                .ok_or_else(|| GpuError::Submission("guest draw vertex range overflows".to_owned()))?;
            if vertex_end > draw.vertex_buffer.len() {
                return Err(GpuError::Submission(format!(
                    "guest draw vertex range ends at {vertex_end}, beyond the {}-byte Metal vertex buffer",
                    draw.vertex_buffer.len()
                )));
            }
            if u64::from(draw.start_vertex)
                .checked_add(u64::from(draw.vertex_count))
                .is_none_or(|end| end > u64::from(u32::MAX) + 1)
            {
                return Err(GpuError::Submission(
                    "guest draw vertex id range exceeds 32 bits".to_owned(),
                ));
            }
            for constant in draw.constants {
                if constant.index > 30 {
                    return Err(GpuError::Submission(format!(
                        "guest draw constant buffer index {} exceeds Metal's argument table",
                        constant.index
                    )));
                }
                if constant.length == 0 || !constant.offset.is_multiple_of(4) {
                    return Err(GpuError::Submission(
                        "guest draw constant binding has a zero length or unaligned offset"
                            .to_owned(),
                    ));
                }
                if constant
                    .offset
                    .checked_add(constant.length)
                    .is_none_or(|end| end > constant.buffer.len())
                {
                    return Err(GpuError::Submission(format!(
                        "guest draw constant binding {}+{} exceeds the {}-byte Metal buffer",
                        constant.offset,
                        constant.length,
                        constant.buffer.len()
                    )));
                }
            }
        }
        let command_buffer = self.queue.new_command_buffer();
        for draw in draws {
            let pass = metal::RenderPassDescriptor::new();
            let attachment = pass.color_attachments().object_at(0).ok_or_else(|| {
                GpuError::Submission("guest draw pass has no colour attachment 0".to_owned())
            })?;
            attachment.set_texture(Some(draw.target.texture_ref()));
            attachment.set_load_action(metal::MTLLoadAction::Load);
            attachment.set_store_action(metal::MTLStoreAction::Store);
            let encoder = command_buffer.new_render_command_encoder(pass);
            encoder.set_render_pipeline_state(draw.pipeline.pipeline_ref());
            encoder.set_viewport(metal::MTLViewport {
                originX: draw.viewport.x,
                originY: draw.viewport.y,
                width: draw.viewport.width,
                height: draw.viewport.height,
                znear: draw.viewport.znear,
                zfar: draw.viewport.zfar,
            });
            encoder.set_scissor_rect(metal::MTLScissorRect {
                x: draw.scissor.x,
                y: draw.scissor.y,
                width: draw.scissor.width,
                height: draw.scissor.height,
            });
            encoder.set_vertex_buffer(1, Some(draw.vertex_buffer.buffer_ref()), draw.vertex_buffer_offset);
            let stride_floats = draw.stride_floats;
            encoder.set_vertex_bytes(
                2,
                std::mem::size_of::<u32>() as u64,
                (&stride_floats as *const u32).cast(),
            );
            for constant in draw.constants {
                match constant.stage {
                    MetalDrawStage::Vertex => encoder.set_vertex_buffer(
                        constant.index,
                        Some(constant.buffer.buffer_ref()),
                        constant.offset,
                    ),
                    MetalDrawStage::Fragment => encoder.set_fragment_buffer(
                        constant.index,
                        Some(constant.buffer.buffer_ref()),
                        constant.offset,
                    ),
                }
            }
            encoder.draw_primitives_instanced_base_instance(
                metal::MTLPrimitiveType::Triangle,
                u64::from(draw.start_vertex),
                u64::from(draw.vertex_count),
                u64::from(draw.instance_count),
                u64::from(draw.start_instance),
            );
            encoder.end_encoding();
        }
        let pending = Arc::clone(&self.pending);
        let last_error = Arc::clone(&self.last_error);
        let queue = self.queue.clone();
        pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let handler = block::ConcreteBlock::new(move |command_buffer: &metal::CommandBufferRef| {
            let status = MetalCommandStatus::from(command_buffer.status());
            if !status.is_completed() {
                if let Ok(mut guard) = last_error.lock() {
                    if guard.is_none() {
                        *guard = Some(format!(
                            "Metal guest draw command buffer did not complete: {status:?}"
                        ));
                    }
                }
            }
            pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            let _ = &queue;
        })
        .copy();
        command_buffer.add_completed_handler(&handler);
        command_buffer.commit();
        Ok(MetalSubmission {
            status: command_buffer.status().into(),
            committed: true,
        })
    }

    /// Enqueue a real shared-event signal on this Metal queue and return after commit. The
    /// completion handler only advances the fence when Metal reports `Completed`; a failed
    /// command buffer records an error and never invents a completion value. The handler keeps
    /// this queue and the fence alive until Metal has finished.
    pub fn signal_fence(
        self: &Arc<Self>,
        fence: &Arc<MetalFence>,
        value: u64,
    ) -> Result<MetalSubmission, GpuError> {
        let current = fence.completed_value();
        if value < current {
            return Err(GpuError::Synchronization(format!(
                "queue signal value {value} is lower than the completed value {current}"
            )));
        }
        if value == current {
            fence.signal_cpu(value)?;
            return Ok(MetalSubmission {
                status: MetalCommandStatus::Completed,
                committed: false,
            });
        }

        let command_buffer = self.queue.new_command_buffer();
        command_buffer.encode_signal_event(fence.event(), value);
        let fence = Arc::clone(fence);
        let queue = Arc::clone(self);
        let pending = Arc::clone(&self.pending);
        pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let handler = block::ConcreteBlock::new(move |command_buffer: &metal::CommandBufferRef| {
            let status = MetalCommandStatus::from(command_buffer.status());
            // Retire this buffer before publishing the fence. A guest that observes the new
            // fence value must not still see this completed buffer as pending work.
            pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            fence.mark_gpu_completed(value, status);
            // Keep the native queue alive until Metal has invoked this handler.
            let _ = &queue;
        })
        .copy();
        command_buffer.add_completed_handler(&handler);
        command_buffer.commit();
        Ok(MetalSubmission {
            status: command_buffer.status().into(),
            committed: true,
        })
    }

    /// Enqueue a real shared-event wait on this queue and return after commit. Metal orders this
    /// command buffer after every earlier submission on the same queue, and later submissions
    /// remain behind it. No host thread blocks and no fence value is fabricated.
    pub fn wait_fence(
        &self,
        fence: &Arc<MetalFence>,
        value: u64,
    ) -> Result<MetalSubmission, GpuError> {
        let current = fence.completed_value();
        if value <= current {
            return Ok(MetalSubmission {
                status: MetalCommandStatus::Completed,
                committed: false,
            });
        }
        let command_buffer = self.queue.new_command_buffer();
        command_buffer.encode_wait_for_event(fence.event(), value);
        let fence = Arc::clone(fence);
        let queue = self.queue.clone();
        let pending = Arc::clone(&self.pending);
        pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let handler = block::ConcreteBlock::new(move |command_buffer: &metal::CommandBufferRef| {
            let status = MetalCommandStatus::from(command_buffer.status());
            // The wait buffer is finished before any fence error is published, so a caller that
            // reacts to that error cannot still count this completed wait as pending work.
            pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            if status != MetalCommandStatus::Completed {
                fence.record_error(format!(
                    "Metal queue wait finished with status {} instead of Completed",
                    status.label()
                ));
            }
            let _ = &queue;
        })
        .copy();
        command_buffer.add_completed_handler(&handler);
        command_buffer.commit();
        Ok(MetalSubmission {
            status: command_buffer.status().into(),
            committed: true,
        })
    }
}

/// A real compiled Metal compute pipeline. The source identity is retained so diagnostics can
/// distinguish a cached pipeline from a fresh compiler result.
pub struct MetalComputePipeline {
    pipeline: metal::ComputePipelineState,
    entry: String,
    source: String,
}

impl std::fmt::Debug for MetalComputePipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetalComputePipeline")
            .field("entry", &self.entry)
            .field("source_len", &self.source.len())
            .finish()
    }
}

impl MetalComputePipeline {
    pub fn entry(&self) -> &str {
        &self.entry
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn max_total_threads_per_threadgroup(&self) -> u64 {
        self.pipeline.max_total_threads_per_threadgroup()
    }
}

/// Shader cache and compilation counters for diagnostics. Persistent counters describe the
/// on-disk artifact cache; the other counters describe this backend instance. The in-memory hot
/// cache is bounded and evicts least-recently-used pipelines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetalShaderStats {
    pub hot_hits: u64,
    pub misses: u64,
    pub source_compiles: u64,
    pub source_compile_ns: u64,
    pub pipeline_creates: u64,
    pub pipeline_create_ns: u64,
    pub hot_pipeline_entries: u64,
    pub hot_pipeline_bytes: u64,
    pub hot_cache_evictions: u64,
    pub archive_hits: u64,
    pub archive_misses: u64,
    pub archive_stores: u64,
    pub archive_store_failures: u64,
    pub archive_load_failures: u64,
    pub compile_failures: u64,
    pub async_jobs: u64,
    pub persistent: ShaderCacheStats,
}

#[derive(Default)]
struct ShaderCounters {
    hot_hits: u64,
    misses: u64,
    source_compiles: u64,
    source_compile_ns: u64,
    pipeline_creates: u64,
    pipeline_create_ns: u64,
    hot_cache_evictions: u64,
    archive_hits: u64,
    archive_misses: u64,
    archive_stores: u64,
    archive_store_failures: u64,
    archive_load_failures: u64,
    compile_failures: u64,
    async_jobs: u64,
}

#[cfg(not(test))]
const HOT_PIPELINE_MAX_ENTRIES: usize = 128;
#[cfg(test)]
const HOT_PIPELINE_MAX_ENTRIES: usize = 2;
const HOT_PIPELINE_MAX_BYTES: usize = 64 * 1024 * 1024;
const ASYNC_PENDING_MAX: u64 = 16;

fn pipeline_weight(pipeline: &MetalComputePipeline) -> usize {
    pipeline
        .source
        .len()
        .saturating_add(pipeline.entry.len())
        .saturating_add(256)
}

/// A small LRU for compiled pipelines. The byte budget counts source, entry and a fixed estimate;
/// native Metal pipeline allocation is additionally bounded by the entry cap.
#[derive(Default)]
struct HotShaderCache {
    entries: HashMap<ShaderCacheKey, Arc<MetalComputePipeline>>,
    order: VecDeque<ShaderCacheKey>,
    bytes: usize,
}

impl HotShaderCache {
    fn get(&mut self, key: &ShaderCacheKey) -> Option<Arc<MetalComputePipeline>> {
        let pipeline = Arc::clone(self.entries.get(key)?);
        if let Some(index) = self.order.iter().position(|value| value == key) {
            if let Some(value) = self.order.remove(index) {
                self.order.push_back(value);
            }
        }
        Some(pipeline)
    }

    fn insert(&mut self, key: ShaderCacheKey, pipeline: Arc<MetalComputePipeline>) -> u64 {
        let weight = pipeline_weight(&pipeline);
        if weight > HOT_PIPELINE_MAX_BYTES {
            return 0;
        }
        self.forget(&key);
        let mut evicted = 0_u64;
        while !self.entries.is_empty()
            && (self.entries.len() >= HOT_PIPELINE_MAX_ENTRIES
                || self.bytes.saturating_add(weight) > HOT_PIPELINE_MAX_BYTES)
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(pipeline_weight(&old));
                evicted = evicted.saturating_add(1);
            }
        }
        self.entries.insert(key, pipeline);
        self.order.push_back(key);
        self.bytes = self.bytes.saturating_add(weight);
        evicted
    }

    fn forget(&mut self, key: &ShaderCacheKey) {
        if let Some(old) = self.entries.remove(key) {
            self.bytes = self.bytes.saturating_sub(pipeline_weight(&old));
        }
        if let Some(index) = self.order.iter().position(|value| value == key) {
            self.order.remove(index);
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn bytes(&self) -> usize {
        self.bytes
    }

    /// Drop every hot pipeline entry and report the entry and estimated byte totals removed.
    /// The persistent source/artifact cache is not touched.
    fn clear(&mut self) -> (u64, u64) {
        let entries = self.entries.len() as u64;
        let bytes = self.bytes as u64;
        self.entries.clear();
        self.order.clear();
        self.bytes = 0;
        (entries, bytes)
    }
}

struct AsyncPendingGuard {
    pending: Arc<std::sync::atomic::AtomicU64>,
}

impl Drop for AsyncPendingGuard {
    fn drop(&mut self) {
        self.pending
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

enum ShaderSlotState {
    Pending,
    Ready(Arc<MetalComputePipeline>),
    Failed(String),
}

struct ShaderSlot {
    state: Mutex<ShaderSlotState>,
    ready: Condvar,
}

impl ShaderSlot {
    fn pending() -> Self {
        Self {
            state: Mutex::new(ShaderSlotState::Pending),
            ready: Condvar::new(),
        }
    }

    fn ready(pipeline: Arc<MetalComputePipeline>) -> Self {
        Self {
            state: Mutex::new(ShaderSlotState::Ready(pipeline)),
            ready: Condvar::new(),
        }
    }

    fn publish(&self, result: &Result<Arc<MetalComputePipeline>, GpuError>) {
        if let Ok(mut state) = self.state.lock() {
            *state = match result {
                Ok(pipeline) => ShaderSlotState::Ready(Arc::clone(pipeline)),
                Err(error) => ShaderSlotState::Failed(error.to_string()),
            };
            self.ready.notify_all();
        }
    }

    fn wait(&self) -> Result<Arc<MetalComputePipeline>, GpuError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| GpuError::Shader("the shader compile slot is poisoned".to_owned()))?;
        loop {
            match &*state {
                ShaderSlotState::Pending => {
                    state = self.ready.wait(state).map_err(|_| {
                        GpuError::Shader("the shader compile slot is poisoned".to_owned())
                    })?;
                }
                ShaderSlotState::Ready(pipeline) => return Ok(Arc::clone(pipeline)),
                ShaderSlotState::Failed(message) => {
                    return Err(GpuError::Shader(message.clone()));
                }
            }
        }
    }

    fn try_wait(&self) -> Option<Result<Arc<MetalComputePipeline>, GpuError>> {
        let state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => {
                return Some(Err(GpuError::Shader(
                    "the shader compile slot is poisoned".to_owned(),
                )))
            }
        };
        match &*state {
            ShaderSlotState::Pending => None,
            ShaderSlotState::Ready(pipeline) => Some(Ok(Arc::clone(pipeline))),
            ShaderSlotState::Failed(message) => Some(Err(GpuError::Shader(message.clone()))),
        }
    }
}

/// A non-blocking handle for one background shader compilation. `wait` blocks until the result
/// is published; `try_wait` returns `None` while the compiler is still running.
#[derive(Clone)]
pub struct ShaderCompileHandle {
    slot: Arc<ShaderSlot>,
}

impl ShaderCompileHandle {
    pub fn wait(&self) -> Result<Arc<MetalComputePipeline>, GpuError> {
        self.slot.wait()
    }

    pub fn try_wait(&self) -> Option<Result<Arc<MetalComputePipeline>, GpuError>> {
        self.slot.try_wait()
    }
}

struct CompilePermit {
    limiter: Arc<(Mutex<usize>, Condvar)>,
}

impl Drop for CompilePermit {
    fn drop(&mut self) {
        if let Ok(mut active) = self.limiter.0.lock() {
            *active = active.saturating_sub(1);
            self.limiter.1.notify_one();
        }
    }
}

/// Result of one real compute dispatch. `pixel` is the top-left RGBA8 texel read back from the
/// destination texture after Metal reports Completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetalComputeRun {
    pub status: MetalCommandStatus,
    pub pixel: [u8; 4],
}

/// The largest display list one submission accepts. The vertices and colours for every draw
/// live in reusable per-target Metal buffers, so this bounds the native storage and keeps a
/// malformed guest list from growing it without limit.
pub const MAX_RENDER_COMMANDS_PER_SUBMIT: usize = 4096;

/// One ordered command in a Metal render display list. A clear starts a new load pass over the
/// target; a draw preserves the pixels already in it. Commands run in list order inside one
/// native command buffer, so later commands overwrite earlier ones exactly as recorded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MetalRenderCommand {
    Clear {
        color: Rgba8,
    },
    DrawTriangle {
        vertices_ndc: [[f32; 2]; 3],
        color: Rgba8,
    },
}

/// One completed offscreen render pass: the real command-buffer status, the number of draws
/// submitted, and the RGBA8 pixels read back from the shared render target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetalFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub status: MetalCommandStatus,
    pub draws: u32,
}

/// Metadata for one completed frame whose pixels were written into a caller-owned buffer by
/// [`MetalFrameRenderer::wait_into`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetalFrameInfo {
    pub width: u32,
    pub height: u32,
    pub status: MetalCommandStatus,
    pub draws: u32,
}

/// Cumulative facts from one reusable offscreen frame renderer. Allocation counts are actual
/// native resources owned by the renderer, not estimates. Timing values cover CPU-side submit,
/// wait and readback phases plus real command-buffer GPU execution time read through
/// `MTLCommandBuffer.GPUStartTime` and `GPUEndTime` when Metal reports valid values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetalFrameRendererStats {
    pub frames: u64,
    pub target_allocations: u64,
    pub buffer_allocations: u64,
    pub queue_allocations: u64,
    pub render_pass_allocations: u64,
    pub submissions: u64,
    pub waits: u64,
    pub readbacks: u64,
    pub readback_allocations: u64,
    pub readback_reuses: u64,
    pub submit_ns: u64,
    pub wait_ns: u64,
    pub readback_ns: u64,
    pub gpu_time_ns: u64,
    pub gpu_timed_frames: u64,
}

impl MetalFrameRendererStats {
    /// True because GPU execution time is read from the completed command buffer through
    /// Objective-C selectors (`GPUStartTime` and `GPUEndTime`). Individual frames can still
    /// report no timestamp if Metal returns invalid values; CPU wait time is never used as a
    /// substitute for GPU time.
    pub const GPU_EXECUTION_TIMESTAMPS_AVAILABLE: bool = true;
}

struct PendingMetalFrame {
    command_buffer: metal::CommandBuffer,
    target_index: usize,
    draws: u32,
}

const INITIAL_BUFFER_DRAWS: usize = 16;

/// One target and its reusable per-target command buffers. `initialized` records whether any
/// command has defined the target's contents; a leading draw on a fresh target clears to opaque
/// black first so its result is deterministic instead of reading undefined texels.
struct RenderTargetSlot {
    texture: MetalTexture,
    position_buffer: MetalBuffer,
    colour_buffer: MetalBuffer,
    capacity_draws: usize,
    initialized: bool,
}

/// A reusable offscreen frame path over the backend's one Metal device. It owns one command
/// queue, one RGBA8 target and a vertex/colour buffer pair per target, plus the cached render
/// pipeline. [`Self::new`] has one target and one frame in flight, matching the original
/// renderer. [`Self::new_swapchain`] owns two or three target/buffer slots so several display
/// lists can be submitted before an earlier one is waited on. A target and its buffers are
/// reused only after their frame has completed.
pub struct MetalFrameRenderer {
    /// Retained so the `MTLDevice` cannot be released before the renderer's native resources.
    _backend: Arc<MetalBackend>,
    queue: MetalCommandQueue,
    slots: Vec<RenderTargetSlot>,
    next_target: usize,
    pipeline: Arc<MetalRenderPipeline>,
    width: u32,
    height: u32,
    pending: VecDeque<PendingMetalFrame>,
    render_pass: metal::RenderPassDescriptor,
    stats: MetalFrameRendererStats,
}

impl MetalFrame {
    /// How many read-back texels differ from `color`.
    pub fn pixels_other_than(&self, color: Rgba8) -> usize {
        let texel = [color.r, color.g, color.b, color.a];
        self.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| **pixel != texel)
            .count()
    }

    /// The RGBA8 texel at `x`, `y` read back from the GPU, or `None` outside the target.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = usize::try_from(y * self.width + x).ok()? * 4;
        Some([
            self.pixels[index],
            self.pixels[index + 1],
            self.pixels[index + 2],
            self.pixels[index + 3],
        ])
    }
}

/// One compiled render pipeline, cached for the life of the backend. The bring-up probe always
/// uses the same vertex passthrough and uniform-colour fragment stage.
struct MetalRenderPipeline {
    pipeline: metal::RenderPipelineState,
}

/// The bring-up triangle's shaders. Position arrives already in clip space from the caller, so
/// this is deliberately only a vertex passthrough and a uniform colour fragment stage.
const TRIANGLE_MSL: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct VertexOut {
    float4 position [[position]];
};

vertex VertexOut triangle_vertex(const device float2 *positions [[buffer(0)]], uint vertex_id [[vertex_id]]) {
    VertexOut out;
    out.position = float4(positions[vertex_id], 0.0, 1.0);
    return out;
}

fragment float4 triangle_fragment(constant float4 &color [[buffer(0)]]) {
    return color;
}
"#;

const PRESENT_TEXTURE_MSL: &str = r#"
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
    // Metal texture coordinates start at the top-left; clip space Y starts at the bottom-left.
    out.uv = float2((p.x + 1.0) * 0.5, 1.0 - (p.y + 1.0) * 0.5);
    return out;
}

fragment float4 present_fragment(PresentOut in [[stage_in]],
                                 texture2d<float> image [[texture(0)]],
                                 sampler samp [[sampler(0)]]) {
    return image.sample(samp, in.uv);
}

fragment float4 present_over_fragment(PresentOut in [[stage_in]],
                                      texture2d<float> image [[texture(0)]],
                                      sampler samp [[sampler(0)]]) {
    // The overlay plane carries premultiplied colour, so the one/one-minus-source-alpha
    // blend state on this pipeline composites it directly over the plane below.
    return image.sample(samp, in.uv);
}
"#;

struct MetalPresentPipeline {
    pipeline: metal::RenderPipelineState,
    over_pipeline: metal::RenderPipelineState,
    sampler: metal::SamplerState,
}

/// The engine's genuine Metal device. It is created once through [`MetalBackend::initialize`] and
/// retained for the lifetime of the process that uses it.
pub struct MetalBackend {
    device: metal::Device,
    device_identity: ShaderDeviceIdentity,
    shader_cache: Mutex<HotShaderCache>,
    shader_slots: Mutex<HashMap<ShaderCacheKey, Arc<ShaderSlot>>>,
    persistent_shader_cache: Option<Arc<ShaderCache>>,
    shader_counters: Mutex<ShaderCounters>,
    shader_cache_error: Option<String>,
    compile_limiter: Arc<(Mutex<usize>, Condvar)>,
    async_pending: Arc<std::sync::atomic::AtomicU64>,
    render_cache: Mutex<Option<Arc<MetalRenderPipeline>>>,
    render_pipeline_compiles: std::sync::atomic::AtomicU64,
    present_cache: Mutex<Option<Arc<MetalPresentPipeline>>>,
}

impl MetalBackend {
    /// Create the backend from the system's default Metal device. The persistent shader cache is
    /// optional: a cache setup failure leaves the Metal path fully usable in memory.
    pub fn initialize() -> Result<Self, GpuError> {
        let (cache, error) = match ShaderCache::open(ShaderCacheConfig::default_engine()) {
            Ok(cache) => (Some(Arc::new(cache)), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self::build(metal::Device::system_default(), cache, error)
    }

    /// Create a backend with a specific persistent cache. Tests and tools use a temporary
    /// directory here; the engine default is [`ShaderCacheConfig::default_engine`].
    pub fn initialize_with_shader_cache(config: ShaderCacheConfig) -> Result<Self, GpuError> {
        let cache = ShaderCache::open(config)
            .map_err(|error| GpuError::Resource(format!("shader cache: {error}")))?;
        Self::build(metal::Device::system_default(), Some(Arc::new(cache)), None)
    }

    /// Create a backend with no disk cache. This is the isolated test path.
    pub fn initialize_in_memory() -> Result<Self, GpuError> {
        Self::build(metal::Device::system_default(), None, None)
    }

    #[cfg(test)]
    fn from_device(device: Option<metal::Device>) -> Result<Self, GpuError> {
        Self::build(device, None, None)
    }

    fn build(
        device: Option<metal::Device>,
        persistent_shader_cache: Option<Arc<ShaderCache>>,
        shader_cache_error: Option<String>,
    ) -> Result<Self, GpuError> {
        let device = device.ok_or_else(|| {
            GpuError::Unavailable(
                "Metal has no system default device; no native GPU backend can be created"
                    .to_owned(),
            )
        })?;
        let info = MetalInfo {
            name: device.name().to_owned(),
            unified_memory: device.has_unified_memory(),
            low_power: device.is_low_power(),
            removable: device.is_removable(),
            headless: device.is_headless(),
            max_buffer_length: device.max_buffer_length(),
            recommended_max_working_set_size: device.recommended_max_working_set_size(),
        };
        let device_identity = ShaderDeviceIdentity {
            registry_id: device.registry_id(),
            name: info.name.clone(),
            unified_memory: info.unified_memory,
            max_buffer_length: info.max_buffer_length,
        };
        Ok(Self {
            device,
            device_identity,
            shader_cache: Mutex::new(HotShaderCache::default()),
            shader_slots: Mutex::new(HashMap::new()),
            persistent_shader_cache,
            shader_counters: Mutex::new(ShaderCounters::default()),
            shader_cache_error,
            compile_limiter: Arc::new((Mutex::new(0), Condvar::new())),
            async_pending: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            render_cache: Mutex::new(None),
            render_pipeline_compiles: std::sync::atomic::AtomicU64::new(0),
            present_cache: Mutex::new(None),
        })
    }

    pub fn shader_cache_error(&self) -> Option<&str> {
        self.shader_cache_error.as_deref()
    }

    /// The validated persistent artifact cache, when it opened successfully. The current macOS
    /// binary-archive writer is disabled because it crashes this host at process exit; callers may
    /// use this cache for translated source artifacts until the Metal archive path is safe.
    pub fn persistent_shader_cache(&self) -> Option<&Arc<ShaderCache>> {
        self.persistent_shader_cache.as_ref()
    }

    pub fn shader_cache_stats(&self) -> MetalShaderStats {
        let counters = self
            .shader_counters
            .lock()
            .map(|counters| ShaderCounters {
                hot_hits: counters.hot_hits,
                misses: counters.misses,
                source_compiles: counters.source_compiles,
                source_compile_ns: counters.source_compile_ns,
                pipeline_creates: counters.pipeline_creates,
                pipeline_create_ns: counters.pipeline_create_ns,
                hot_cache_evictions: counters.hot_cache_evictions,
                archive_hits: counters.archive_hits,
                archive_misses: counters.archive_misses,
                archive_stores: counters.archive_stores,
                archive_store_failures: counters.archive_store_failures,
                archive_load_failures: counters.archive_load_failures,
                compile_failures: counters.compile_failures,
                async_jobs: counters.async_jobs,
            })
            .unwrap_or_default();
        let (hot_pipeline_entries, hot_pipeline_bytes) = self
            .shader_cache
            .lock()
            .map(|cache| (cache.len() as u64, cache.bytes() as u64))
            .unwrap_or_default();
        MetalShaderStats {
            hot_hits: counters.hot_hits,
            misses: counters.misses,
            source_compiles: counters.source_compiles,
            source_compile_ns: counters.source_compile_ns,
            pipeline_creates: counters.pipeline_creates,
            pipeline_create_ns: counters.pipeline_create_ns,
            hot_pipeline_entries,
            hot_pipeline_bytes,
            hot_cache_evictions: counters.hot_cache_evictions,
            archive_hits: counters.archive_hits,
            archive_misses: counters.archive_misses,
            archive_stores: counters.archive_stores,
            archive_store_failures: counters.archive_store_failures,
            archive_load_failures: counters.archive_load_failures,
            compile_failures: counters.compile_failures,
            async_jobs: counters.async_jobs,
            persistent: self
                .persistent_shader_cache
                .as_ref()
                .map(|cache| cache.stats())
                .unwrap_or_default(),
        }
    }

    pub fn pipeline_compile_count(&self) -> u64 {
        self.shader_cache_stats().source_compiles
    }

    /// Drop cached hot compute pipelines when macOS reports memory pressure. Returns the number
    /// of entries and estimated bytes removed. In-flight compilations finish normally; only the
    /// idle hot cache is trimmed. The persistent archive cache stays bounded and is not cleared.
    pub fn trim_hot_shader_cache_for_pressure(&self) -> (u64, u64) {
        self.shader_cache
            .lock()
            .map(|mut cache| cache.clear())
            .unwrap_or((0, 0))
    }

    /// Compile one real `MTLRenderPipelineState` from guest-lowered MSL for an RGBA8 colour
    /// attachment. Both entry points must exist in the single library; a compile or link
    /// failure is returned as a shader error, never replaced by a placeholder pipeline.
    pub fn compile_guest_render_pipeline(
        &self,
        source: &str,
        vertex_entry: &str,
        fragment_entry: &str,
        blend: MetalDrawBlend,
    ) -> Result<MetalGuestRenderPipeline, GpuError> {
        fn blend_factor(value: u32) -> Result<metal::MTLBlendFactor, GpuError> {
            Ok(match value {
                1 => metal::MTLBlendFactor::Zero,
                2 => metal::MTLBlendFactor::One,
                3 => metal::MTLBlendFactor::SourceColor,
                4 => metal::MTLBlendFactor::OneMinusSourceColor,
                5 => metal::MTLBlendFactor::SourceAlpha,
                6 => metal::MTLBlendFactor::OneMinusSourceAlpha,
                7 => metal::MTLBlendFactor::DestinationAlpha,
                8 => metal::MTLBlendFactor::OneMinusDestinationAlpha,
                9 => metal::MTLBlendFactor::DestinationColor,
                10 => metal::MTLBlendFactor::OneMinusDestinationColor,
                11 => metal::MTLBlendFactor::SourceAlphaSaturated,
                16 => metal::MTLBlendFactor::Source1Color,
                17 => metal::MTLBlendFactor::OneMinusSource1Color,
                18 => metal::MTLBlendFactor::Source1Alpha,
                19 => metal::MTLBlendFactor::OneMinusSource1Alpha,
                other => {
                    return Err(GpuError::Shader(format!(
                        "unsupported D3D12 blend factor {other}"
                    )))
                }
            })
        }
        fn blend_operation(value: u32) -> Result<metal::MTLBlendOperation, GpuError> {
            Ok(match value {
                1 => metal::MTLBlendOperation::Add,
                2 => metal::MTLBlendOperation::Subtract,
                3 => metal::MTLBlendOperation::ReverseSubtract,
                4 => metal::MTLBlendOperation::Min,
                5 => metal::MTLBlendOperation::Max,
                other => {
                    return Err(GpuError::Shader(format!(
                        "unsupported D3D12 blend operation {other}"
                    )))
                }
            })
        }
        let options = metal::CompileOptions::new();
        let library = self
            .device
            .new_library_with_source(source, &options)
            .map_err(|error| {
                GpuError::Shader(format!("Metal rejected the lowered shader pair: {error}"))
            })?;
        let vertex = library.get_function(vertex_entry, None).map_err(|error| {
            GpuError::Shader(format!("no lowered vertex entry {vertex_entry}: {error}"))
        })?;
        let fragment = library.get_function(fragment_entry, None).map_err(|error| {
            GpuError::Shader(format!("no lowered fragment entry {fragment_entry}: {error}"))
        })?;
        let descriptor = metal::RenderPipelineDescriptor::new();
        descriptor.set_vertex_function(Some(&vertex));
        descriptor.set_fragment_function(Some(&fragment));
        let attachment = descriptor.color_attachments().object_at(0).ok_or_else(|| {
            GpuError::Shader("the lowered pipeline has no colour attachment 0".to_owned())
        })?;
        let pixel_format = metal::MTLPixelFormat::RGBA8Unorm;
        attachment.set_pixel_format(pixel_format);
        if blend.enabled {
            attachment.set_blending_enabled(true);
            attachment.set_source_rgb_blend_factor(blend_factor(blend.source_rgb)?);
            attachment.set_destination_rgb_blend_factor(blend_factor(blend.destination_rgb)?);
            attachment.set_rgb_blend_operation(blend_operation(blend.operation_rgb)?);
            attachment.set_source_alpha_blend_factor(blend_factor(blend.source_alpha)?);
            attachment
                .set_destination_alpha_blend_factor(blend_factor(blend.destination_alpha)?);
            attachment.set_alpha_blend_operation(blend_operation(blend.operation_alpha)?);
        }
        let pipeline = self
            .device
            .new_render_pipeline_state(&descriptor)
            .map_err(|error| {
                GpuError::Shader(format!(
                    "Metal could not create the lowered render pipeline: {error}"
                ))
            })?;
        Ok(MetalGuestRenderPipeline {
            pipeline,
            pixel_format,
        })
    }

    /// How many times this backend actually compiled the bring-up render pipeline. A second
    /// render with the same shaders must not increase it.
    pub fn render_pipeline_compiles(&self) -> u64 {
        self.render_pipeline_compiles
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Compile the bring-up render pipeline once per backend and reuse it. The cache stores the
    /// real `MTLRenderPipelineState`; a compiler failure is returned, never a placeholder.
    fn render_pipeline(&self) -> Result<Arc<MetalRenderPipeline>, GpuError> {
        {
            let cache = self
                .render_cache
                .lock()
                .map_err(|_| GpuError::Shader("the Metal render cache is poisoned".to_owned()))?;
            if let Some(pipeline) = cache.as_ref() {
                return Ok(Arc::clone(pipeline));
            }
        }
        let options = metal::CompileOptions::new();
        let library = self
            .device
            .new_library_with_source(TRIANGLE_MSL, &options)
            .map_err(|error| {
                GpuError::Shader(format!("Metal rejected the triangle shader: {error}"))
            })?;
        let vertex = library
            .get_function("triangle_vertex", None)
            .map_err(|error| GpuError::Shader(format!("no triangle_vertex function: {error}")))?;
        let fragment = library
            .get_function("triangle_fragment", None)
            .map_err(|error| GpuError::Shader(format!("no triangle_fragment function: {error}")))?;
        let descriptor = metal::RenderPipelineDescriptor::new();
        descriptor.set_vertex_function(Some(&vertex));
        descriptor.set_fragment_function(Some(&fragment));
        let attachment = descriptor.color_attachments().object_at(0).ok_or_else(|| {
            GpuError::Shader("the render pipeline has no colour attachment 0".to_owned())
        })?;
        attachment.set_pixel_format(metal::MTLPixelFormat::RGBA8Unorm);
        let pipeline = Arc::new(MetalRenderPipeline {
            pipeline: self
                .device
                .new_render_pipeline_state(&descriptor)
                .map_err(|error| {
                    GpuError::Shader(format!(
                        "Metal could not create the render pipeline: {error}"
                    ))
                })?,
        });
        self.render_pipeline_compiles
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut cache = self
            .render_cache
            .lock()
            .map_err(|_| GpuError::Shader("the Metal render cache is poisoned".to_owned()))?;
        if let Some(existing) = cache.as_ref() {
            return Ok(Arc::clone(existing));
        }
        *cache = Some(Arc::clone(&pipeline));
        Ok(pipeline)
    }

    /// Compile the full-screen presentation pipeline once per backend. The fragment shader
    /// samples any supported colour texture directly, so a guest render target does not need a
    /// CPU-side format conversion before display.
    fn present_pipeline(&self) -> Result<Arc<MetalPresentPipeline>, GpuError> {
        {
            let cache = self
                .present_cache
                .lock()
                .map_err(|_| GpuError::Shader("the Metal present cache is poisoned".to_owned()))?;
            if let Some(pipeline) = cache.as_ref() {
                return Ok(Arc::clone(pipeline));
            }
        }
        let options = metal::CompileOptions::new();
        let library = self
            .device
            .new_library_with_source(PRESENT_TEXTURE_MSL, &options)
            .map_err(|error| {
                GpuError::Shader(format!("Metal rejected the present shader: {error}"))
            })?;
        let vertex = library
            .get_function("present_vertex", None)
            .map_err(|error| GpuError::Shader(format!("missing present_vertex: {error}")))?;
        let fragment = library
            .get_function("present_fragment", None)
            .map_err(|error| GpuError::Shader(format!("missing present_fragment: {error}")))?;
        let over_fragment = library
            .get_function("present_over_fragment", None)
            .map_err(|error| GpuError::Shader(format!("missing present_over_fragment: {error}")))?;
        let descriptor = metal::RenderPipelineDescriptor::new();
        descriptor.set_vertex_function(Some(&vertex));
        descriptor.set_fragment_function(Some(&fragment));
        let attachment = descriptor.color_attachments().object_at(0).ok_or_else(|| {
            GpuError::Shader("present pipeline has no colour attachment 0".to_owned())
        })?;
        attachment.set_pixel_format(metal::MTLPixelFormat::RGBA8Unorm);
        let pipeline_state = self
            .device
            .new_render_pipeline_state(&descriptor)
            .map_err(|error| GpuError::Shader(format!("present pipeline failed: {error}")))?;
        let over_descriptor = metal::RenderPipelineDescriptor::new();
        over_descriptor.set_vertex_function(Some(&vertex));
        over_descriptor.set_fragment_function(Some(&over_fragment));
        let over_attachment = over_descriptor
            .color_attachments()
            .object_at(0)
            .ok_or_else(|| {
                GpuError::Shader("present overlay pipeline has no colour attachment 0".to_owned())
            })?;
        over_attachment.set_pixel_format(metal::MTLPixelFormat::RGBA8Unorm);
        over_attachment.set_blending_enabled(true);
        over_attachment.set_source_rgb_blend_factor(metal::MTLBlendFactor::One);
        over_attachment
            .set_destination_rgb_blend_factor(metal::MTLBlendFactor::OneMinusSourceAlpha);
        over_attachment.set_source_alpha_blend_factor(metal::MTLBlendFactor::One);
        over_attachment
            .set_destination_alpha_blend_factor(metal::MTLBlendFactor::OneMinusSourceAlpha);
        let over_pipeline_state = self
            .device
            .new_render_pipeline_state(&over_descriptor)
            .map_err(|error| {
                GpuError::Shader(format!("present overlay pipeline failed: {error}"))
            })?;
        let sampler_descriptor = metal::SamplerDescriptor::new();
        sampler_descriptor.set_min_filter(metal::MTLSamplerMinMagFilter::Linear);
        sampler_descriptor.set_mag_filter(metal::MTLSamplerMinMagFilter::Linear);
        sampler_descriptor.set_address_mode_s(metal::MTLSamplerAddressMode::ClampToEdge);
        sampler_descriptor.set_address_mode_t(metal::MTLSamplerAddressMode::ClampToEdge);
        sampler_descriptor.set_address_mode_r(metal::MTLSamplerAddressMode::ClampToEdge);
        let sampler = self.device.new_sampler(&sampler_descriptor);
        let pipeline = Arc::new(MetalPresentPipeline {
            pipeline: pipeline_state,
            over_pipeline: over_pipeline_state,
            sampler,
        });
        let mut cache = self
            .present_cache
            .lock()
            .map_err(|_| GpuError::Shader("the Metal present cache is poisoned".to_owned()))?;
        if let Some(existing) = cache.as_ref() {
            return Ok(Arc::clone(existing));
        }
        *cache = Some(Arc::clone(&pipeline));
        Ok(pipeline)
    }

    /// Present one sampled texture into a shared RGBA8 offscreen drawable on `queue`, wait for
    /// Metal completion and return the real pixels plus a checksum. This is the headless form of
    /// the presentation pass; it validates geometry and format before any Metal work is encoded.
    pub fn present_texture_offscreen(
        &self,
        queue: &MetalCommandQueue,
        source: &MetalTexture,
    ) -> Result<MetalPresentedFrame, GpuError> {
        self.present_planes_offscreen(queue, source, None)
    }

    /// Present a base plane with a second plane drawn over it. The overlay uses premultiplied
    /// alpha (one over one-minus-source-alpha) and may name a fractional placement rectangle
    /// `[left, top, right, bottom]`; it fills the drawable when the placement is `None`.
    pub fn present_two_planes_offscreen(
        &self,
        queue: &MetalCommandQueue,
        first: &MetalTexture,
        second: &MetalTexture,
        placement: Option<[f32; 4]>,
    ) -> Result<MetalPresentedFrame, GpuError> {
        self.present_planes_offscreen(queue, first, Some((second, placement)))
    }

    fn present_planes_offscreen(
        &self,
        queue: &MetalCommandQueue,
        first: &MetalTexture,
        second: Option<(&MetalTexture, Option<[f32; 4]>)>,
    ) -> Result<MetalPresentedFrame, GpuError> {
        if !first.supports_presentation() {
            return Err(GpuError::Resource(format!(
                "texture {}x{}x{} array={} samples={} format={:?} cannot be presented",
                first.width(),
                first.height(),
                first.depth(),
                first.array_length(),
                first.sample_count(),
                first.pixel_format()
            )));
        }
        if let Some((overlay, placement)) = second {
            if !overlay.supports_presentation() {
                return Err(GpuError::Resource(format!(
                    "overlay texture {}x{}x{} array={} samples={} format={:?} cannot be presented",
                    overlay.width(),
                    overlay.height(),
                    overlay.depth(),
                    overlay.array_length(),
                    overlay.sample_count(),
                    overlay.pixel_format()
                )));
            }
            if let Some([left, top, right, bottom]) = placement {
                let valid = [left, top, right, bottom]
                    .iter()
                    .all(|value| value.is_finite())
                    && (0.0..=1.0).contains(&left)
                    && (0.0..=1.0).contains(&top)
                    && (0.0..=1.0).contains(&right)
                    && (0.0..=1.0).contains(&bottom)
                    && left < right
                    && top < bottom;
                if !valid {
                    return Err(GpuError::Resource(format!(
                        "overlay placement ({left},{top},{right},{bottom}) is not a valid fractional rectangle"
                    )));
                }
            }
        }
        let width = first.width();
        let height = first.height();
        let target = self.allocate_texture(&MetalTextureSpec {
            texture_type: MetalTextureType::D2,
            width,
            height,
            depth: 1,
            mip_levels: 1,
            array_length: 1,
            sample_count: 1,
            pixel_format: metal::MTLPixelFormat::RGBA8Unorm,
            storage: MetalResourceStorage::Shared,
            render_target: true,
            shader_write: false,
        })?;
        let pipeline = self.present_pipeline()?;
        let pass = metal::RenderPassDescriptor::new();
        let attachment = pass.color_attachments().object_at(0).ok_or_else(|| {
            GpuError::Submission("present pass has no colour attachment 0".to_owned())
        })?;
        attachment.set_texture(Some(target.texture_ref()));
        attachment.set_load_action(metal::MTLLoadAction::Clear);
        attachment.set_store_action(metal::MTLStoreAction::Store);
        attachment.set_clear_color(metal::MTLClearColor::new(0.0, 0.0, 0.0, 1.0));
        let command_buffer = queue.raw().new_command_buffer();
        let encoder = command_buffer.new_render_command_encoder(pass);
        encoder.set_render_pipeline_state(&pipeline.pipeline);
        encoder.set_fragment_texture(0, Some(first.texture_ref()));
        encoder.set_fragment_sampler_state(0, Some(&pipeline.sampler));
        encoder.draw_primitives(metal::MTLPrimitiveType::Triangle, 0, 3);
        if let Some((overlay, placement)) = second {
            encoder.set_render_pipeline_state(&pipeline.over_pipeline);
            encoder.set_fragment_texture(0, Some(overlay.texture_ref()));
            encoder.set_fragment_sampler_state(0, Some(&pipeline.sampler));
            if let Some([left, top, right, bottom]) = placement {
                encoder.set_viewport(metal::MTLViewport {
                    originX: f64::from(left) * f64::from(width),
                    originY: f64::from(top) * f64::from(height),
                    width: f64::from(right - left) * f64::from(width),
                    height: f64::from(bottom - top) * f64::from(height),
                    znear: 0.0,
                    zfar: 1.0,
                });
            }
            encoder.draw_primitives(metal::MTLPrimitiveType::Triangle, 0, 3);
        }
        encoder.end_encoding();
        command_buffer.commit();
        command_buffer.wait_until_completed();
        let status = MetalCommandStatus::from(command_buffer.status());
        if !status.is_completed() {
            return Err(GpuError::Submission(format!(
                "the Metal presentation pass did not complete: {status:?}"
            )));
        }
        let mut pixels = vec![0_u8; crate::presenter::rgba8_byte_len(width, height)?];
        target.read_rgba8(&mut pixels)?;
        let checksum = pixels.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        let first_pixel = pixels
            .get(0..4)
            .and_then(|pixel| pixel.try_into().ok())
            .unwrap_or([0; 4]);
        Ok(MetalPresentedFrame {
            width,
            height,
            pixels,
            checksum,
            first_pixel,
        })
    }

    fn shader_identity(&self, source: &str, entry: &str) -> Result<ShaderIdentity, GpuError> {
        ShaderIdentity::new(
            source.as_bytes(),
            entry,
            ShaderStage::Compute,
            self.device_identity.clone(),
            "metal:msl3.1:metal-compute-pipeline:v2",
        )
        .map_err(|error| GpuError::Shader(format!("shader identity: {error}")))
    }

    fn note_shader(&self, update: impl FnOnce(&mut ShaderCounters)) {
        if let Ok(mut counters) = self.shader_counters.lock() {
            update(&mut counters);
        }
    }

    fn slot_for(&self, key: ShaderCacheKey) -> Result<(Arc<ShaderSlot>, bool), GpuError> {
        let mut slots = self
            .shader_slots
            .lock()
            .map_err(|_| GpuError::Shader("the Metal shader slot table is poisoned".to_owned()))?;
        if let Some(slot) = slots.get(&key) {
            return Ok((Arc::clone(slot), false));
        }
        let slot = Arc::new(ShaderSlot::pending());
        slots.insert(key, Arc::clone(&slot));
        Ok((slot, true))
    }

    fn remove_slot(&self, key: &ShaderCacheKey, slot: &Arc<ShaderSlot>) {
        if let Ok(mut slots) = self.shader_slots.lock() {
            if slots
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, slot))
            {
                slots.remove(key);
            }
        }
    }

    fn acquire_compile_permit(&self) -> Result<CompilePermit, GpuError> {
        let mut active =
            self.compile_limiter.0.lock().map_err(|_| {
                GpuError::Shader("the Metal compile limiter is poisoned".to_owned())
            })?;
        while *active >= 2 {
            active = self.compile_limiter.1.wait(active).map_err(|_| {
                GpuError::Shader("the Metal compile limiter is poisoned".to_owned())
            })?;
        }
        *active += 1;
        Ok(CompilePermit {
            limiter: Arc::clone(&self.compile_limiter),
        })
    }

    fn compile_keyed(
        &self,
        key: ShaderCacheKey,
        slot: &Arc<ShaderSlot>,
        source: &str,
        entry: &str,
    ) -> Result<Arc<MetalComputePipeline>, GpuError> {
        let result = match self.acquire_compile_permit() {
            Ok(_permit) => self.compile_fresh(source, entry),
            Err(error) => Err(error),
        };
        if let Ok(pipeline) = &result {
            let mut evicted = 0_u64;
            if let Ok(mut cache) = self.shader_cache.lock() {
                evicted = cache.insert(key, Arc::clone(pipeline));
            }
            if evicted != 0 {
                self.note_shader(|counters| {
                    counters.hot_cache_evictions =
                        counters.hot_cache_evictions.saturating_add(evicted);
                });
            }
        } else {
            self.note_shader(|counters| {
                counters.compile_failures = counters.compile_failures.saturating_add(1);
            });
        }
        slot.publish(&result);
        self.remove_slot(&key, slot);
        result
    }

    fn compile_fresh(
        &self,
        source: &str,
        entry: &str,
    ) -> Result<Arc<MetalComputePipeline>, GpuError> {
        let options = metal::CompileOptions::new();
        let source_started = Instant::now();
        let library = self
            .device
            .new_library_with_source(source, &options)
            .map_err(|error| {
                GpuError::Shader(format!(
                    "Metal compiler rejected shader entry {entry}: {error}"
                ))
            })?;
        let source_compile_ns = elapsed_ns(source_started);
        self.note_shader(|counters| {
            counters.source_compiles = counters.source_compiles.saturating_add(1);
            counters.source_compile_ns =
                counters.source_compile_ns.saturating_add(source_compile_ns);
        });
        let function = library.get_function(entry, None).map_err(|error| {
            GpuError::Shader(format!("Metal library has no function {entry}: {error}"))
        })?;
        let pipeline_started = Instant::now();
        let pipeline = self
            .device
            .new_compute_pipeline_state_with_function(&function)
            .map_err(|error| {
                GpuError::Shader(format!(
                    "Metal could not create a compute pipeline for {entry}: {error}"
                ))
            })?;
        let pipeline_create_ns = elapsed_ns(pipeline_started);
        self.note_shader(|counters| {
            counters.pipeline_creates = counters.pipeline_creates.saturating_add(1);
            counters.pipeline_create_ns = counters
                .pipeline_create_ns
                .saturating_add(pipeline_create_ns);
        });
        Ok(Arc::new(MetalComputePipeline {
            pipeline,
            entry: entry.to_owned(),
            source: source.to_owned(),
        }))
    }

    /// Compile one MSL source string with Apple's Metal compiler and build a real compute
    /// pipeline. The in-memory cache is keyed by the full shader identity; a compiler or pipeline
    /// failure is returned, never replaced by a placeholder pipeline.
    pub fn compile_compute_pipeline(
        &self,
        source: &str,
        entry: &str,
    ) -> Result<Arc<MetalComputePipeline>, GpuError> {
        if source.trim().is_empty() {
            return Err(GpuError::Shader("empty Metal shader source".to_owned()));
        }
        if entry.trim().is_empty() {
            return Err(GpuError::Shader("empty Metal entry point".to_owned()));
        }
        let identity = self.shader_identity(source, entry)?;
        let key = identity.key();
        if let Ok(mut cache) = self.shader_cache.lock() {
            if let Some(pipeline) = cache.get(&key) {
                self.note_shader(|counters| {
                    counters.hot_hits = counters.hot_hits.saturating_add(1);
                });
                return Ok(pipeline);
            }
        }
        self.note_shader(|counters| {
            counters.misses = counters.misses.saturating_add(1);
        });
        let (slot, is_new) = self.slot_for(key)?;
        if !is_new {
            return slot.wait();
        }
        // The first hot-cache check and this slot check are not atomic. A compiler can finish
        // between them, insert the hot result and remove its slot. Re-check the hot cache after
        // acquiring the slot so a late caller cannot start a duplicate compile.
        if let Ok(mut cache) = self.shader_cache.lock() {
            if let Some(pipeline) = cache.get(&key) {
                let result = Ok(pipeline);
                slot.publish(&result);
                self.remove_slot(&key, &slot);
                return result;
            }
        }
        self.compile_keyed(key, &slot, source, entry)
    }

    /// Start one shader compilation on a background thread. The call returns before Metal starts
    /// compiling; only two background/synchronous compilations may be active at once.
    pub fn compile_compute_pipeline_async(
        self: &Arc<Self>,
        source: String,
        entry: String,
    ) -> Result<ShaderCompileHandle, GpuError> {
        if source.trim().is_empty() {
            return Err(GpuError::Shader("empty Metal shader source".to_owned()));
        }
        if entry.trim().is_empty() {
            return Err(GpuError::Shader("empty Metal entry point".to_owned()));
        }
        let identity = self.shader_identity(&source, &entry)?;
        let key = identity.key();
        if let Ok(mut cache) = self.shader_cache.lock() {
            if let Some(pipeline) = cache.get(&key) {
                self.note_shader(|counters| {
                    counters.hot_hits = counters.hot_hits.saturating_add(1);
                });
                return Ok(ShaderCompileHandle {
                    slot: Arc::new(ShaderSlot::ready(pipeline)),
                });
            }
        }
        self.note_shader(|counters| {
            counters.misses = counters.misses.saturating_add(1);
        });
        let (slot, is_new) = self.slot_for(key)?;
        if is_new {
            // Same race as the synchronous path: the hot result may have appeared after the first
            // check but before the slot was created. Do not spawn a duplicate compiler thread.
            if let Ok(mut cache) = self.shader_cache.lock() {
                if let Some(pipeline) = cache.get(&key) {
                    let result = Ok(pipeline);
                    slot.publish(&result);
                    self.remove_slot(&key, &slot);
                    return Ok(ShaderCompileHandle { slot });
                }
            }
            if self
                .async_pending
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                >= ASYNC_PENDING_MAX
            {
                self.async_pending
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                let message =
                    format!("async shader queue is full ({ASYNC_PENDING_MAX} requests pending)");
                let result = Err(GpuError::Shader(message.clone()));
                slot.publish(&result);
                self.remove_slot(&key, &slot);
                return Err(GpuError::Shader(message));
            }
            let backend = Arc::clone(self);
            let worker_slot = Arc::clone(&slot);
            let pending = Arc::clone(&self.async_pending);
            let spawn = std::thread::Builder::new()
                .name("elvora-metal-shader".to_owned())
                .spawn(move || {
                    let _pending = AsyncPendingGuard { pending };
                    let _ = backend.compile_keyed(key, &worker_slot, &source, &entry);
                });
            if let Err(error) = spawn {
                let message = format!("could not start async shader worker: {error}");
                let result = Err(GpuError::Shader(message.clone()));
                slot.publish(&result);
                self.remove_slot(&key, &slot);
                return Err(GpuError::Shader(message));
            }
            self.note_shader(|counters| {
                counters.async_jobs = counters.async_jobs.saturating_add(1);
            });
        }
        Ok(ShaderCompileHandle { slot })
    }

    /// Dispatch a compiled compute pipeline over `width` x `height` threads with zero scalar
    /// coordinate offsets. This is the convenience form used by the standalone Metal tests; the
    /// Elvora probe uses [`Self::run_compute_image_copy_on`] with a real queue and explicit
    /// offsets.
    pub fn run_compute_image_copy(
        &self,
        pipeline: &MetalComputePipeline,
        source: &MetalTexture,
        destination: &MetalTexture,
        width: u32,
        height: u32,
    ) -> Result<MetalComputeRun, GpuError> {
        let queue = self.create_command_queue()?;
        self.run_compute_image_copy_on(
            &queue,
            pipeline,
            source,
            destination,
            (width, height),
            (0, 0),
        )
    }

    /// Dispatch the translated image-copy pipeline on an existing ARCANE command queue. The two
    /// bound textures are read/write RGBA8Unorm textures and `s5`/`s6` are the scalar tile offsets
    /// in the guest coordinate expression. Bounds are checked before submission; the command
    /// buffer is committed and waited on, and its real status is returned. `offsets` carries the
    /// guest `s5`/`s6` scalar values in that order.
    pub fn run_compute_image_copy_on(
        &self,
        queue: &MetalCommandQueue,
        pipeline: &MetalComputePipeline,
        source: &MetalTexture,
        destination: &MetalTexture,
        dispatch: (u32, u32),
        offsets: (u32, u32),
    ) -> Result<MetalComputeRun, GpuError> {
        let (width, height) = dispatch;
        let (s5, s6) = offsets;
        if width == 0 || height == 0 {
            return Err(GpuError::Submission(
                "compute dispatch dimensions must be non-zero".to_owned(),
            ));
        }
        if source.width() < width || source.height() < height {
            return Err(GpuError::Submission(format!(
                "source texture {}x{} is smaller than the {width}x{height} dispatch",
                source.width(),
                source.height()
            )));
        }
        if destination.width() < width || destination.height() < height {
            return Err(GpuError::Submission(format!(
                "destination texture {}x{} is smaller than the {width}x{height} dispatch",
                destination.width(),
                destination.height()
            )));
        }
        if source.pixel_format() != metal::MTLPixelFormat::RGBA8Unorm
            || destination.pixel_format() != metal::MTLPixelFormat::RGBA8Unorm
        {
            return Err(GpuError::Submission(
                "compute image copy requires RGBA8Unorm source and destination textures".to_owned(),
            ));
        }
        if !source.is_shared() || !destination.is_shared() {
            return Err(GpuError::Submission(
                "compute image copy requires shared textures for CPU upload and readback"
                    .to_owned(),
            ));
        }
        let offset_x = s5.checked_shl(3).ok_or_else(|| {
            GpuError::Submission("scalar s5 coordinate offset overflowed".to_owned())
        })?;
        let offset_y = s6.checked_shl(3).ok_or_else(|| {
            GpuError::Submission("scalar s6 coordinate offset overflowed".to_owned())
        })?;
        if offset_x
            .checked_add(width)
            .is_none_or(|end| end > source.width() || end > destination.width())
            || offset_y
                .checked_add(height)
                .is_none_or(|end| end > source.height() || end > destination.height())
        {
            return Err(GpuError::Submission(format!(
                "coordinate offset ({s5} << 3, {s6} << 3) with a {width}x{height} dispatch is outside the {}x{} source or {}x{} destination",
                source.width(),
                source.height(),
                destination.width(),
                destination.height()
            )));
        }

        let uniforms = self.allocate_buffer(8, MetalResourceStorage::Shared)?;
        let contents = uniforms
            .contents()
            .ok_or_else(|| {
                GpuError::Resource("shared uniform buffer has no CPU pointer".to_owned())
            })?
            .cast::<u32>();
        unsafe {
            contents.write(s5);
            contents.add(1).write(s6);
        }

        let command_buffer = queue.raw().new_command_buffer();
        let encoder = command_buffer.new_compute_command_encoder();
        encoder.set_compute_pipeline_state(&pipeline.pipeline);
        encoder.set_texture(0, Some(source.texture_ref()));
        encoder.set_texture(1, Some(destination.texture_ref()));
        encoder.set_buffer(0, Some(uniforms.buffer_ref()), 0);
        encoder.set_buffer(1, Some(uniforms.buffer_ref()), 4);
        encoder.dispatch_threads(
            metal::MTLSize::new(u64::from(width), u64::from(height), 1),
            metal::MTLSize::new(1, 1, 1),
        );
        encoder.end_encoding();
        command_buffer.commit();
        command_buffer.wait_until_completed();
        let status = MetalCommandStatus::from(command_buffer.status());
        if status != MetalCommandStatus::Completed {
            return Err(GpuError::Submission(format!(
                "compute command buffer finished with status {}",
                status.label()
            )));
        }
        let destination_width = destination.width();
        let destination_height = destination.height();
        let mut pixels = vec![
            0_u8;
            usize::try_from(destination_width)
                .ok()
                .and_then(|width| usize::try_from(destination_height)
                    .ok()
                    .and_then(|height| width.checked_mul(height)))
                .and_then(|pixels| pixels.checked_mul(4))
                .ok_or_else(|| GpuError::Submission(
                    "compute readback size overflowed".to_owned()
                ))?
        ];
        destination.read_rgba8(&mut pixels)?;
        let pixel = pixels
            .get(0..4)
            .ok_or_else(|| GpuError::Submission("compute readback returned no pixel".to_owned()))?;
        Ok(MetalComputeRun {
            status,
            pixel: [pixel[0], pixel[1], pixel[2], pixel[3]],
        })
    }

    /// The real Metal device. The D3D12.X device and every resource must use this object rather
    /// than creating a second graphics subsystem.
    pub fn device(&self) -> &metal::Device {
        &self.device
    }

    /// Read the device's name and capabilities at the point of use, so a display or GPU change is
    /// not hidden behind a cached copy.
    pub fn info(&self) -> MetalInfo {
        MetalInfo {
            name: self.device.name().to_owned(),
            unified_memory: self.device.has_unified_memory(),
            low_power: self.device.is_low_power(),
            removable: self.device.is_removable(),
            headless: self.device.is_headless(),
            max_buffer_length: self.device.max_buffer_length(),
            recommended_max_working_set_size: self.device.recommended_max_working_set_size(),
        }
    }

    /// Create a real `MTLCommandQueue` from this backend's existing system device. There is no
    /// second `MTLDevice`; each D3D12 queue maps to one native queue and preserves Metal's
    /// command-buffer ordering within that queue.
    pub fn create_command_queue(&self) -> Result<MetalCommandQueue, GpuError> {
        let queue = self.device.new_command_queue();
        Ok(MetalCommandQueue {
            queue,
            pending: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_error: Arc::new(std::sync::Mutex::new(None)),
        })
    }

    /// Create a real `MTLSharedEvent` for a D3D12 fence. A non-shared fence still uses the
    /// shared-event implementation locally; the flag is retained as guest-visible metadata and
    /// no cross-process handle is created here.
    pub fn create_fence(
        &self,
        initial_value: u64,
        shared: bool,
    ) -> Result<Arc<MetalFence>, GpuError> {
        let event = self.device.new_shared_event();
        event.set_signaled_value(initial_value);
        Ok(Arc::new(MetalFence {
            event,
            initial_value,
            shared,
            error: Mutex::new(None),
            waiters: Mutex::new(Vec::new()),
            wait_lock: Mutex::new(()),
            wait_condition: Condvar::new(),
        }))
    }

    /// Wrap caller-owned page-aligned memory in a no-copy shared `MTLBuffer`. This is how a
    /// guest range mapped from a shared backing file becomes a native GPU resource without a
    /// snapshot copy: Metal reads and writes the same physical pages as the guest. The caller
    /// must keep the mapping alive for the lifetime of the returned buffer.
    pub fn wrap_shared_buffer(
        &self,
        pointer: *mut std::ffi::c_void,
        length: u64,
    ) -> Result<MetalBuffer, GpuError> {
        let limit = self.device.max_buffer_length();
        if pointer.is_null() || length == 0 {
            return Err(GpuError::Resource(
                "a wrapped Metal buffer needs a non-null pointer and a non-zero length".to_owned(),
            ));
        }
        if length > limit {
            return Err(GpuError::Resource(format!(
                "wrapped buffer length {length} exceeds this Metal device's maximum {limit}"
            )));
        }
        let buffer = self.device.new_buffer_with_bytes_no_copy(
            pointer.cast_const(),
            length,
            metal::MTLResourceOptions::StorageModeShared,
            None,
        );
        let actual = buffer.length();
        if actual != length || buffer.gpu_address() == 0 || buffer.contents().is_null() {
            return Err(GpuError::Resource(format!(
                "Metal refused a no-copy {length}-byte buffer over the guest mapping (allocated {actual} bytes)"
            )));
        }
        Ok(MetalBuffer {
            buffer,
            storage: MetalResourceStorage::Shared,
        })
    }

    /// Allocate a real Metal buffer. A zero or over-device-size request is refused before Metal is
    /// called; a nil or short allocation is refused after it, so no caller receives a fake
    /// resource.
    pub fn allocate_buffer(
        &self,
        length: u64,
        storage: MetalResourceStorage,
    ) -> Result<MetalBuffer, GpuError> {
        let limit = self.device.max_buffer_length();
        if length == 0 {
            return Err(GpuError::Resource(
                "a Metal buffer cannot have zero length".to_owned(),
            ));
        }
        if length > limit {
            return Err(GpuError::Resource(format!(
                "buffer length {length} exceeds this Metal device's maximum {limit}"
            )));
        }
        let options = match storage {
            MetalResourceStorage::Private => metal::MTLResourceOptions::StorageModePrivate,
            MetalResourceStorage::Shared => metal::MTLResourceOptions::StorageModeShared,
        };
        let buffer = self.device.new_buffer(length, options);
        let actual = buffer.length();
        if actual == 0 || actual < length {
            return Err(GpuError::OutOfMemory(format!(
                "Metal could not allocate a {length}-byte buffer (allocated {actual} bytes)"
            )));
        }
        if buffer.gpu_address() == 0 {
            return Err(GpuError::Resource(
                "Metal returned a buffer without a GPU address".to_owned(),
            ));
        }
        if storage == MetalResourceStorage::Shared && buffer.contents().is_null() {
            return Err(GpuError::Resource(
                "Metal returned a shared buffer without CPU-visible contents".to_owned(),
            ));
        }
        Ok(MetalBuffer { buffer, storage })
    }

    /// Copy one whole buffer to another with a Metal blit command buffer on a private
    /// queue, and wait for it. Used for the CPU staging copies of the external spill path:
    /// GPU -> shared staging (readback) and shared staging -> GPU (restore).
    fn blit_copy_buffers(&self, from: &metal::BufferRef, to: &metal::BufferRef, length: u64) -> Result<(), GpuError> {
        if length == 0 || from.length() < length || to.length() < length {
            return Err(GpuError::Resource(
                "Metal blit copy is outside the source or destination buffer".to_owned(),
            ));
        }
        let queue = self.device.new_command_queue();
        let command_buffer = queue.new_command_buffer();
        let encoder = command_buffer.new_blit_command_encoder();
        encoder.copy_from_buffer(from, 0, to, 0, length);
        encoder.end_encoding();
        command_buffer.commit();
        command_buffer.wait_until_completed();
        match command_buffer.status() {
            metal::MTLCommandBufferStatus::Completed => Ok(()),
            status => Err(GpuError::Submission(format!(
                "Metal blit for the spill staging copy did not complete: {status:?}"
            ))),
        }
    }

    /// Read every byte of a Metal buffer into CPU memory. A shared buffer is copied from
    /// its CPU mapping; a private buffer is first copied by a Metal blit into a shared
    /// staging buffer, then read. This is the GPU readback step of the spill path.
    pub fn read_buffer_bytes(&self, buffer: &MetalBuffer) -> Result<Vec<u8>, GpuError> {
        let length = buffer.len();
        let size = usize::try_from(length)
            .map_err(|_| GpuError::Resource("Metal buffer is too large to read".to_owned()))?;
        let mut bytes = vec![0u8; size];
        if let Some(contents) = buffer.contents() {
            // SAFETY: `contents` is this live shared buffer's CPU mapping of `length` bytes.
            unsafe { std::ptr::copy_nonoverlapping(contents.cast::<u8>(), bytes.as_mut_ptr(), size) };
            return Ok(bytes);
        }
        let staging = self
            .device
            .new_buffer(length, metal::MTLResourceOptions::StorageModeShared);
        if staging.length() < length || staging.contents().is_null() {
            return Err(GpuError::Resource(
                "Metal could not make a shared staging buffer for spill readback".to_owned(),
            ));
        }
        self.blit_copy_buffers(&buffer.buffer, &staging, length)?;
        // SAFETY: the blit completed and `staging` is a live shared buffer of `length` bytes.
        unsafe { std::ptr::copy_nonoverlapping(staging.contents().cast::<u8>(), bytes.as_mut_ptr(), size) };
        Ok(bytes)
    }

    /// Make a Metal buffer from CPU bytes. A shared buffer is filled through its CPU
    /// mapping; a private buffer is filled by a Metal blit from a shared staging buffer.
    /// This is the GPU upload step of the restore path.
    pub fn allocate_buffer_with_bytes(
        &self,
        length: u64,
        storage: MetalResourceStorage,
        bytes: &[u8],
    ) -> Result<MetalBuffer, GpuError> {
        if bytes.len() as u64 != length {
            return Err(GpuError::Resource(format!(
                "Metal buffer upload has {} bytes for a {length}-byte buffer",
                bytes.len()
            )));
        }
        let buffer = self.allocate_buffer(length, storage)?;
        let size = usize::try_from(length)
            .map_err(|_| GpuError::Resource("Metal buffer is too large to upload".to_owned()))?;
        if let Some(contents) = buffer.contents() {
            // SAFETY: `contents` is this live shared buffer's mapping of `length` bytes.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), contents.cast::<u8>(), size) };
            return Ok(buffer);
        }
        let staging = self
            .device
            .new_buffer(length, metal::MTLResourceOptions::StorageModeShared);
        if staging.length() < length || staging.contents().is_null() {
            return Err(GpuError::Resource(
                "Metal could not make a shared staging buffer for spill upload".to_owned(),
            ));
        }
        // SAFETY: `staging` has a CPU mapping of `length` bytes and `bytes` has `length` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), staging.contents().cast::<u8>(), size) };
        self.blit_copy_buffers(&staging, &buffer.buffer, length)?;
        Ok(buffer)
    }

    /// Allocate a real Metal texture. The descriptor is validated before creation and every
    /// dimension is read back from the created object before it is returned.
    pub fn allocate_texture(&self, spec: &MetalTextureSpec) -> Result<MetalTexture, GpuError> {
        validate_texture(spec)?;

        let texture_type = match (spec.texture_type, spec.sample_count > 1) {
            (MetalTextureType::D1, _) => metal::MTLTextureType::D1,
            (MetalTextureType::D1Array, _) => metal::MTLTextureType::D1Array,
            (MetalTextureType::D3, _) => metal::MTLTextureType::D3,
            (MetalTextureType::D2Array, false) => metal::MTLTextureType::D2Array,
            (MetalTextureType::D2, false) => metal::MTLTextureType::D2,
            (MetalTextureType::D2Array, true) => metal::MTLTextureType::D2MultisampleArray,
            (MetalTextureType::D2, true) => metal::MTLTextureType::D2Multisample,
        };

        let descriptor = metal::TextureDescriptor::new();
        descriptor.set_texture_type(texture_type);
        descriptor.set_pixel_format(spec.pixel_format);
        descriptor.set_width(u64::from(spec.width));
        descriptor.set_height(u64::from(spec.height));
        descriptor.set_depth(if texture_type == metal::MTLTextureType::D3 {
            u64::from(spec.depth)
        } else {
            1
        });
        descriptor.set_mipmap_level_count(u64::from(spec.mip_levels));
        descriptor.set_sample_count(u64::from(spec.sample_count));
        descriptor.set_array_length(
            if matches!(
                texture_type,
                metal::MTLTextureType::D2Array
                    | metal::MTLTextureType::D2MultisampleArray
                    | metal::MTLTextureType::D1Array
            ) {
                u64::from(spec.array_length)
            } else {
                1
            },
        );
        descriptor.set_storage_mode(match spec.storage {
            MetalResourceStorage::Private => metal::MTLStorageMode::Private,
            MetalResourceStorage::Shared => metal::MTLStorageMode::Shared,
        });
        let mut usage = metal::MTLTextureUsage::ShaderRead;
        if spec.shader_write {
            usage |= metal::MTLTextureUsage::ShaderWrite;
        }
        if spec.render_target {
            usage |= metal::MTLTextureUsage::RenderTarget;
        }
        descriptor.set_usage(usage);

        let texture = self.device.new_texture(&descriptor);
        if texture.width() == 0 || texture.pixel_format() == metal::MTLPixelFormat::Invalid {
            return Err(GpuError::OutOfMemory(format!(
                "Metal could not allocate a {}x{}x{} texture with {:?}",
                spec.width, spec.height, spec.depth, spec.pixel_format
            )));
        }
        if texture.width() != u64::from(spec.width)
            || texture.height() != u64::from(spec.height)
            || (texture_type == metal::MTLTextureType::D3
                && texture.depth() != u64::from(spec.depth))
            || texture.mipmap_level_count() != u64::from(spec.mip_levels)
            || texture.sample_count() != u64::from(spec.sample_count)
            || texture.pixel_format() != spec.pixel_format
            || (matches!(
                texture_type,
                metal::MTLTextureType::D2Array
                    | metal::MTLTextureType::D2MultisampleArray
                    | metal::MTLTextureType::D1Array
            ) && texture.array_length() != u64::from(spec.array_length))
        {
            return Err(GpuError::Resource(format!(
                "Metal substituted a different texture than requested: {}x{}x{} mips={} array={} samples={} format={:?}",
                texture.width(),
                texture.height(),
                texture.depth(),
                texture.mipmap_level_count(),
                texture.array_length(),
                texture.sample_count(),
                texture.pixel_format()
            )));
        }
        Ok(MetalTexture {
            texture,
            storage: spec.storage,
            render_target: spec.render_target,
        })
    }

    /// Draw one triangle into a fresh shared RGBA8 render target with a real Metal render pass,
    /// wait for the command buffer and read every pixel back. This is a bring-up probe: it proves
    /// the engine can encode and complete a render pass on the GPU without a window, a swap chain
    /// or any title resource. It is not a presented frame.
    pub fn render_triangle(
        &self,
        width: u32,
        height: u32,
        background: Rgba8,
        vertices_ndc: [[f32; 2]; 3],
        color: Rgba8,
    ) -> Result<MetalFrame, GpuError> {
        self.render_commands(
            width,
            height,
            &[
                MetalRenderCommand::Clear { color: background },
                MetalRenderCommand::DrawTriangle {
                    vertices_ndc,
                    color,
                },
            ],
        )
    }

    /// Execute an ordered clear/draw display list in one real Metal command buffer on a fresh
    /// shared RGBA8 target, wait for completion and read the pixels back. This is the one-shot
    /// form of [`MetalFrameRenderer::render_commands`]; it owns no window or swap-chain drawable.
    pub fn render_commands(
        &self,
        width: u32,
        height: u32,
        commands: &[MetalRenderCommand],
    ) -> Result<MetalFrame, GpuError> {
        const MAX_DIMENSION: u32 = 16_384;
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(GpuError::InvalidSize(width, height));
        }
        let draws_needed = validate_render_commands(commands)?;
        let target = self.allocate_texture(&MetalTextureSpec {
            texture_type: MetalTextureType::D2,
            width,
            height,
            depth: 1,
            mip_levels: 1,
            array_length: 1,
            sample_count: 1,
            pixel_format: metal::MTLPixelFormat::RGBA8Unorm,
            storage: MetalResourceStorage::Shared,
            render_target: true,
            shader_write: false,
        })?;
        let pipeline = self.render_pipeline()?;
        let position_buffer = self.allocate_buffer(
            render_buffer_bytes(draws_needed.max(1), 24),
            MetalResourceStorage::Shared,
        )?;
        let colour_buffer = self.allocate_buffer(
            render_buffer_bytes(draws_needed.max(1), 16),
            MetalResourceStorage::Shared,
        )?;
        let queue = self.create_command_queue()?;
        prepare_render_commands(commands, draws_needed, &position_buffer, &colour_buffer)?;
        let draws = u32::try_from(draws_needed).map_err(|_| {
            GpuError::Submission(
                "the render command list has too many draws for one submit".to_owned(),
            )
        })?;
        let command_buffer = encode_render_commands(
            queue.raw(),
            &pipeline.pipeline,
            &target,
            false,
            &position_buffer,
            &colour_buffer,
            commands,
            None,
        )?;
        command_buffer.commit();
        command_buffer.wait_until_completed();
        let status = MetalCommandStatus::from(command_buffer.status());
        if !status.is_completed() {
            return Err(GpuError::Submission(format!(
                "the Metal command list did not complete: {status:?}"
            )));
        }

        let pixels_len = usize::try_from(width)
            .ok()
            .and_then(|width| {
                usize::try_from(height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(GpuError::InvalidSize(width, height))?;
        let mut pixels = vec![0u8; pixels_len];
        target.read_rgba8(&mut pixels)?;

        Ok(MetalFrame {
            width,
            height,
            pixels,
            status,
            draws,
        })
    }
}

impl MetalFrameRenderer {
    const MAX_DIMENSION: u32 = 16_384;

    /// Allocate the renderer's one queue, one target and the two shared buffers for that target.
    /// The backend's cached triangle pipeline is compiled here once and reused for every frame.
    /// One frame may be in flight, matching the original renderer behavior.
    pub fn new(backend: Arc<MetalBackend>, width: u32, height: u32) -> Result<Self, GpuError> {
        Self::new_with_targets(backend, width, height, 1)
    }

    /// Create a swap-chain-like ring of two or three shared RGBA8 targets, each with its own
    /// vertex and colour buffers, over the backend's one command queue and cached pipeline.
    /// Targets are reused only after their submitted frame completes.
    pub fn new_swapchain(
        backend: Arc<MetalBackend>,
        width: u32,
        height: u32,
        target_count: usize,
    ) -> Result<Self, GpuError> {
        if !(2..=3).contains(&target_count) {
            return Err(GpuError::Resource(format!(
                "a swap-chain renderer needs two or three targets, got {target_count}"
            )));
        }
        Self::new_with_targets(backend, width, height, target_count)
    }

    fn new_with_targets(
        backend: Arc<MetalBackend>,
        width: u32,
        height: u32,
        target_count: usize,
    ) -> Result<Self, GpuError> {
        if width == 0 || height == 0 || width > Self::MAX_DIMENSION || height > Self::MAX_DIMENSION
        {
            return Err(GpuError::InvalidSize(width, height));
        }
        let mut stats = MetalFrameRendererStats::default();
        let pipeline = backend.render_pipeline()?;
        let queue = backend.create_command_queue()?;
        stats.queue_allocations = stats.queue_allocations.saturating_add(1);
        let mut slots = Vec::with_capacity(target_count);
        for _ in 0..target_count {
            let texture = backend.allocate_texture(&MetalTextureSpec {
                texture_type: MetalTextureType::D2,
                width,
                height,
                depth: 1,
                mip_levels: 1,
                array_length: 1,
                sample_count: 1,
                pixel_format: metal::MTLPixelFormat::RGBA8Unorm,
                storage: MetalResourceStorage::Shared,
                render_target: true,
                shader_write: false,
            })?;
            stats.target_allocations = stats.target_allocations.saturating_add(1);
            let position_buffer = backend.allocate_buffer(
                render_buffer_bytes(INITIAL_BUFFER_DRAWS, 24),
                MetalResourceStorage::Shared,
            )?;
            stats.buffer_allocations = stats.buffer_allocations.saturating_add(1);
            let colour_buffer = backend.allocate_buffer(
                render_buffer_bytes(INITIAL_BUFFER_DRAWS, 16),
                MetalResourceStorage::Shared,
            )?;
            stats.buffer_allocations = stats.buffer_allocations.saturating_add(1);
            slots.push(RenderTargetSlot {
                texture,
                position_buffer,
                colour_buffer,
                capacity_draws: INITIAL_BUFFER_DRAWS,
                initialized: false,
            });
        }
        let render_pass =
            objc::rc::autoreleasepool(|| metal::RenderPassDescriptor::new().to_owned());
        stats.render_pass_allocations = stats.render_pass_allocations.saturating_add(1);
        Ok(Self {
            _backend: backend,
            queue,
            slots,
            next_target: 0,
            pipeline,
            width,
            height,
            pending: VecDeque::with_capacity(target_count),
            render_pass,
            stats,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// True while at least one committed command buffer has not been consumed by [`Self::wait`]
    /// or [`Self::wait_without_readback`].
    pub fn has_pending_frame(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Number of submitted frames not yet waited on.
    pub fn frames_in_flight(&self) -> usize {
        self.pending.len()
    }

    /// Commit one triangle frame without waiting. The target and its shared buffers stay owned
    /// by this renderer until the frame is waited on; a submit with no free target is refused.
    pub fn submit(
        &mut self,
        background: Rgba8,
        vertices_ndc: [[f32; 2]; 3],
        color: Rgba8,
    ) -> Result<(), GpuError> {
        self.submit_commands(&[
            MetalRenderCommand::Clear { color: background },
            MetalRenderCommand::DrawTriangle {
                vertices_ndc,
                color,
            },
        ])
    }

    /// Commit an ordered clear/draw display list into one Metal command buffer without waiting.
    /// The renderer picks a free target, writes its per-target buffers, and records every clear
    /// and draw in list order. A target and its buffers are not reused until its frame is waited
    /// on. More than 4096 commands or a submit with all targets in flight is refused.
    pub fn submit_commands(&mut self, commands: &[MetalRenderCommand]) -> Result<(), GpuError> {
        let draws_needed = validate_render_commands(commands)?;
        let Some(target_index) = self.free_target_index() else {
            return Err(GpuError::Submission(
                "every render target is in flight; wait before submitting another".to_owned(),
            ));
        };
        let started = Instant::now();
        let backend = Arc::clone(&self._backend);
        let slot = &mut self.slots[target_index];
        if draws_needed > slot.capacity_draws {
            let capacity = draws_needed
                .max(INITIAL_BUFFER_DRAWS)
                .next_power_of_two()
                .min(MAX_RENDER_COMMANDS_PER_SUBMIT);
            let position_buffer = backend.allocate_buffer(
                render_buffer_bytes(capacity, 24),
                MetalResourceStorage::Shared,
            )?;
            let colour_buffer = backend.allocate_buffer(
                render_buffer_bytes(capacity, 16),
                MetalResourceStorage::Shared,
            )?;
            slot.position_buffer = position_buffer;
            slot.colour_buffer = colour_buffer;
            slot.capacity_draws = capacity;
            self.stats.buffer_allocations = self.stats.buffer_allocations.saturating_add(2);
        }
        let slot = &self.slots[target_index];
        prepare_render_commands(
            commands,
            draws_needed,
            &slot.position_buffer,
            &slot.colour_buffer,
        )?;
        let draws = u32::try_from(draws_needed).map_err(|_| {
            GpuError::Submission(
                "the render command list has too many draws for one submit".to_owned(),
            )
        })?;
        let command_buffer = encode_render_commands(
            self.queue.raw(),
            &self.pipeline.pipeline,
            &slot.texture,
            slot.initialized,
            &slot.position_buffer,
            &slot.colour_buffer,
            commands,
            Some(&self.render_pass),
        )?;
        command_buffer.commit();

        self.stats.submissions = self.stats.submissions.saturating_add(1);
        self.stats.submit_ns = self.stats.submit_ns.saturating_add(elapsed_ns(started));
        self.slots[target_index].initialized = true;
        self.pending.push_back(PendingMetalFrame {
            command_buffer,
            target_index,
            draws,
        });
        self.next_target = (target_index + 1) % self.slots.len();
        Ok(())
    }

    fn free_target_index(&self) -> Option<usize> {
        for offset in 0..self.slots.len() {
            let index = (self.next_target + offset) % self.slots.len();
            if !self
                .pending
                .iter()
                .any(|pending| pending.target_index == index)
            {
                return Some(index);
            }
        }
        None
    }

    /// Wait for the oldest submitted frame and check its real Metal status, without copying the
    /// target back to the CPU. The pending handle is consumed before returning, so its target
    /// and buffers can be reused safely after a completed frame. A failed wait leaves no
    /// uncollectable frame.
    pub fn wait_without_readback(&mut self) -> Result<MetalCommandStatus, GpuError> {
        let started = Instant::now();
        let Some(pending) = self.pending.pop_front() else {
            return Err(GpuError::Submission(
                "there is no submitted frame to wait for".to_owned(),
            ));
        };
        pending.command_buffer.wait_until_completed();
        let status = MetalCommandStatus::from(pending.command_buffer.status());
        self.stats.waits = self.stats.waits.saturating_add(1);
        self.stats.wait_ns = self.stats.wait_ns.saturating_add(elapsed_ns(started));
        if !status.is_completed() {
            return Err(GpuError::Submission(format!(
                "the Metal render pass did not complete: {status:?}"
            )));
        }
        if let Some(gpu_ns) = command_buffer_gpu_time_ns(&pending.command_buffer) {
            self.stats.gpu_time_ns = self.stats.gpu_time_ns.saturating_add(gpu_ns);
            self.stats.gpu_timed_frames = self.stats.gpu_timed_frames.saturating_add(1);
        }
        self.stats.frames = self.stats.frames.saturating_add(1);
        Ok(status)
    }

    fn readback_len(&self) -> Result<usize, GpuError> {
        usize::try_from(self.width)
            .ok()
            .and_then(|width| {
                usize::try_from(self.height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(GpuError::InvalidSize(self.width, self.height))
    }

    /// Wait for the oldest submitted frame and read it into a reusable caller buffer. The buffer
    /// is resized only when needed; repeated same-size frames keep the same allocation. The
    /// pending handle is consumed by [`Self::wait_without_readback`] before the readback, so a
    /// failed wait does not leave a frame that can never be collected.
    pub fn wait_into(&mut self, pixels: &mut Vec<u8>) -> Result<MetalFrameInfo, GpuError> {
        let (target_index, draws) = self
            .pending
            .front()
            .map(|pending| (pending.target_index, pending.draws))
            .ok_or_else(|| {
                GpuError::Submission("there is no submitted frame to wait for".to_owned())
            })?;
        let status = self.wait_without_readback()?;

        let readback_started = Instant::now();
        let pixels_len = self.readback_len()?;
        if pixels.capacity() < pixels_len {
            pixels.clear();
            pixels.reserve_exact(pixels_len);
            self.stats.readback_allocations = self.stats.readback_allocations.saturating_add(1);
        } else {
            self.stats.readback_reuses = self.stats.readback_reuses.saturating_add(1);
        }
        pixels.resize(pixels_len, 0);
        self.slots[target_index].texture.read_rgba8(pixels)?;
        self.stats.readbacks = self.stats.readbacks.saturating_add(1);
        self.stats.readback_ns = self
            .stats
            .readback_ns
            .saturating_add(elapsed_ns(readback_started));

        Ok(MetalFrameInfo {
            width: self.width,
            height: self.height,
            status,
            draws,
        })
    }

    /// Wait for the oldest submitted frame, check its real Metal status and read back that
    /// frame's target into a newly allocated `Vec`. Use [`Self::wait_into`] for repeated frames.
    pub fn wait(&mut self) -> Result<MetalFrame, GpuError> {
        let mut pixels = Vec::new();
        let info = self.wait_into(&mut pixels)?;
        Ok(MetalFrame {
            width: info.width,
            height: info.height,
            pixels,
            status: info.status,
            draws: info.draws,
        })
    }

    /// Submit and wait for one triangle frame, writing pixels into a reusable buffer.
    pub fn render_into(
        &mut self,
        background: Rgba8,
        vertices_ndc: [[f32; 2]; 3],
        color: Rgba8,
        pixels: &mut Vec<u8>,
    ) -> Result<MetalFrameInfo, GpuError> {
        self.submit(background, vertices_ndc, color)?;
        self.wait_into(pixels)
    }

    /// Submit and wait for one display list, writing pixels into a reusable buffer.
    pub fn render_commands_into(
        &mut self,
        commands: &[MetalRenderCommand],
        pixels: &mut Vec<u8>,
    ) -> Result<MetalFrameInfo, GpuError> {
        self.submit_commands(commands)?;
        self.wait_into(pixels)
    }

    /// Synchronous convenience form for one display list: submit then wait.
    pub fn render_commands(
        &mut self,
        commands: &[MetalRenderCommand],
    ) -> Result<MetalFrame, GpuError> {
        self.submit_commands(commands)?;
        self.wait()
    }

    /// Submit and wait for one triangle frame without a pixel readback. This is the
    /// display/completion path for callers that do not need the target on the CPU; it avoids
    /// the full RGBA8 copy.
    pub fn render_without_readback(
        &mut self,
        background: Rgba8,
        vertices_ndc: [[f32; 2]; 3],
        color: Rgba8,
    ) -> Result<MetalCommandStatus, GpuError> {
        self.submit(background, vertices_ndc, color)?;
        self.wait_without_readback()
    }

    /// Submit a display list and wait without reading pixels back.
    pub fn render_commands_without_readback(
        &mut self,
        commands: &[MetalRenderCommand],
    ) -> Result<MetalCommandStatus, GpuError> {
        self.submit_commands(commands)?;
        self.wait_without_readback()
    }

    /// Synchronous convenience form: submit then wait.
    pub fn render(
        &mut self,
        background: Rgba8,
        vertices_ndc: [[f32; 2]; 3],
        color: Rgba8,
    ) -> Result<MetalFrame, GpuError> {
        self.submit(background, vertices_ndc, color)?;
        self.wait()
    }

    pub fn stats(&self) -> MetalFrameRendererStats {
        self.stats
    }
}

impl Drop for MetalFrameRenderer {
    /// Do not destroy the targets, buffers or queue while a committed command buffer still uses
    /// them. The normal path consumes each pending handle in `wait`; this covers early drop.
    fn drop(&mut self) {
        while let Some(pending) = self.pending.pop_front() {
            pending.command_buffer.wait_until_completed();
        }
    }
}

fn render_buffer_bytes(capacity_draws: usize, per_draw: u64) -> u64 {
    (capacity_draws.max(1) as u64).saturating_mul(per_draw)
}

/// Check the command count and return the number of draw commands in one pass.
fn validate_render_commands(commands: &[MetalRenderCommand]) -> Result<usize, GpuError> {
    if commands.is_empty() {
        return Err(GpuError::Submission(
            "a render command list must contain at least one command".to_owned(),
        ));
    }
    if commands.len() > MAX_RENDER_COMMANDS_PER_SUBMIT {
        return Err(GpuError::Submission(format!(
            "render command list has {} commands; the limit is {MAX_RENDER_COMMANDS_PER_SUBMIT}",
            commands.len()
        )));
    }
    Ok(commands
        .iter()
        .filter(|command| matches!(command, MetalRenderCommand::DrawTriangle { .. }))
        .count())
}

/// Write the vertices and colours for every draw into the target's reusable shared buffers.
/// Clear-only lists need no buffer storage.
fn prepare_render_commands(
    commands: &[MetalRenderCommand],
    draws: usize,
    position_buffer: &MetalBuffer,
    colour_buffer: &MetalBuffer,
) -> Result<(), GpuError> {
    if draws == 0 {
        return Ok(());
    }
    let position_bytes = (draws as u64).saturating_mul(24);
    let colour_bytes = (draws as u64).saturating_mul(16);
    if position_bytes > position_buffer.len() || colour_bytes > colour_buffer.len() {
        return Err(GpuError::Resource(format!(
            "render buffers cannot hold {draws} draws: need {position_bytes} position bytes and {colour_bytes} colour bytes"
        )));
    }
    let position_pointer = position_buffer
        .contents()
        .ok_or_else(|| GpuError::Resource("the position buffer is not CPU-visible".to_owned()))?
        .cast::<f32>();
    let colour_pointer = colour_buffer
        .contents()
        .ok_or_else(|| GpuError::Resource("the colour buffer is not CPU-visible".to_owned()))?
        .cast::<f32>();
    let mut draw_index = 0_usize;
    for command in commands {
        if let MetalRenderCommand::DrawTriangle {
            vertices_ndc,
            color,
        } = command
        {
            // SAFETY: the capacity check above covers every draw, and each draw writes six f32
            // positions into shared Metal-owned memory. `vertices_ndc` is three contiguous [f32; 2].
            unsafe {
                std::ptr::copy_nonoverlapping(
                    vertices_ndc.as_ptr().cast::<f32>(),
                    position_pointer.add(draw_index * 6),
                    6,
                );
            }
            let colour = [
                f32::from(color.r) / 255.0,
                f32::from(color.g) / 255.0,
                f32::from(color.b) / 255.0,
                f32::from(color.a) / 255.0,
            ];
            // SAFETY: the capacity check above covers every draw, and the four floats are
            // written into shared Metal-owned memory at this draw's colour slot.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    colour.as_ptr(),
                    colour_pointer.add(draw_index * 4),
                    4,
                );
            }
            draw_index += 1;
        }
    }
    Ok(())
}

/// Encode one ordered display list into a Metal command buffer. Consecutive draws share one
/// render encoder; a clear starts a new pass with `Clear` load, and a draw run after the target
/// is initialized uses `Load` so earlier pixels survive. A leading draw on a fresh target starts
/// with an opaque black clear. Buffer offsets select each draw's own vertices/colour.
#[allow(clippy::too_many_arguments)]
fn encode_render_commands(
    queue: &metal::CommandQueue,
    pipeline: &metal::RenderPipelineState,
    target: &MetalTexture,
    target_initialized: bool,
    position_buffer: &MetalBuffer,
    colour_buffer: &MetalBuffer,
    commands: &[MetalRenderCommand],
    reusable_pass: Option<&metal::RenderPassDescriptorRef>,
) -> Result<metal::CommandBuffer, GpuError> {
    // One descriptor is created per call when the caller does not own one, and it is reused for
    // every clear/draw pass in this display list. Renderers keep one owned descriptor for their
    // whole lifetime and pass it here.
    let owned_pass = if reusable_pass.is_none() {
        Some(objc::rc::autoreleasepool(|| {
            metal::RenderPassDescriptor::new().to_owned()
        }))
    } else {
        None
    };
    let pass: &metal::RenderPassDescriptorRef = reusable_pass.unwrap_or_else(|| {
        owned_pass
            .as_ref()
            .expect("owned pass exists when no reusable pass was supplied")
    });
    let colour_attachment = pass.color_attachments().object_at(0).ok_or_else(|| {
        GpuError::Submission("the render pass has no colour attachment 0".to_owned())
    })?;
    let command_buffer = queue.new_command_buffer().to_owned();
    let mut index = 0usize;
    let mut draw_index = 0usize;
    let mut initialized = target_initialized;
    let black = metal::MTLClearColor::new(0.0, 0.0, 0.0, 1.0);
    while index < commands.len() {
        let (load_action, clear_color) = match &commands[index] {
            MetalRenderCommand::Clear { color } => {
                index += 1;
                initialized = true;
                (
                    metal::MTLLoadAction::Clear,
                    metal::MTLClearColor::new(
                        f64::from(color.r) / 255.0,
                        f64::from(color.g) / 255.0,
                        f64::from(color.b) / 255.0,
                        f64::from(color.a) / 255.0,
                    ),
                )
            }
            MetalRenderCommand::DrawTriangle { .. } => {
                if initialized {
                    (metal::MTLLoadAction::Load, black)
                } else {
                    // A fresh shared texture has no defined pixels. Start with an opaque black
                    // clear so a draw-only first list matches the software backend's zero fill.
                    initialized = true;
                    (metal::MTLLoadAction::Clear, black)
                }
            }
        };
        colour_attachment.set_texture(Some(target.texture_ref()));
        colour_attachment.set_load_action(load_action);
        colour_attachment.set_store_action(metal::MTLStoreAction::Store);
        colour_attachment.set_clear_color(clear_color);

        let encoder = command_buffer.new_render_command_encoder(pass);
        encoder.set_render_pipeline_state(pipeline);
        while let Some(MetalRenderCommand::DrawTriangle { .. }) = commands.get(index) {
            let position_offset = (draw_index as u64) * 24;
            let colour_offset = (draw_index as u64) * 16;
            encoder.set_vertex_buffer(0, Some(position_buffer.buffer_ref()), position_offset);
            encoder.set_fragment_buffer(0, Some(colour_buffer.buffer_ref()), colour_offset);
            encoder.draw_primitives(metal::MTLPrimitiveType::Triangle, 0, 3);
            draw_index += 1;
            index += 1;
        }
        encoder.end_encoding();
    }
    Ok(command_buffer)
}

fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Validate a command-buffer GPU timestamp interval in seconds and convert it to nanoseconds.
/// Metal reports `GPUStartTime` and `GPUEndTime` as `CFTimeInterval` seconds. A zero start, a
/// reversed interval, or a non-finite value is rejected instead of being turned into a number.
fn gpu_interval_ns(start: f64, end: f64) -> Option<u64> {
    if !start.is_finite() || !end.is_finite() || start <= 0.0 || end < start {
        return None;
    }
    let nanos = ((end - start) * 1_000_000_000.0).round();
    if !nanos.is_finite() || nanos < 0.0 || nanos > u64::MAX as f64 {
        return None;
    }
    Some(nanos as u64)
}

/// Read real GPU execution time from a completed `MTLCommandBuffer` using Objective-C
/// selectors unavailable in the pinned wrapper. Incomplete or failed buffers return `None`.
pub(crate) fn command_buffer_gpu_time_ns(command_buffer: &metal::CommandBuffer) -> Option<u64> {
    if command_buffer.status() != metal::MTLCommandBufferStatus::Completed {
        return None;
    }
    let pointer = command_buffer.as_ptr();
    // SAFETY: `pointer` is a live MTLCommandBuffer. GPUStartTime and GPUEndTime are CFTimeInterval
    // (double) properties on macOS 10.15+ and are read only after successful completion.
    let start: f64 = unsafe { msg_send![pointer, GPUStartTime] };
    let end: f64 = unsafe { msg_send![pointer, GPUEndTime] };
    gpu_interval_ns(start, end)
}

fn validate_texture(spec: &MetalTextureSpec) -> Result<(), GpuError> {
    const MAX_DIMENSION: u32 = 16_384;
    const MAX_3D_DEPTH: u32 = 2_048;
    const MAX_ARRAY_LENGTH: u32 = 2_048;
    const MAX_MIP_LEVELS: u32 = 16;
    const MAX_SAMPLE_COUNT: u32 = 4;

    if spec.width == 0 || spec.height == 0 || spec.depth == 0 {
        return Err(GpuError::Resource(
            "texture dimensions must all be non-zero".to_owned(),
        ));
    }
    if spec.width > MAX_DIMENSION || spec.height > MAX_DIMENSION {
        return Err(GpuError::Resource(format!(
            "texture dimensions {}x{} exceed {MAX_DIMENSION}",
            spec.width, spec.height
        )));
    }
    if spec.depth > MAX_3D_DEPTH {
        return Err(GpuError::Resource(format!(
            "3D texture depth {} exceeds {MAX_3D_DEPTH}",
            spec.depth
        )));
    }
    if spec.array_length == 0 || spec.array_length > MAX_ARRAY_LENGTH {
        return Err(GpuError::Resource(format!(
            "texture array length {} is outside 1..={MAX_ARRAY_LENGTH}",
            spec.array_length
        )));
    }
    if spec.mip_levels == 0 || spec.mip_levels > MAX_MIP_LEVELS {
        return Err(GpuError::Resource(format!(
            "texture mip count {} is outside 1..={MAX_MIP_LEVELS}",
            spec.mip_levels
        )));
    }
    if spec.sample_count == 0 || spec.sample_count > MAX_SAMPLE_COUNT {
        return Err(GpuError::Resource(format!(
            "texture sample count {} is outside 1..={MAX_SAMPLE_COUNT}",
            spec.sample_count
        )));
    }
    if spec.sample_count > 1 && (spec.depth > 1 || spec.mip_levels > 1) {
        return Err(GpuError::Resource(
            "multisampled textures cannot have depth slices or mip levels".to_owned(),
        ));
    }
    match spec.texture_type {
        MetalTextureType::D1 | MetalTextureType::D1Array => {
            if spec.height != 1 || spec.depth != 1 {
                return Err(GpuError::Resource(
                    "1D textures must have height 1 and depth 1".to_owned(),
                ));
            }
        }
        MetalTextureType::D2 | MetalTextureType::D2Array => {
            if spec.depth != 1 {
                return Err(GpuError::Resource(
                    "2D textures must have depth 1".to_owned(),
                ));
            }
        }
        MetalTextureType::D3 => {
            if spec.array_length != 1 {
                return Err(GpuError::Resource(
                    "3D textures cannot have an array length".to_owned(),
                ));
            }
        }
    }
    if matches!(
        spec.texture_type,
        MetalTextureType::D1Array | MetalTextureType::D2Array
    ) && spec.array_length < 2
    {
        return Err(GpuError::Resource(
            "array textures need at least two elements".to_owned(),
        ));
    }
    if !matches!(
        spec.texture_type,
        MetalTextureType::D1Array | MetalTextureType::D2Array
    ) && spec.array_length != 1
    {
        return Err(GpuError::Resource(
            "non-array textures need array length 1".to_owned(),
        ));
    }
    if spec.pixel_format == metal::MTLPixelFormat::Invalid {
        return Err(GpuError::Resource(
            "texture pixel format is Invalid".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn backend() -> MetalBackend {
        MetalBackend::initialize_in_memory().expect("the test Mac has a Metal device")
    }

    const COPY_SOURCE: &str = r#"
#include <metal_stdlib>
using namespace metal;

kernel void arcane_copy(texture2d<float, access::read> src [[texture(0)]],
                        texture2d<float, access::write> dst [[texture(1)]],
                        uint2 gid [[thread_position_in_grid]]) {
    dst.write(src.read(gid), gid);
}
"#;

    fn rgba8_spec() -> MetalTextureSpec {
        MetalTextureSpec {
            texture_type: MetalTextureType::D2,
            width: 64,
            height: 32,
            depth: 1,
            mip_levels: 1,
            array_length: 1,
            sample_count: 1,
            pixel_format: metal::MTLPixelFormat::RGBA8Unorm,
            storage: MetalResourceStorage::Private,
            render_target: false,
            shader_write: false,
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn present_texture_offscreen_draws_rgba8_with_orientation() {
        let backend = backend();
        let mut source = rgba8_spec();
        source.width = 2;
        source.height = 2;
        source.storage = MetalResourceStorage::Shared;
        let source = backend.allocate_texture(&source).expect("source texture");
        let pixels = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        source.upload_rgba8(&pixels).expect("upload source");
        assert!(source.supports_presentation());
        let queue = backend.create_command_queue().expect("presentation queue");
        let frame = backend
            .present_texture_offscreen(&queue, &source)
            .expect("present offscreen");
        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(frame.pixels, pixels);
        assert_eq!(frame.first_pixel, [255, 0, 0, 255]);
        assert_ne!(frame.checksum, 0);
        let first = backend
            .present_texture_offscreen(&queue, &source)
            .expect("second present");
        assert_eq!(first.checksum, frame.checksum);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn present_two_planes_offscreen_blends_the_overlay_with_optional_placement() {
        let backend = backend();
        let queue = backend.create_command_queue().expect("presentation queue");
        let mut spec = rgba8_spec();
        spec.width = 2;
        spec.height = 2;
        spec.storage = MetalResourceStorage::Shared;
        let base = backend.allocate_texture(&spec).expect("base texture");
        base.upload_rgba8(&[0, 255, 0, 255].repeat(4))
            .expect("upload base");
        let overlay = backend.allocate_texture(&spec).expect("overlay texture");
        // Premultiplied red at half alpha covers all four texels.
        overlay
            .upload_rgba8(&[128, 0, 0, 128].repeat(4))
            .expect("upload overlay");
        let full = backend
            .present_two_planes_offscreen(&queue, &base, &overlay, None)
            .expect("two-plane present");
        for pixel in full.pixels.as_chunks::<4>().0 {
            assert!(pixel[0] >= 126 && pixel[0] <= 130, "red {pixel:?}");
            assert!(pixel[1] >= 125 && pixel[1] <= 130, "green {pixel:?}");
            assert!(pixel[2] <= 2, "blue {pixel:?}");
            assert!(pixel[3] >= 253, "alpha {pixel:?}");
        }
        // A quarter-width placement at the left shows the overlay only in the left column.
        let placed = backend
            .present_two_planes_offscreen(&queue, &base, &overlay, Some([0.0, 0.0, 0.5, 1.0]))
            .expect("placed two-plane present");
        let left = &placed.pixels[0..4];
        let right = &placed.pixels[4..8];
        assert!(left[0] >= 126 && left[1] <= 130, "left {left:?}");
        assert_eq!(right, &[0, 255, 0, 255], "right {right:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn present_texture_rejects_unsupported_geometry_and_formats() {
        let backend = backend();
        let queue = backend.create_command_queue().expect("presentation queue");
        let mut depth = rgba8_spec();
        depth.pixel_format = metal::MTLPixelFormat::Depth32Float;
        let depth = backend.allocate_texture(&depth).expect("depth texture");
        assert!(!depth.supports_presentation());
        assert!(matches!(
            backend.present_texture_offscreen(&queue, &depth),
            Err(GpuError::Resource(_))
        ));
        let mut array = rgba8_spec();
        array.texture_type = MetalTextureType::D2Array;
        array.array_length = 2;
        let array = backend.allocate_texture(&array).expect("array texture");
        assert!(!array.supports_presentation());
        assert!(matches!(
            backend.present_texture_offscreen(&queue, &array),
            Err(GpuError::Resource(_))
        ));
        let mut srgb = rgba8_spec();
        srgb.pixel_format = metal::MTLPixelFormat::RGBA8Unorm_sRGB;
        let srgb = backend.allocate_texture(&srgb).expect("sRGB texture");
        assert!(!srgb.supports_presentation());
        let mut one_d = rgba8_spec();
        one_d.texture_type = MetalTextureType::D1;
        one_d.height = 1;
        let one_d = backend.allocate_texture(&one_d).expect("1D texture");
        assert!(!one_d.supports_presentation());
        let mut mips = rgba8_spec();
        mips.mip_levels = 2;
        let mips = backend.allocate_texture(&mips).expect("mipmapped texture");
        assert!(!mips.supports_presentation());
    }

    #[test]
    fn a_missing_device_is_an_error_not_a_substitute() {
        assert!(matches!(
            MetalBackend::from_device(None),
            Err(GpuError::Unavailable(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn initializes_the_real_system_metal_device() {
        let backend = backend();
        let info = backend.info();
        assert!(!info.name.is_empty(), "Metal reported an unnamed device");
        assert!(info.max_buffer_length > 0);
        assert_eq!(backend.device().name(), info.name);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn allocates_shared_and_private_buffers_with_real_lengths() {
        let backend = backend();
        let shared = backend
            .allocate_buffer(16 * 1024, MetalResourceStorage::Shared)
            .expect("shared buffer");
        assert!(shared.is_shared());
        assert!(shared.len() >= 16 * 1024);
        assert!(shared.gpu_address() != 0);
        assert!(shared.contents().is_some());

        let private = backend
            .allocate_buffer(16 * 1024, MetalResourceStorage::Private)
            .expect("private buffer");
        assert!(!private.is_shared());
        assert!(private.len() >= 16 * 1024);
        assert!(private.gpu_address() != 0);
        assert!(private.contents().is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn allocates_a_real_rgba8_texture() {
        let backend = backend();
        let texture = backend
            .allocate_texture(&rgba8_spec())
            .expect("RGBA8 texture");
        assert_eq!(texture.width(), 64);
        assert_eq!(texture.height(), 32);
        assert_eq!(texture.depth(), 1);
        assert_eq!(texture.mip_levels(), 1);
        assert_eq!(texture.array_length(), 1);
        assert_eq!(texture.sample_count(), 1);
        assert_eq!(texture.pixel_format(), metal::MTLPixelFormat::RGBA8Unorm);
        assert_eq!(texture.storage(), MetalResourceStorage::Private);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn allocates_a_real_depth_texture() {
        let backend = backend();
        let mut spec = rgba8_spec();
        spec.pixel_format = metal::MTLPixelFormat::Depth32Float;
        spec.render_target = true;
        let texture = backend.allocate_texture(&spec).expect("depth texture");
        assert_eq!(texture.width(), 64);
        assert_eq!(texture.height(), 32);
        assert_eq!(texture.pixel_format(), metal::MTLPixelFormat::Depth32Float);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn refuses_zero_and_oversized_allocations() {
        let backend = backend();
        assert!(matches!(
            backend.allocate_buffer(0, MetalResourceStorage::Shared),
            Err(GpuError::Resource(_))
        ));
        assert!(matches!(
            backend.allocate_buffer(
                backend.info().max_buffer_length + 1,
                MetalResourceStorage::Private
            ),
            Err(GpuError::Resource(_))
        ));

        let mut spec = rgba8_spec();
        spec.width = 0;
        assert!(matches!(
            backend.allocate_texture(&spec),
            Err(GpuError::Resource(_))
        ));
        let mut spec = rgba8_spec();
        spec.width = 16_385;
        assert!(matches!(
            backend.allocate_texture(&spec),
            Err(GpuError::Resource(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn compiles_a_real_msl_compute_pipeline() {
        let backend = backend();
        let source = r#"
#include <metal_stdlib>
using namespace metal;

kernel void arcane_copy(texture2d<float, access::read> src [[texture(0)]],
                        texture2d<float, access::write> dst [[texture(1)]],
                        uint2 gid [[thread_position_in_grid]]) {
    dst.write(src.read(gid), gid);
}
"#;
        let pipeline = backend
            .compile_compute_pipeline(source, "arcane_copy")
            .expect("real MSL compilation");
        assert_eq!(pipeline.entry(), "arcane_copy");
        assert!(pipeline.source().contains("kernel void arcane_copy"));
        assert!(pipeline.max_total_threads_per_threadgroup() >= 1);
        let cached = backend
            .compile_compute_pipeline(source, "arcane_copy")
            .expect("cached pipeline");
        assert!(Arc::ptr_eq(&pipeline, &cached), "pipeline was not cached");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rejects_malformed_msl_at_the_metal_compiler() {
        let backend = backend();
        let error = backend
            .compile_compute_pipeline("kernel void broken(", "broken")
            .expect_err("malformed MSL must not compile");
        assert!(matches!(error, GpuError::Shader(_)), "{error:?}");
        assert!(error.to_string().contains("Metal compiler"), "{error}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_hot_shader_hit_does_not_compile_the_source_again() {
        let backend = backend();
        let source = format!("{COPY_SOURCE}\n// hot hit\n");
        let first = backend
            .compile_compute_pipeline(&source, "arcane_copy")
            .expect("first compile");
        let second = backend
            .compile_compute_pipeline(&source, "arcane_copy")
            .expect("hot compile");
        assert!(Arc::ptr_eq(&first, &second));
        let stats = backend.shader_cache_stats();
        assert_eq!(stats.source_compiles, 1);
        assert!(stats.hot_hits >= 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hot_shader_reuse_stays_stable_over_many_requests() {
        let backend = backend();
        let source = format!("{COPY_SOURCE}\n// long session\n");
        let first = backend
            .compile_compute_pipeline(&source, "arcane_copy")
            .expect("first compile");
        for _ in 0..10_000 {
            let pipeline = backend
                .compile_compute_pipeline(&source, "arcane_copy")
                .expect("hot request");
            assert!(Arc::ptr_eq(&first, &pipeline));
        }
        let stats = backend.shader_cache_stats();
        assert_eq!(stats.source_compiles, 1);
        assert!(stats.hot_hits >= 10_000);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hot_cache_evicts_the_oldest_pipeline_at_the_limit() {
        let backend = backend();
        for index in 0..3 {
            let source = format!("{COPY_SOURCE}\n// eviction {index}\n");
            backend
                .compile_compute_pipeline(&source, "arcane_copy")
                .expect("unique compile");
        }
        let stats = backend.shader_cache_stats();
        assert_eq!(stats.source_compiles, 3);
        assert!(stats.hot_pipeline_entries <= 2);
        assert!(stats.hot_cache_evictions >= 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pressure_trim_clears_the_hot_shader_cache() {
        let backend = backend();
        let source = format!("{COPY_SOURCE}\n// pressure trim\n");
        backend
            .compile_compute_pipeline(&source, "arcane_copy")
            .expect("hot pipeline compile");
        let before = backend.shader_cache_stats();
        assert_eq!(before.hot_pipeline_entries, 1);
        assert!(before.hot_pipeline_bytes > 0);
        let (entries, bytes) = backend.trim_hot_shader_cache_for_pressure();
        assert_eq!(entries, 1);
        assert_eq!(bytes, before.hot_pipeline_bytes);
        let after = backend.shader_cache_stats();
        assert_eq!(after.hot_pipeline_entries, 0);
        assert_eq!(after.hot_pipeline_bytes, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn concurrent_same_key_requests_share_one_compilation() {
        let backend = Arc::new(
            MetalBackend::initialize_in_memory().expect("the test Mac has a Metal device"),
        );
        let source = format!("{COPY_SOURCE}\n// concurrent same key\n");
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut threads = Vec::new();
        for _ in 0..8 {
            let backend = Arc::clone(&backend);
            let barrier = Arc::clone(&barrier);
            let source = source.clone();
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                backend
                    .compile_compute_pipeline(&source, "arcane_copy")
                    .expect("concurrent compile")
            }));
        }
        let pipelines: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().expect("compile thread"))
            .collect();
        assert!(pipelines
            .iter()
            .all(|pipeline| Arc::ptr_eq(pipeline, &pipelines[0])));
        assert_eq!(backend.shader_cache_stats().source_compiles, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn distinct_keys_can_compile_concurrently() {
        let backend = Arc::new(
            MetalBackend::initialize_in_memory().expect("the test Mac has a Metal device"),
        );
        let mut threads = Vec::new();
        for index in 0..2 {
            let backend = Arc::clone(&backend);
            let source = format!("{COPY_SOURCE}\n// distinct {index}\n");
            threads.push(std::thread::spawn(move || {
                backend
                    .compile_compute_pipeline(&source, "arcane_copy")
                    .expect("distinct compile")
            }));
        }
        for thread in threads {
            thread.join().expect("distinct thread");
        }
        assert_eq!(backend.shader_cache_stats().source_compiles, 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn async_compilation_returns_a_handle_and_propagates_failure() {
        let backend = Arc::new(
            MetalBackend::initialize_in_memory().expect("the test Mac has a Metal device"),
        );
        let source = format!("{COPY_SOURCE}\n// async\n");
        let handle = backend
            .compile_compute_pipeline_async(source, "arcane_copy".to_owned())
            .expect("async handle");
        let mut result = None;
        for _ in 0..1_000 {
            if let Some(value) = handle.try_wait() {
                result = Some(value);
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let pipeline = match result {
            Some(result) => result.expect("async pipeline"),
            None => handle.wait().expect("async wait"),
        };
        assert_eq!(pipeline.entry(), "arcane_copy");

        let bad = backend
            .compile_compute_pipeline_async("kernel void broken(".to_owned(), "broken".to_owned())
            .expect("async bad handle");
        let error = bad.wait().expect_err("malformed async shader");
        assert!(matches!(error, GpuError::Shader(_)));
        assert!(backend.shader_cache_stats().compile_failures >= 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_compile_does_not_poison_a_later_retry() {
        let backend = backend();
        assert!(backend
            .compile_compute_pipeline("kernel void broken(", "broken")
            .is_err());
        let source = format!("{COPY_SOURCE}\n// retry\n");
        let pipeline = backend
            .compile_compute_pipeline(&source, "arcane_copy")
            .expect("retry after failure");
        assert_eq!(pipeline.entry(), "arcane_copy");
        assert_eq!(backend.shader_cache_stats().source_compiles, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn dispatches_a_real_compute_copy_and_reads_back_the_texture() {
        let backend = backend();
        let source = r#"
#include <metal_stdlib>
using namespace metal;

kernel void arcane_copy(texture2d<float, access::read> src [[texture(0)]],
                        texture2d<float, access::write> dst [[texture(1)]],
                        uint2 gid [[thread_position_in_grid]]) {
    dst.write(src.read(gid), gid);
}
"#;
        let pipeline = backend
            .compile_compute_pipeline(source, "arcane_copy")
            .expect("compute pipeline");
        let mut source_spec = rgba8_spec();
        source_spec.width = 4;
        source_spec.height = 4;
        source_spec.storage = MetalResourceStorage::Shared;
        let mut destination_spec = source_spec;
        destination_spec.shader_write = true;
        let source_texture = backend
            .allocate_texture(&source_spec)
            .expect("source texture");
        let destination_texture = backend
            .allocate_texture(&destination_spec)
            .expect("destination texture");
        let mut pixels = vec![0_u8; 4 * 4 * 4];
        pixels[0..4].copy_from_slice(&[10, 20, 30, 255]);
        pixels[4..8].copy_from_slice(&[40, 50, 60, 255]);
        source_texture
            .upload_rgba8(&pixels)
            .expect("upload source pixels");
        let run = backend
            .run_compute_image_copy(&pipeline, &source_texture, &destination_texture, 4, 4)
            .expect("real compute dispatch");
        assert_eq!(run.status, MetalCommandStatus::Completed);
        assert_eq!(run.pixel, [10, 20, 30, 255]);
        let mut readback = vec![0_u8; 4 * 4 * 4];
        destination_texture
            .read_rgba8(&mut readback)
            .expect("readback destination");
        assert_eq!(&readback[4..8], &[40, 50, 60, 255]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn creates_a_real_command_queue_and_completes_an_empty_submission() {
        let backend = backend();
        let queue = backend
            .create_command_queue()
            .expect("real Metal command queue");
        let submission = queue.submit_empty().expect("empty command buffer");
        assert_eq!(submission.status, MetalCommandStatus::Completed);
        assert!(submission.is_completed());
        assert_eq!(submission.label(), "Completed");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn submits_a_real_blit_fill_and_preserves_queue_order() {
        let backend = backend();
        let queue = backend
            .create_command_queue()
            .expect("real Metal command queue");
        let buffer = backend
            .allocate_buffer(64, MetalResourceStorage::Shared)
            .expect("shared Metal buffer");
        let first = queue
            .submit_fill(&buffer, 0..16, 0x11)
            .expect("first blit fill");
        assert!(first.is_completed(), "first status: {:?}", first.status);
        let second = queue
            .submit_fill(&buffer, 0..8, 0x22)
            .expect("second blit fill");
        assert!(second.is_completed(), "second status: {:?}", second.status);

        let contents = buffer.contents().expect("shared buffer contents");
        let bytes = unsafe { std::slice::from_raw_parts(contents.cast::<u8>(), 16) };
        assert_eq!(
            &bytes[..8],
            &[0x22; 8],
            "later command won the overlapping range"
        );
        assert_eq!(
            &bytes[8..16],
            &[0x11; 8],
            "earlier command remained in order"
        );

        assert!(matches!(
            queue.submit_fill(&buffer, 0..65, 0x33),
            Err(GpuError::Submission(_))
        ));
        assert!(matches!(
            queue.submit_fill(&buffer, 8..8, 0x33),
            Err(GpuError::Submission(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn creates_a_real_shared_fence_and_signals_from_cpu() {
        let backend = backend();
        let fence = backend.create_fence(5, true).expect("real shared fence");
        assert!(fence.is_shared());
        assert_eq!(fence.initial_value(), 5);
        assert_eq!(fence.completed_value(), 5);
        assert_eq!(fence.signal_cpu(5).expect("equal signal"), 5);
        assert_eq!(fence.signal_cpu(9).expect("higher signal"), 9);
        assert_eq!(fence.completed_value(), 9);
        assert!(matches!(
            fence.signal_cpu(8),
            Err(GpuError::Synchronization(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fence_waiters_run_once_and_immediately_when_already_complete() {
        let backend = backend();
        let fence = backend.create_fence(0, false).expect("real fence");
        let hits = Arc::new(AtomicUsize::new(0));
        let pending = Arc::clone(&hits);
        fence
            .register_waiter(2, move || {
                pending.fetch_add(1, Ordering::SeqCst);
            })
            .expect("pending waiter");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        fence.signal_cpu(1).expect("below waiter");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        fence.signal_cpu(2).expect("waiter value");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        fence.signal_cpu(3).expect("later signal");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "waiter ran twice");

        let immediate = Arc::clone(&hits);
        fence
            .register_waiter(3, move || {
                immediate.fetch_add(1, Ordering::SeqCst);
            })
            .expect("immediate waiter");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn wait_until_does_not_lose_a_concurrent_cpu_signal() {
        let backend = backend();
        for _ in 0..100 {
            let fence = backend.create_fence(0, false).expect("real fence");
            let signal_fence = Arc::clone(&fence);
            let signal_thread = std::thread::spawn(move || {
                std::thread::yield_now();
                signal_fence.signal_cpu(1).expect("concurrent CPU signal");
            });
            assert!(
                fence
                    .wait_until(1, Duration::from_secs(2))
                    .expect("fence wait"),
                "a concurrent CPU signal was lost"
            );
            signal_thread.join().expect("signal thread");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_metal_completion_reports_device_removal_and_wakes_waiters() {
        let backend = backend();
        let fence = backend.create_fence(0, true).expect("fence");
        let hits = Arc::new(AtomicUsize::new(0));
        let waiter_hits = Arc::clone(&hits);
        fence
            .register_waiter(4, move || {
                waiter_hits.fetch_add(1, Ordering::SeqCst);
            })
            .expect("event waiter");
        fence.mark_gpu_completed(4, MetalCommandStatus::Error);
        assert_eq!(
            fence.completed_value(),
            u64::MAX,
            "D3D12 device removal completes every fence at UINT64_MAX"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "event waiter must be released"
        );
        assert!(matches!(
            fence.wait_until(4, Duration::from_millis(1)),
            Err(GpuError::Synchronization(_))
        ));
        assert!(fence.error().is_some());
        assert!(matches!(
            fence.signal_cpu(4),
            Err(GpuError::Synchronization(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_queue_signal_advances_the_fence_after_metal_completes() {
        let backend = backend();
        let queue = Arc::new(backend.create_command_queue().expect("queue"));
        let fence = backend.create_fence(0, true).expect("fence");
        queue.signal_fence(&fence, 1).expect("queue signal");
        assert_eq!(queue.pending_submissions(), 1);
        assert!(
            fence
                .wait_until(1, Duration::from_secs(2))
                .expect("fence wait"),
            "Metal did not complete the signal"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while queue.pending_submissions() != 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(queue.pending_submissions(), 0);
        assert_eq!(fence.completed_value(), 1);
        assert!(fence.error().is_none());
        assert!(matches!(
            queue.signal_fence(&fence, 0),
            Err(GpuError::Synchronization(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_queue_wait_is_unblocked_by_a_signal_on_another_queue() {
        let backend = backend();
        let waiting = Arc::new(backend.create_command_queue().expect("waiting queue"));
        let signalling = Arc::new(backend.create_command_queue().expect("signal queue"));
        let fence = backend.create_fence(0, true).expect("fence");
        waiting.wait_fence(&fence, 1).expect("queued Metal wait");
        assert!(!fence
            .wait_until(1, Duration::from_millis(30))
            .expect("early wait"));
        signalling
            .signal_fence(&fence, 1)
            .expect("queued Metal signal");
        assert!(
            fence
                .wait_until(1, Duration::from_secs(2))
                .expect("fence wait"),
            "the waiting queue never observed the signal"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_metal_render_pass_draws_a_triangle_offscreen() {
        let backend = backend();
        let compiles_before = backend.render_pipeline_compiles();
        let frame = backend
            .render_triangle(
                64,
                64,
                Rgba8::BLACK,
                [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]],
                Rgba8::RED,
            )
            .expect("the render pass must complete");
        assert_eq!(
            backend.render_pipeline_compiles(),
            compiles_before + 1,
            "the first render compiles the pipeline once"
        );
        assert!(
            frame.status.is_completed(),
            "Metal status {:?}",
            frame.status
        );
        assert_eq!(frame.draws, 1);
        assert_eq!(
            frame.pixel(32, 32),
            Some([255, 0, 0, 255]),
            "the triangle must cover the centre pixel"
        );
        assert_eq!(
            frame.pixel(2, 2),
            Some([0, 0, 0, 255]),
            "the clear colour must survive outside the triangle"
        );
        assert_eq!(
            frame.pixel(64, 0),
            None,
            "outside the target is not a pixel"
        );

        let second = backend
            .render_triangle(
                64,
                64,
                Rgba8::BLACK,
                [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]],
                Rgba8::RED,
            )
            .expect("the cached pipeline must render again");
        assert_eq!(
            backend.render_pipeline_compiles(),
            compiles_before + 1,
            "the second render must reuse the cached pipeline"
        );
        assert_eq!(
            second, frame,
            "the cached pipeline must render the same frame"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_metal_render_pass_covers_a_one_pixel_target() {
        let backend = backend();
        let frame = backend
            .render_triangle(
                1,
                1,
                Rgba8::BLACK,
                [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]],
                Rgba8::RED,
            )
            .expect("a one-pixel render pass must complete");
        assert_eq!(frame.pixel(0, 0), Some([255, 0, 0, 255]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_metal_render_pass_keeps_the_clear_for_a_degenerate_triangle() {
        let backend = backend();
        let frame = backend
            .render_triangle(8, 8, Rgba8::BLACK, [[0.0, 0.0]; 3], Rgba8::RED)
            .expect("a degenerate triangle is still a completed pass");
        assert_eq!(frame.pixels_other_than(Rgba8::BLACK), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_metal_render_pass_refuses_invalid_sizes() {
        let backend = backend();
        assert!(matches!(
            backend.render_triangle(0, 64, Rgba8::BLACK, [[0.0, 0.0]; 3], Rgba8::RED),
            Err(GpuError::InvalidSize(0, 64))
        ));
        assert!(matches!(
            backend.render_triangle(16_385, 64, Rgba8::BLACK, [[0.0, 0.0]; 3], Rgba8::RED),
            Err(GpuError::InvalidSize(16_385, 64))
        ));
    }

    #[test]
    fn frame_stats_report_gpu_timestamp_support() {
        const { assert!(MetalFrameRendererStats::GPU_EXECUTION_TIMESTAMPS_AVAILABLE) };
        let stats = MetalFrameRendererStats {
            submit_ns: 4,
            wait_ns: 5,
            readback_ns: 6,
            gpu_time_ns: 7,
            gpu_timed_frames: 1,
            ..MetalFrameRendererStats::default()
        };
        assert_eq!(stats.submit_ns, 4);
        assert_eq!(stats.wait_ns, 5);
        assert_eq!(stats.readback_ns, 6);
        assert_eq!(stats.gpu_time_ns, 7);
        assert_eq!(stats.gpu_timed_frames, 1);
    }

    #[test]
    fn gpu_interval_validation_rejects_invalid_timestamps() {
        assert_eq!(gpu_interval_ns(10.0, 10.002), Some(2_000_000));
        assert_eq!(gpu_interval_ns(5.0, 5.0), Some(0));
        assert_eq!(gpu_interval_ns(0.0, 0.1), None);
        assert_eq!(gpu_interval_ns(-1.0, 0.1), None);
        assert_eq!(gpu_interval_ns(2.0, 1.0), None);
        assert_eq!(gpu_interval_ns(f64::NAN, 1.0), None);
        assert_eq!(gpu_interval_ns(1.0, f64::INFINITY), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reusable_readback_and_render_pass_stay_constant() {
        let backend = Arc::new(backend());
        let mut renderer =
            MetalFrameRenderer::new(Arc::clone(&backend), 32, 32).expect("reusable renderer");
        let vertices = [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]];
        let mut pixels = Vec::new();
        let first = renderer
            .render_into(Rgba8::BLACK, vertices, Rgba8::RED, &mut pixels)
            .expect("first reusable frame");
        assert!(first.status.is_completed());
        assert_eq!(first.width, 32);
        assert_eq!(first.draws, 1);
        assert_eq!(
            &pixels[4 * (16 * 32 + 16)..4 * (16 * 32 + 16) + 4],
            &[255, 0, 0, 255]
        );
        let capacity_after_first = pixels.capacity();
        let pointer_after_first = pixels.as_ptr();
        for _ in 1..5 {
            let info = renderer
                .render_into(Rgba8::BLACK, vertices, Rgba8::RED, &mut pixels)
                .expect("reused frame");
            assert!(info.status.is_completed());
            assert_eq!(pixels.len(), 32 * 32 * 4);
            assert_eq!(pixels.capacity(), capacity_after_first);
            assert_eq!(pixels.as_ptr(), pointer_after_first);
        }
        let stats = renderer.stats();
        assert_eq!(stats.frames, 5);
        assert_eq!(stats.readback_allocations, 1);
        assert_eq!(stats.readback_reuses, 4);
        assert_eq!(stats.readbacks, 5);
        assert_eq!(stats.target_allocations, 1);
        assert_eq!(stats.buffer_allocations, 2);
        assert_eq!(stats.queue_allocations, 1);
        assert_eq!(stats.render_pass_allocations, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_reusable_renderer_matches_the_one_shot_render_pass() {
        let backend = Arc::new(backend());
        let mut renderer =
            MetalFrameRenderer::new(Arc::clone(&backend), 64, 64).expect("reusable renderer");
        let vertices = [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]];
        let reusable = renderer
            .render(Rgba8::BLACK, vertices, Rgba8::RED)
            .expect("reusable frame");
        let one_shot = backend
            .render_triangle(64, 64, Rgba8::BLACK, vertices, Rgba8::RED)
            .expect("one-shot frame");
        assert_eq!(
            reusable, one_shot,
            "the reusable renderer must produce exactly the one-shot frame"
        );
        assert_eq!(renderer.stats().frames, 1);
        assert_eq!(renderer.stats().target_allocations, 1);
        assert_eq!(renderer.stats().buffer_allocations, 2);
        assert_eq!(renderer.stats().queue_allocations, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_reusable_renderer_keeps_its_resources_across_many_frames() {
        let backend = Arc::new(backend());
        let mut renderer =
            MetalFrameRenderer::new(Arc::clone(&backend), 64, 64).expect("reusable renderer");
        let compiles_before = backend.render_pipeline_compiles();
        for frame_index in 0..32 {
            let frame = renderer
                .render(
                    Rgba8::BLACK,
                    [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]],
                    Rgba8::RED,
                )
                .expect("repeated frame");
            assert!(frame.status.is_completed(), "frame {frame_index}");
            assert_eq!(frame.pixel(32, 32), Some([255, 0, 0, 255]));
            assert!(!renderer.has_pending_frame());
        }
        let stats = renderer.stats();
        assert_eq!(stats.frames, 32);
        assert_eq!(stats.submissions, 32);
        assert_eq!(stats.waits, 32);
        assert_eq!(stats.readbacks, 32);
        assert_eq!(stats.target_allocations, 1);
        assert_eq!(stats.buffer_allocations, 2);
        assert_eq!(stats.queue_allocations, 1);
        assert_eq!(
            backend.render_pipeline_compiles(),
            compiles_before,
            "repeated frames must not compile the cached pipeline again"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_reusable_renderer_refuses_a_second_frame_until_wait() {
        let backend = Arc::new(backend());
        let mut renderer = MetalFrameRenderer::new(backend, 16, 16).expect("renderer");
        let vertices = [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]];
        renderer
            .submit(Rgba8::BLACK, vertices, Rgba8::RED)
            .expect("first submit");
        assert!(renderer.has_pending_frame());
        assert!(matches!(
            renderer.submit(Rgba8::BLACK, vertices, Rgba8::RED),
            Err(GpuError::Submission(_))
        ));
        let frame = renderer.wait().expect("first wait");
        assert!(frame.status.is_completed());
        assert!(!renderer.has_pending_frame());
        assert_eq!(renderer.stats().submissions, 1);
        assert_eq!(renderer.stats().waits, 1);
        assert!(matches!(renderer.wait(), Err(GpuError::Submission(_))));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_reusable_renderer_can_complete_without_reading_pixels() {
        let backend = Arc::new(backend());
        let mut renderer =
            MetalFrameRenderer::new(Arc::clone(&backend), 64, 64).expect("reusable renderer");
        let vertices = [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]];
        let first = renderer
            .render(Rgba8::BLACK, vertices, Rgba8::RED)
            .expect("baseline frame");
        assert!(first.status.is_completed());
        let readbacks_before = renderer.stats().readbacks;
        for frame_index in 0..8 {
            let status = renderer
                .render_without_readback(Rgba8::BLACK, vertices, Rgba8::RED)
                .expect("no-readback frame");
            assert!(status.is_completed(), "frame {frame_index}");
            assert!(!renderer.has_pending_frame());
        }
        let stats = renderer.stats();
        assert_eq!(stats.frames, 9);
        assert_eq!(stats.submissions, 9);
        assert_eq!(stats.waits, 9);
        assert_eq!(stats.readbacks, readbacks_before);
        assert!(matches!(
            renderer.wait_without_readback(),
            Err(GpuError::Submission(_))
        ));

        // The target must be reusable after the no-readback completion, and must still hold the
        // same rendered pixels as the one-shot path.
        let reusable = renderer
            .render(Rgba8::BLACK, vertices, Rgba8::RED)
            .expect("readback after no-readback frames");
        let one_shot = backend
            .render_triangle(64, 64, Rgba8::BLACK, vertices, Rgba8::RED)
            .expect("one-shot frame");
        assert_eq!(reusable, one_shot);
        assert_eq!(renderer.stats().frames, 10);
        assert_eq!(renderer.stats().readbacks, readbacks_before + 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn independent_reusable_renderers_submit_from_two_threads() {
        let Ok(backend) = MetalBackend::initialize() else {
            eprintln!("skipping multithreaded Metal renderer test: no Metal device");
            return;
        };
        let backend = Arc::new(backend);
        let mut threads = Vec::new();
        for thread_index in 0..2 {
            let thread_backend = Arc::clone(&backend);
            threads.push(std::thread::spawn(move || {
                let mut renderer =
                    MetalFrameRenderer::new(thread_backend, 32, 32).expect("thread renderer");
                for frame_index in 0..8 {
                    let frame = renderer
                        .render(
                            Rgba8::BLACK,
                            [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]],
                            Rgba8::RED,
                        )
                        .expect("thread frame");
                    assert!(
                        frame.status.is_completed(),
                        "thread {thread_index} frame {frame_index}"
                    );
                    assert_eq!(frame.pixel(16, 16), Some([255, 0, 0, 255]));
                }
                renderer.stats()
            }));
        }
        for thread in threads {
            let stats = thread.join().expect("renderer thread");
            assert_eq!(stats.frames, 8);
            assert_eq!(stats.target_allocations, 1);
            assert_eq!(stats.buffer_allocations, 2);
            assert_eq!(stats.queue_allocations, 1);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_renderer_retains_the_backend_and_drains_a_pending_frame_on_drop() {
        let backend = Arc::new(backend());
        let mut renderer = MetalFrameRenderer::new(Arc::clone(&backend), 32, 32)
            .expect("renderer with retained backend");
        drop(backend);
        let frame = renderer
            .render(
                Rgba8::BLACK,
                [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]],
                Rgba8::RED,
            )
            .expect("frame after the caller dropped the backend");
        assert_eq!(frame.pixel(16, 16), Some([255, 0, 0, 255]));

        renderer
            .submit(
                Rgba8::BLACK,
                [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]],
                Rgba8::RED,
            )
            .expect("pending frame");
        drop(renderer);

        // A new renderer proves the dropped renderer did not leave the device or queue unusable.
        let backend = Arc::new(self::backend());
        let mut next = MetalFrameRenderer::new(backend, 32, 32).expect("next renderer");
        let frame = next
            .render(
                Rgba8::BLACK,
                [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]],
                Rgba8::RED,
            )
            .expect("frame after early drop");
        assert_eq!(frame.pixel(16, 16), Some([255, 0, 0, 255]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_metal_command_list_keeps_clear_draw_order_and_overlap() {
        let backend = Arc::new(backend());
        let mut renderer = MetalFrameRenderer::new(Arc::clone(&backend), 16, 16).expect("renderer");
        let fullscreen = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]];
        let small = [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]];
        let frame = renderer
            .render_commands(&[
                MetalRenderCommand::Clear {
                    color: Rgba8::BLACK,
                },
                MetalRenderCommand::DrawTriangle {
                    vertices_ndc: fullscreen,
                    color: Rgba8::RED,
                },
                MetalRenderCommand::DrawTriangle {
                    vertices_ndc: small,
                    color: Rgba8::rgb(0, 0, 255),
                },
            ])
            .expect("ordered display list");
        assert!(frame.status.is_completed());
        assert_eq!(frame.draws, 2);
        assert_eq!(frame.pixel(1, 1), Some([255, 0, 0, 255]));
        assert_eq!(frame.pixel(8, 8), Some([0, 0, 255, 255]));
        assert_eq!(frame.pixels_other_than(Rgba8::BLACK), 16 * 16);

        // A draw-only list loads the previous target contents, so old pixels survive outside
        // the new triangle. This exercises the load action rather than an implicit clear.
        let frame = renderer
            .render_commands(&[MetalRenderCommand::DrawTriangle {
                vertices_ndc: small,
                color: Rgba8::rgb(0, 128, 0),
            }])
            .expect("draw-only display list");
        assert_eq!(frame.draws, 1);
        assert_eq!(frame.pixel(1, 1), Some([255, 0, 0, 255]));
        assert_eq!(frame.pixel(8, 8), Some([0, 128, 0, 255]));

        // A leading draw on a fresh target defines the background as opaque black instead of
        // reading undefined shared-texture pixels.
        let mut fresh =
            MetalFrameRenderer::new(Arc::clone(&backend), 16, 16).expect("fresh renderer");
        let frame = fresh
            .render_commands(&[MetalRenderCommand::DrawTriangle {
                vertices_ndc: small,
                color: Rgba8::rgb(0, 128, 0),
            }])
            .expect("draw-only list on a fresh target");
        assert_eq!(frame.pixel(1, 1), Some([0, 0, 0, 255]));
        assert_eq!(frame.pixel(8, 8), Some([0, 128, 0, 255]));

        // A later clear in the same list overwrites earlier draws.
        let frame = renderer
            .render_commands(&[
                MetalRenderCommand::Clear {
                    color: Rgba8::BLACK,
                },
                MetalRenderCommand::DrawTriangle {
                    vertices_ndc: fullscreen,
                    color: Rgba8::RED,
                },
                MetalRenderCommand::Clear {
                    color: Rgba8::rgb(255, 255, 255),
                },
            ])
            .expect("clear after draw");
        assert_eq!(frame.draws, 1);
        assert_eq!(frame.pixels_other_than(Rgba8::rgb(255, 255, 255)), 0);

        let stats = renderer.stats();
        assert_eq!(stats.frames, 3);
        assert_eq!(stats.submissions, 3);
        assert_eq!(stats.target_allocations, 1);
        assert_eq!(stats.buffer_allocations, 2);
        assert_eq!(stats.queue_allocations, 1);
        assert!(!renderer.has_pending_frame());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_metal_command_list_refuses_empty_and_oversized_lists() {
        let backend = Arc::new(backend());
        let mut renderer = MetalFrameRenderer::new(backend, 16, 16).expect("renderer");
        assert!(matches!(
            renderer.submit_commands(&[]),
            Err(GpuError::Submission(_))
        ));
        let oversized = vec![
            MetalRenderCommand::Clear {
                color: Rgba8::BLACK
            };
            MAX_RENDER_COMMANDS_PER_SUBMIT + 1
        ];
        assert!(matches!(
            renderer.submit_commands(&oversized),
            Err(GpuError::Submission(_))
        ));
        assert!(!renderer.has_pending_frame());
        assert_eq!(renderer.stats().submissions, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_metal_renderer_grows_buffers_for_large_display_lists() {
        let backend = Arc::new(backend());
        let mut renderer = MetalFrameRenderer::new(backend, 16, 16).expect("renderer");
        let small = [[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]];
        let commands: Vec<MetalRenderCommand> = (0..20)
            .map(|index| MetalRenderCommand::DrawTriangle {
                vertices_ndc: small,
                color: if index % 2 == 0 {
                    Rgba8::RED
                } else {
                    Rgba8::rgb(0, 128, 0)
                },
            })
            .collect();
        let frame = renderer
            .render_commands(&commands)
            .expect("large draw list");
        assert_eq!(frame.draws, 20);
        assert_eq!(frame.pixel(8, 8), Some([0, 128, 0, 255]));
        assert_eq!(frame.pixel(1, 1), Some([0, 0, 0, 255]));
        let stats = renderer.stats();
        assert_eq!(stats.buffer_allocations, 4);
        assert_eq!(stats.target_allocations, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_metal_swapchain_ring_keeps_targets_and_buffers_separate_in_flight() {
        let backend = Arc::new(backend());
        let mut renderer = MetalFrameRenderer::new_swapchain(Arc::clone(&backend), 16, 16, 2)
            .expect("double-buffered renderer");
        let stats = renderer.stats();
        assert_eq!(stats.target_allocations, 2);
        assert_eq!(stats.buffer_allocations, 4);
        assert_eq!(stats.queue_allocations, 1);

        renderer
            .submit_commands(&[MetalRenderCommand::Clear { color: Rgba8::RED }])
            .expect("first in-flight frame");
        renderer
            .submit_commands(&[MetalRenderCommand::Clear {
                color: Rgba8::rgb(0, 0, 255),
            }])
            .expect("second in-flight frame");
        assert_eq!(renderer.frames_in_flight(), 2);
        assert!(
            matches!(
                renderer.submit_commands(&[MetalRenderCommand::Clear {
                    color: Rgba8::rgb(0, 128, 0)
                }]),
                Err(GpuError::Submission(_))
            ),
            "a third submit must wait until a target is free"
        );

        let first = renderer.wait().expect("first completed frame");
        assert_eq!(first.pixel(0, 0), Some([255, 0, 0, 255]));
        let second = renderer.wait().expect("second completed frame");
        assert_eq!(second.pixel(0, 0), Some([0, 0, 255, 255]));
        assert_eq!(renderer.frames_in_flight(), 0);

        let third = renderer
            .render_commands(&[MetalRenderCommand::Clear {
                color: Rgba8::rgb(0, 128, 0),
            }])
            .expect("reused target after waits");
        assert_eq!(third.pixel(0, 0), Some([0, 128, 0, 255]));
        let stats = renderer.stats();
        assert_eq!(stats.frames, 3);
        assert_eq!(stats.submissions, 3);
        assert_eq!(stats.waits, 3);
        assert_eq!(stats.target_allocations, 2);
        assert_eq!(stats.buffer_allocations, 4);

        assert!(matches!(
            MetalFrameRenderer::new_swapchain(Arc::clone(&backend), 16, 16, 1),
            Err(GpuError::Resource(_))
        ));
        assert!(matches!(
            MetalFrameRenderer::new_swapchain(backend, 16, 16, 4),
            Err(GpuError::Resource(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_reusable_renderer_refuses_invalid_sizes() {
        let backend = Arc::new(backend());
        assert!(matches!(
            MetalFrameRenderer::new(backend, 0, 64),
            Err(GpuError::InvalidSize(0, 64))
        ));
        let backend = Arc::new(self::backend());
        assert!(matches!(
            MetalFrameRenderer::new(backend, 64, 16_385),
            Err(GpuError::InvalidSize(64, 16_385))
        ));
    }
}
