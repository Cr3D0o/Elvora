//! A deterministic software GPU for bring-up and tests.
//!
//! It is not an AGC/PM4 implementation. It is the platform contract the command processor will
//! target first: a clear, a triangle, and a readable RGBA frame. A Metal backend can implement
//! the same interface without changing the runtime.

use std::fmt;

#[cfg(target_os = "macos")]
pub use crate::metal_backend::{
    MetalBackend, MetalBuffer, MetalBufferCopy, MetalCommandQueue, MetalCommandStatus,
    MetalComputePipeline, MetalComputeRun, MetalDrawBlend, MetalDrawConstant, MetalDrawScissor,
    MetalDrawStage,
    MetalDrawViewport, MetalFence, MetalFrame, MetalFrameInfo, MetalFrameRenderer,
    MetalFrameRendererStats, MetalGuestDraw, MetalGuestRenderPipeline, MetalInfo,
    MetalPresentedFrame, MetalRenderCommand, MetalRenderTargetClear, MetalResourceStorage,
    MetalShaderStats, MetalSubmission, MetalTexture, MetalTextureSpec, MetalTextureType,
    ShaderCompileHandle, MAX_RENDER_COMMANDS_PER_SUBMIT,
};
#[cfg(target_os = "macos")]
pub use crate::presenter::{
    fill_synthetic_frame, rgba8_byte_len, synthetic_frame, MetalPresenter, MetalPresenterConfig,
    MetalPresenterStats, PresentOutcome,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const RED: Self = Self::rgb(255, 0, 0);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Debug)]
pub struct Framebuffer {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Framebuffer {
    pub fn new(width: u32, height: u32) -> Result<Self, GpuError> {
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return Err(GpuError::InvalidSize(width, height));
        }
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(GpuError::InvalidSize(width, height))?;
        Ok(Self {
            width,
            height,
            pixels: vec![0; len],
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn clear(&mut self, color: Rgba8) {
        for pixel in self.pixels.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[color.r, color.g, color.b, color.a]);
        }
    }

    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgba8> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let at = ((y as usize * self.width as usize) + x as usize) * 4;
        Some(Rgba8 {
            r: self.pixels[at],
            g: self.pixels[at + 1],
            b: self.pixels[at + 2],
            a: self.pixels[at + 3],
        })
    }

    fn set(&mut self, x: u32, y: u32, color: Rgba8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let at = ((y as usize * self.width as usize) + x as usize) * 4;
        self.pixels[at..at + 4].copy_from_slice(&[color.r, color.g, color.b, color.a]);
    }
}

pub trait GpuBackend {
    fn framebuffer(&self) -> &Framebuffer;
    fn clear(&mut self, color: Rgba8);
    fn draw_triangle(&mut self, vertices: [Vec2; 3], color: Rgba8);
    fn present(&mut self) -> Result<(), GpuError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuError {
    InvalidSize(u32, u32),
    Present(String),
    /// A real Metal allocation was refused or would be invalid. No substitute is created.
    Resource(String),
    /// Metal could not allocate the requested buffer or texture. Callers may reclaim idle
    /// caches and retry once; no substitute resource is created.
    OutOfMemory(String),
    /// A Metal command queue or command-buffer submission was invalid or did not complete.
    Submission(String),
    /// Apple's Metal compiler or pipeline compiler rejected a shader.
    Shader(String),
    /// Fence creation, signalling or waiting was invalid, or Metal reported a synchronization
    /// failure. This is never converted into a completed fence value.
    Synchronization(String),
    /// Metal has no usable system device. This is never replaced by a software GPU.
    Unavailable(String),
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize(width, height) => {
                write!(f, "invalid framebuffer size {width}x{height}")
            }
            Self::Present(message) => f.write_str(message),
            Self::Resource(message) | Self::OutOfMemory(message) => f.write_str(message),
            Self::Submission(message) => f.write_str(message),
            Self::Shader(message) => f.write_str(message),
            Self::Synchronization(message) => f.write_str(message),
            Self::Unavailable(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for GpuError {}

#[derive(Debug)]
pub struct SoftwareGpu {
    frame: Framebuffer,
}

impl SoftwareGpu {
    pub fn new(width: u32, height: u32) -> Result<Self, GpuError> {
        Ok(Self {
            frame: Framebuffer::new(width, height)?,
        })
    }
}

impl GpuBackend for SoftwareGpu {
    fn framebuffer(&self) -> &Framebuffer {
        &self.frame
    }

    fn clear(&mut self, color: Rgba8) {
        self.frame.clear(color);
    }

    fn draw_triangle(&mut self, vertices: [Vec2; 3], color: Rgba8) {
        let min_x = vertices
            .iter()
            .map(|point| point.x)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.0) as u32;
        let min_y = vertices
            .iter()
            .map(|point| point.y)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.0) as u32;
        let max_x = vertices
            .iter()
            .map(|point| point.x)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .min(self.frame.width as f32 - 1.0) as u32;
        let max_y = vertices
            .iter()
            .map(|point| point.y)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .min(self.frame.height as f32 - 1.0) as u32;

        let area = edge(vertices[0], vertices[1], vertices[2]);
        if area.abs() < f32::EPSILON {
            return;
        }
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let point = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                let a = edge(vertices[1], vertices[2], point) / area;
                let b = edge(vertices[2], vertices[0], point) / area;
                let c = edge(vertices[0], vertices[1], point) / area;
                if a >= 0.0 && b >= 0.0 && c >= 0.0 {
                    self.frame.set(x, y, color);
                }
            }
        }
    }

    fn present(&mut self) -> Result<(), GpuError> {
        Ok(())
    }
}

fn edge(a: Vec2, b: Vec2, c: Vec2) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clears_and_rasterizes_a_triangle() {
        let mut gpu = SoftwareGpu::new(16, 16).expect("gpu");
        gpu.clear(Rgba8::BLACK);
        gpu.draw_triangle(
            [
                Vec2::new(1.0, 1.0),
                Vec2::new(14.0, 1.0),
                Vec2::new(1.0, 14.0),
            ],
            Rgba8::RED,
        );
        assert_eq!(gpu.framebuffer().pixel(2, 2), Some(Rgba8::RED));
        assert_eq!(gpu.framebuffer().pixel(15, 15), Some(Rgba8::BLACK));
        gpu.present().expect("present");
    }

    #[test]
    fn rejects_empty_frames() {
        assert!(matches!(
            SoftwareGpu::new(0, 16),
            Err(GpuError::InvalidSize(0, 16))
        ));
    }
}
