//! Software 2D renderer for Elvora: Open Road.
//!
//! All visuals are produced by the game's own code: filled polygons, circles,
//! bitmapped text from [`crate::font`], and a deterministic world layout. The
//! renderer writes tightly packed RGBA8 pixels into a reusable buffer.

use crate::font;
use crate::sim::{
    car_corners, grid_coord, Beacon, BlockKind, Game, Rect, Vec2, BLOCKS, GRID, TILE, WORLD_SIZE,
};
use std::ops::{Add, Sub};

const PI: f32 = std::f32::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

const ROAD: Color = Color::rgb(26, 30, 43);
const ROAD_SHEEN: Color = Color::rgb(30, 35, 50);
const SIDEWALK: Color = Color::rgb(52, 57, 74);
const SIDEWALK_EDGE: Color = Color::rgb(70, 76, 96);
const LANE: Color = Color::rgba(232, 207, 150, 170);
const CROSSWALK: Color = Color::rgba(214, 222, 236, 105);
const CONCRETE: Color = Color::rgb(39, 44, 59);
const PARK_GRASS: Color = Color::rgb(29, 65, 54);
const PARK_GRASS_LIGHT: Color = Color::rgb(38, 84, 68);
const PARK_PATH: Color = Color::rgb(92, 86, 79);
const WATER: Color = Color::rgb(27, 79, 105);
const WATER_LIGHT: Color = Color::rgb(67, 139, 161);
const LOT: Color = Color::rgb(23, 27, 38);
const PLAZA: Color = Color::rgb(66, 68, 87);
const WHITE: Color = Color::rgb(244, 247, 255);
const CYAN: Color = Color::rgb(96, 226, 232);
const GOLD: Color = Color::rgb(255, 205, 92);
const PANEL: Color = Color::rgba(9, 13, 22, 205);
const PANEL_EDGE: Color = Color::rgba(140, 160, 200, 110);

const BUILDING_PALETTES: [([u8; 3], [u8; 3], [u8; 3]); 6] = [
    ([58, 70, 96], [90, 106, 140], [36, 44, 62]),
    ([94, 62, 65], [132, 90, 88], [58, 38, 43]),
    ([42, 82, 91], [76, 130, 136], [26, 54, 62]),
    ([98, 86, 69], [136, 120, 96], [60, 52, 42]),
    ([79, 58, 92], [114, 86, 130], [49, 36, 58]),
    ([62, 66, 79], [97, 103, 118], [39, 42, 52]),
];

const CAR_PALETTES: [Color; 6] = [
    Color::rgb(232, 78, 95),
    Color::rgb(238, 177, 72),
    Color::rgb(72, 176, 208),
    Color::rgb(228, 230, 238),
    Color::rgb(132, 210, 142),
    Color::rgb(166, 124, 232),
];

const TREE_PALETTES: [([u8; 3], [u8; 3]); 4] = [
    ([33, 88, 68], [62, 134, 96]),
    ([42, 94, 63], [79, 145, 87]),
    ([29, 78, 79], [58, 124, 122]),
    ([57, 92, 58], [102, 145, 82]),
];

/// A reusable software renderer that owns one RGBA pixel buffer.
pub struct Renderer {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Renderer {
    pub fn new(width: u32, height: u32) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        }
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

    pub fn render(&mut self, game: &Game) {
        let mut canvas = Canvas {
            pixels: &mut self.pixels,
            w: self.width as i32,
            h: self.height as i32,
        };
        draw_scene(&mut canvas, game);
    }
}

struct Canvas<'a> {
    pixels: &'a mut [u8],
    w: i32,
    h: i32,
}

/// Precomputed blend terms for one source colour. Translucent fills reuse these
/// terms for every pixel instead of recomputing them in each inner-loop step.
#[derive(Clone, Copy)]
struct Paint {
    color: Color,
    inv: u32,
    r: u32,
    g: u32,
    b: u32,
}

#[derive(Clone, Copy)]
struct PixelRect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Paint {
    #[inline]
    fn new(color: Color) -> Self {
        let src_a = u32::from(color.a);
        let inv = 255 - src_a;
        Self {
            color,
            inv,
            r: u32::from(color.r) * src_a,
            g: u32::from(color.g) * src_a,
            b: u32::from(color.b) * src_a,
        }
    }
}

/// Exact `value / 255` for every blend numerator (`value <= 255 * 255`).
#[inline]
fn div255(value: u32) -> u32 {
    (value + 1 + (value >> 8)) >> 8
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn blend_lanes_neon(
    dst: std::arch::aarch64::uint8x16_t,
    base: u16,
    inv: std::arch::aarch64::uint16x8_t,
    one: std::arch::aarch64::uint16x8_t,
) -> std::arch::aarch64::uint8x16_t {
    use std::arch::aarch64::*;
    // SAFETY: NEON is part of the aarch64 baseline.
    unsafe {
        let base = vdupq_n_u16(base);
        let lo_n = vaddq_u16(vmulq_u16(vmovl_u8(vget_low_u8(dst)), inv), base);
        let hi_n = vaddq_u16(vmulq_u16(vmovl_u8(vget_high_u8(dst)), inv), base);
        let lo = vshrq_n_u16::<8>(vaddq_u16(vaddq_u16(lo_n, one), vshrq_n_u16::<8>(lo_n)));
        let hi = vshrq_n_u16::<8>(vaddq_u16(vaddq_u16(hi_n, one), vshrq_n_u16::<8>(hi_n)));
        vcombine_u8(vmovn_u16(lo), vmovn_u16(hi))
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn paint_opaque_span(slice: &mut [u8], color: Color) {
    use std::arch::aarch64::*;
    let pattern = [
        color.r, color.g, color.b, 255, color.r, color.g, color.b, 255, color.r, color.g, color.b,
        255, color.r, color.g, color.b, 255,
    ];
    let pixel = [color.r, color.g, color.b, 255];
    if slice.len() < 16 {
        for tail in slice.chunks_exact_mut(4) {
            tail.copy_from_slice(&pixel);
        }
        return;
    }
    let whole = slice.len() - slice.len() % 16;
    let (body, tail) = slice.split_at_mut(whole);
    // SAFETY: NEON is part of the aarch64 baseline; loads are aligned to 1 byte.
    unsafe {
        let value = vld1q_u8(pattern.as_ptr());
        for chunk in body.chunks_exact_mut(16) {
            vst1q_u8(chunk.as_mut_ptr(), value);
        }
    }
    for tail in tail.chunks_exact_mut(4) {
        tail.copy_from_slice(&pixel);
    }
}

/// Scalar exact blend for short spans and tails. Destination alpha stays 255.
#[inline]
fn paint_translucent_scalar(slice: &mut [u8], paint: Paint) {
    let inv = paint.inv;
    let r = paint.r;
    let g = paint.g;
    let b = paint.b;
    for pixel in slice.chunks_exact_mut(4) {
        pixel[0] = div255(r + u32::from(pixel[0]) * inv) as u8;
        pixel[1] = div255(g + u32::from(pixel[1]) * inv) as u8;
        pixel[2] = div255(b + u32::from(pixel[2]) * inv) as u8;
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn paint_translucent_span(slice: &mut [u8], paint: Paint) {
    use std::arch::aarch64::*;
    // Destination alpha stays 255: the scene starts with an opaque full-screen
    // fill and every blend over an opaque pixel keeps alpha at 255. Only RGB is
    // read and written here.
    if slice.len() < 64 {
        paint_translucent_scalar(slice, paint);
        return;
    }
    let whole = slice.len() - slice.len() % 64;
    let (body, tail) = slice.split_at_mut(whole);
    // SAFETY: NEON is part of the aarch64 baseline; slice length is a multiple of 4.
    unsafe {
        let inv = vdupq_n_u16(paint.inv as u16);
        let one = vdupq_n_u16(1);
        for chunk in body.chunks_exact_mut(64) {
            let ptr = chunk.as_mut_ptr();
            let px = vld4q_u8(ptr);
            let r = blend_lanes_neon(px.0, paint.r as u16, inv, one);
            let g = blend_lanes_neon(px.1, paint.g as u16, inv, one);
            let b = blend_lanes_neon(px.2, paint.b as u16, inv, one);
            vst4q_u8(ptr, uint8x16x4_t(r, g, b, px.3));
        }
    }
    paint_translucent_scalar(tail, paint);
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn paint_opaque_span(slice: &mut [u8], color: Color) {
    let value = [color.r, color.g, color.b, 255];
    for pixel in slice.chunks_exact_mut(4) {
        pixel.copy_from_slice(&value);
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn paint_translucent_span(slice: &mut [u8], paint: Paint) {
    // Destination alpha stays 255: the scene starts with an opaque full-screen
    // fill and every blend over an opaque pixel keeps alpha at 255.
    paint_translucent_scalar(slice, paint);
}

impl<'a> Canvas<'a> {
    /// Blend one in-bounds pixel. Callers clip rectangles, circles and polygons first.
    #[inline]
    fn blend_at(&mut self, x: i32, y: i32, paint: Paint) {
        let at = ((y * self.w + x) * 4) as usize;
        let color = paint.color;
        if color.a == 255 {
            self.pixels[at] = color.r;
            self.pixels[at + 1] = color.g;
            self.pixels[at + 2] = color.b;
            self.pixels[at + 3] = 255;
            return;
        }
        let inv = paint.inv;
        self.pixels[at] = div255(paint.r + u32::from(self.pixels[at]) * inv) as u8;
        self.pixels[at + 1] = div255(paint.g + u32::from(self.pixels[at + 1]) * inv) as u8;
        self.pixels[at + 2] = div255(paint.b + u32::from(self.pixels[at + 2]) * inv) as u8;
    }

    /// Paint one in-bounds row span `x0..x1` with precomputed blend terms.
    #[inline]
    fn paint_span(&mut self, y: i32, x0: i32, x1: i32, paint: Paint) {
        let start = ((y * self.w + x0) * 4) as usize;
        let end = start + (x1 - x0) as usize * 4;
        let slice = &mut self.pixels[start..end];
        if paint.color.a == 255 {
            paint_opaque_span(slice, paint.color);
        } else {
            paint_translucent_span(slice, paint);
        }
    }

    /// Fast path for short spans such as text glyph runs, inlined at the call site.
    #[inline(always)]
    fn paint_small_span(&mut self, y: i32, x0: i32, x1: i32, paint: Paint) {
        let start = ((y * self.w + x0) * 4) as usize;
        let end = start + (x1 - x0) as usize * 4;
        let slice = &mut self.pixels[start..end];
        if paint.color.a == 255 {
            let pixel = [paint.color.r, paint.color.g, paint.color.b, 255];
            for tail in slice.chunks_exact_mut(4) {
                tail.copy_from_slice(&pixel);
            }
        } else {
            paint_translucent_scalar(slice, paint);
        }
    }

    #[inline]
    fn fill_span_clipped(&mut self, y: i32, x0: i32, x1: i32, paint: Paint) {
        let x0 = x0.max(0);
        let x1 = x1.min(self.w);
        if x0 < x1 {
            self.paint_span(y, x0, x1, paint);
        }
    }

    fn fill_paint_rect_i(&mut self, x: i32, y: i32, w: i32, h: i32, paint: Paint) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for row in y0..y1 {
            self.paint_span(row, x0, x1, paint);
        }
    }

    fn fill_rect_i(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        if w <= 0 || h <= 0 || color.a == 0 {
            return;
        }
        self.fill_paint_rect_i(x, y, w, h, Paint::new(color));
    }

    /// Fill the whole framebuffer with one opaque colour in a single pass.
    fn fill_opaque_frame(&mut self, color: Color) {
        debug_assert_eq!(color.a, 255);
        paint_opaque_span(self.pixels, color);
    }

    fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        self.fill_rect_i(
            x.floor() as i32,
            y.floor() as i32,
            w.ceil() as i32,
            h.ceil() as i32,
            color,
        );
    }

    /// Clipped integer pixel rectangle produced by [`Self::fill_rect`].
    fn rect_pixels(&self, x: f32, y: f32, w: f32, h: f32) -> PixelRect {
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let x1 = x0 + w.ceil() as i32;
        let y1 = y0 + h.ceil() as i32;
        PixelRect {
            x0: x0.clamp(0, self.w),
            y0: y0.clamp(0, self.h),
            x1: x1.clamp(0, self.w),
            y1: y1.clamp(0, self.h),
        }
    }

    /// Fill `rect` but skip `hole`, whose pixels a later opaque fill covers.
    fn fill_rect_avoiding(&mut self, rect: PixelRect, hole: PixelRect, color: Color) {
        if color.a == 0 || rect.x0 >= rect.x1 || rect.y0 >= rect.y1 {
            return;
        }
        let paint = Paint::new(color);
        let ix0 = rect.x0.max(hole.x0);
        let ix1 = rect.x1.min(hole.x1);
        let iy0 = rect.y0.max(hole.y0);
        let iy1 = rect.y1.min(hole.y1);
        let w = rect.x1 - rect.x0;
        if ix0 >= ix1 || iy0 >= iy1 {
            self.fill_paint_rect_i(rect.x0, rect.y0, w, rect.y1 - rect.y0, paint);
            return;
        }
        self.fill_paint_rect_i(rect.x0, rect.y0, w, iy0 - rect.y0, paint);
        self.fill_paint_rect_i(rect.x0, iy1, w, rect.y1 - iy1, paint);
        self.fill_paint_rect_i(rect.x0, iy0, ix0 - rect.x0, iy1 - iy0, paint);
        self.fill_paint_rect_i(ix1, iy0, rect.x1 - ix1, iy1 - iy0, paint);
    }

    fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32, thickness: i32, color: Color) {
        let x = x.floor() as i32;
        let y = y.floor() as i32;
        let w = w.ceil() as i32;
        let h = h.ceil() as i32;
        if w <= 0 || h <= 0 || thickness <= 0 {
            return;
        }
        let t = thickness.min(w).min(h);
        self.fill_rect_i(x, y, w, t, color);
        self.fill_rect_i(x, y + h - t, w, t, color);
        self.fill_rect_i(x, y + t, t, h - t * 2, color);
        self.fill_rect_i(x + w - t, y + t, t, h - t * 2, color);
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
        if radius <= 0.0 || color.a == 0 {
            return;
        }
        let cy_i = cy.round() as i32;
        let r = radius.ceil() as i32;
        let r2 = radius * radius;
        let y0 = (cy_i - r).max(0);
        let y1 = (cy_i + r).min(self.h - 1);
        let paint = Paint::new(color);
        for y in y0..=y1 {
            let dy = y as f32 - cy;
            let remain = r2 - dy * dy;
            if remain < 0.0 {
                continue;
            }
            let span = remain.sqrt();
            let xa = (cx - span).round() as i32;
            let xb = (cx + span).round() as i32;
            self.fill_span_clipped(y, xa, xb + 1, paint);
        }
    }

    /// Fill a circle but skip pixels inside `hole`, which a later opaque circle covers.
    #[allow(clippy::too_many_arguments)]
    fn fill_circle_avoiding(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        hole_cx: f32,
        hole_cy: f32,
        hole_radius: f32,
        color: Color,
    ) {
        if radius <= 0.0 || color.a == 0 {
            return;
        }
        let cy_i = cy.round() as i32;
        let r = radius.ceil() as i32;
        let r2 = radius * radius;
        let hole_cy_i = hole_cy.round() as i32;
        let hole_r = hole_radius.ceil() as i32;
        let hole_r2 = hole_radius * hole_radius;
        let y0 = (cy_i - r).max(0);
        let y1 = (cy_i + r).min(self.h - 1);
        let paint = Paint::new(color);
        for y in y0..=y1 {
            let dy = y as f32 - cy;
            let remain = r2 - dy * dy;
            if remain < 0.0 {
                continue;
            }
            let span = remain.sqrt();
            let xa = (cx - span).round() as i32;
            let xb = (cx + span).round() as i32;
            let hole_dy = y as f32 - hole_cy;
            let hole_remain = hole_r2 - hole_dy * hole_dy;
            if hole_radius > 0.0
                && y >= hole_cy_i - hole_r
                && y <= hole_cy_i + hole_r
                && hole_remain >= 0.0
            {
                let hole_span = hole_remain.sqrt();
                let ha = (hole_cx - hole_span).round() as i32;
                let hb = (hole_cx + hole_span).round() as i32;
                self.fill_span_clipped(y, xa, (xb + 1).min(ha), paint);
                self.fill_span_clipped(y, (hb + 1).max(xa), xb + 1, paint);
            } else {
                self.fill_span_clipped(y, xa, xb + 1, paint);
            }
        }
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, thickness: f32, color: Color) {
        if radius <= 0.0 || thickness <= 0.0 || color.a == 0 {
            return;
        }
        let cy_i = cy.round() as i32;
        let outer = radius.ceil() as i32;
        let inner = (radius - thickness).max(0.0);
        let outer2 = radius * radius;
        let inner2 = inner * inner;
        let y0 = (cy_i - outer).max(0);
        let y1 = (cy_i + outer).min(self.h - 1);
        let paint = Paint::new(color);
        for y in y0..=y1 {
            let dy = y as f32 - cy;
            let out_rem = outer2 - dy * dy;
            if out_rem < 0.0 {
                continue;
            }
            let outer_span = out_rem.sqrt();
            let xa = (cx - outer_span).round() as i32;
            let xb = (cx + outer_span).round() as i32;
            let in_rem = inner2 - dy * dy;
            if in_rem <= 0.0 {
                self.fill_span_clipped(y, xa, xb + 1, paint);
            } else {
                let inner_span = in_rem.sqrt();
                let ia = (cx - inner_span).round() as i32;
                let ib = (cx + inner_span).round() as i32;
                self.fill_span_clipped(y, xa, ia + 1, paint);
                self.fill_span_clipped(y, ib, xb + 1, paint);
            }
        }
    }

    fn fill_ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, color: Color) {
        if rx <= 0.0 || ry <= 0.0 || color.a == 0 {
            return;
        }
        let y0 = (cy - ry).floor() as i32;
        let y1 = (cy + ry).ceil() as i32;
        let y0 = y0.max(0);
        let y1 = y1.min(self.h - 1);
        let paint = Paint::new(color);
        for y in y0..=y1 {
            let ny = (y as f32 - cy) / ry;
            let remain = 1.0 - ny * ny;
            if remain < 0.0 {
                continue;
            }
            let span = rx * remain.sqrt();
            let xa = (cx - span).round() as i32;
            let xb = (cx + span).round() as i32;
            self.fill_span_clipped(y, xa, xb + 1, paint);
        }
    }

    /// Fill an ellipse but skip pixels inside an opaque circle drawn later.
    #[allow(clippy::too_many_arguments)]
    fn fill_ellipse_avoiding_circle(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        hole_cx: f32,
        hole_cy: f32,
        hole_radius: f32,
        color: Color,
    ) {
        if rx <= 0.0 || ry <= 0.0 || color.a == 0 {
            return;
        }
        let y0 = ((cy - ry).floor() as i32).max(0);
        let y1 = ((cy + ry).ceil() as i32).min(self.h - 1);
        let hole_cy_i = hole_cy.round() as i32;
        let hole_r = hole_radius.ceil() as i32;
        let hole_r2 = hole_radius * hole_radius;
        let paint = Paint::new(color);
        for y in y0..=y1 {
            let ny = (y as f32 - cy) / ry;
            let remain = 1.0 - ny * ny;
            if remain < 0.0 {
                continue;
            }
            let span = rx * remain.sqrt();
            let xa = (cx - span).round() as i32;
            let xb = (cx + span).round() as i32;
            let hole_dy = y as f32 - hole_cy;
            let hole_remain = hole_r2 - hole_dy * hole_dy;
            if hole_radius > 0.0
                && y >= hole_cy_i - hole_r
                && y <= hole_cy_i + hole_r
                && hole_remain >= 0.0
            {
                let hole_span = hole_remain.sqrt();
                let ha = (hole_cx - hole_span).round() as i32;
                let hb = (hole_cx + hole_span).round() as i32;
                self.fill_span_clipped(y, xa, (xb + 1).min(ha), paint);
                self.fill_span_clipped(y, (hb + 1).max(xa), xb + 1, paint);
            } else {
                self.fill_span_clipped(y, xa, xb + 1, paint);
            }
        }
    }

    /// Fill an ellipse but skip pixels inside another ellipse drawn later with
    /// an opaque colour.
    #[allow(clippy::too_many_arguments)]
    fn fill_ellipse_avoiding_ellipse(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        hole_cx: f32,
        hole_cy: f32,
        hole_rx: f32,
        hole_ry: f32,
        color: Color,
    ) {
        if rx <= 0.0 || ry <= 0.0 || color.a == 0 {
            return;
        }
        let y0 = ((cy - ry).floor() as i32).max(0);
        let y1 = ((cy + ry).ceil() as i32).min(self.h - 1);
        let hole_y0 = (hole_cy - hole_ry).floor() as i32;
        let hole_y1 = (hole_cy + hole_ry).ceil() as i32;
        let paint = Paint::new(color);
        for y in y0..=y1 {
            let ny = (y as f32 - cy) / ry;
            let remain = 1.0 - ny * ny;
            if remain < 0.0 {
                continue;
            }
            let span = rx * remain.sqrt();
            let xa = (cx - span).round() as i32;
            let xb = (cx + span).round() as i32;
            let hole_ny = (y as f32 - hole_cy) / hole_ry;
            let hole_remain = 1.0 - hole_ny * hole_ny;
            if hole_rx > 0.0 && hole_ry > 0.0 && y >= hole_y0 && y <= hole_y1 && hole_remain >= 0.0
            {
                let hole_span = hole_rx * hole_remain.sqrt();
                let ha = (hole_cx - hole_span).round() as i32;
                let hb = (hole_cx + hole_span).round() as i32;
                self.fill_span_clipped(y, xa, (xb + 1).min(ha), paint);
                self.fill_span_clipped(y, (hb + 1).max(xa), xb + 1, paint);
            } else {
                self.fill_span_clipped(y, xa, xb + 1, paint);
            }
        }
    }

    fn fill_polygon(&mut self, points: &[Vec2], color: Color) {
        if points.len() < 3 || color.a == 0 {
            return;
        }
        let min_x = points.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
        let max_x = points.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
        let min_y = points.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
        let max_y = points.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
        let x0 = (min_x.floor() as i32).max(0);
        let x1 = (max_x.ceil() as i32).min(self.w - 1);
        let y0 = (min_y.floor() as i32).max(0);
        let y1 = (max_y.ceil() as i32).min(self.h - 1);
        if x0 > x1 || y0 > y1 {
            return;
        }
        let paint = Paint::new(color);

        // Every polygon drawn today has three or four vertices. A fixed-size loop
        // lets the compiler keep every edge term in registers; larger polygons use
        // the generic path below.
        match points.len() {
            3 => {
                self.fill_polygon_edges::<3>(points, x0, x1, y0, y1, paint);
                return;
            }
            4 => {
                self.fill_polygon_edges::<4>(points, x0, x1, y0, y1, paint);
                return;
            }
            _ => {}
        }
        let n = points.len();

        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            for x in x0..=x1 {
                let px = x as f32 + 0.5;
                let mut has_pos = false;
                let mut has_neg = false;
                let mut inside = true;
                for i in 0..n {
                    let a = points[i];
                    let b = points[(i + 1) % n];
                    let cross = (b.x - a.x) * (py - a.y) - (b.y - a.y) * (px - a.x);
                    if cross > 0.001 {
                        has_pos = true;
                    } else if cross < -0.001 {
                        has_neg = true;
                    }
                    if has_pos && has_neg {
                        inside = false;
                        break;
                    }
                }
                if inside {
                    self.blend_at(x, y, paint);
                }
            }
        }
    }

    fn fill_polygon_edges<const N: usize>(
        &mut self,
        points: &[Vec2],
        x0: i32,
        x1: i32,
        y0: i32,
        y1: i32,
        paint: Paint,
    ) {
        let mut edge_dx = [0.0_f32; N];
        let mut edge_dy = [0.0_f32; N];
        let mut edge_ax = [0.0_f32; N];
        let mut edge_ay = [0.0_f32; N];
        for i in 0..N {
            let a = points[i];
            let b = points[(i + 1) % N];
            edge_dx[i] = b.x - a.x;
            edge_dy[i] = b.y - a.y;
            edge_ax[i] = a.x;
            edge_ay[i] = a.y;
        }
        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            let mut row_const = [0.0_f32; N];
            for i in 0..N {
                row_const[i] = edge_dx[i] * (py - edge_ay[i]);
            }
            let mut span_start: Option<i32> = None;
            for x in x0..=x1 {
                let px = x as f32 + 0.5;
                let mut has_pos = false;
                let mut has_neg = false;
                let mut inside = true;
                for i in 0..N {
                    let cross = row_const[i] - edge_dy[i] * (px - edge_ax[i]);
                    if cross > 0.001 {
                        has_pos = true;
                    } else if cross < -0.001 {
                        has_neg = true;
                    }
                    if has_pos && has_neg {
                        inside = false;
                        break;
                    }
                }
                if inside {
                    if span_start.is_none() {
                        span_start = Some(x);
                    }
                } else if let Some(start) = span_start.take() {
                    self.paint_span(y, start, x, paint);
                }
            }
            if let Some(start) = span_start {
                self.paint_span(y, start, x1 + 1, paint);
            }
        }
    }

    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: i32, color: Color) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
        let t = thickness.max(1);
        for step in 0..=steps {
            let t_f = step as f32 / steps as f32;
            let x = (x0 + dx * t_f).round() as i32;
            let y = (y0 + dy * t_f).round() as i32;
            self.fill_rect_i(x - t / 2, y - t / 2, t, t, color);
        }
    }

    fn text(&mut self, x: i32, y: i32, text: &str, scale: i32, color: Color) {
        let scale = scale.max(1);
        if color.a == 0 {
            return;
        }
        let paint = Paint::new(color);
        let mut cursor = x;
        for ch in text.chars() {
            if cursor >= self.w || cursor + 5 * scale <= 0 {
                cursor += 6 * scale;
                continue;
            }
            let rows = font::glyph(ch);
            for (row, bits) in rows.iter().enumerate() {
                let py = y + row as i32 * scale;
                if py >= self.h || py + scale <= 0 {
                    continue;
                }
                let y0 = py.max(0);
                let y1 = (py + scale).min(self.h);
                let mut col = 0u32;
                while col < 5 {
                    if bits & (1 << (4 - col)) == 0 {
                        col += 1;
                        continue;
                    }
                    let start = col;
                    while col < 5 && bits & (1 << (4 - col)) != 0 {
                        col += 1;
                    }
                    let px = cursor + start as i32 * scale;
                    let pw = (col - start) as i32 * scale;
                    let x0 = px.max(0);
                    let x1 = (px + pw).min(self.w);
                    if x0 < x1 {
                        for row_y in y0..y1 {
                            self.paint_small_span(row_y, x0, x1, paint);
                        }
                    }
                }
            }
            cursor += 6 * scale;
        }
    }

    fn text_shadow(&mut self, x: i32, y: i32, text: &str, scale: i32, color: Color) {
        let offset = (scale / 2).max(1);
        self.text(
            x + offset,
            y + offset,
            text,
            scale,
            Color::rgba(3, 5, 10, 190),
        );
        self.text(x, y, text, scale, color);
    }
}

fn rgb3(palette: [u8; 3], scale: f32) -> Color {
    Color::rgb(
        (palette[0] as f32 * scale).min(255.0) as u8,
        (palette[1] as f32 * scale).min(255.0) as u8,
        (palette[2] as f32 * scale).min(255.0) as u8,
    )
}

fn draw_scene(canvas: &mut Canvas, game: &Game) {
    let cam = game.camera;
    let vw = canvas.w as f32;
    let vh = canvas.h as f32;
    let background = Color::rgb(13, 17, 27);
    if vw > WORLD_SIZE || vh > WORLD_SIZE {
        canvas.fill_opaque_frame(background);
    } else {
        // Road and block tiles cover the world, but f32 rounding can leave a
        // one-pixel gap between adjacent tile columns or rows. Paint the
        // background only in those gaps so covered pixels are written once.
        let mut covered_end = i32::MIN;
        for i in 0..(GRID + BLOCKS) {
            let (x0, x1) = if i % 2 == 0 {
                let k = i / 2;
                let x0 = (((k * 8) as f32 * TILE) - cam.x).floor() as i32;
                (x0, x0 + (2.0 * TILE).ceil() as i32)
            } else {
                let bx = i / 2;
                let x0 = (((bx * 8 + 2) as f32 * TILE) - cam.x).floor() as i32;
                (x0, x0 + (6.0 * TILE).ceil() as i32)
            };
            if covered_end != i32::MIN && x0 > covered_end {
                let gx0 = covered_end.max(0);
                let gx1 = x0.min(canvas.w);
                if gx0 < gx1 {
                    canvas.fill_rect_i(gx0, 0, gx1 - gx0, canvas.h, background);
                }
            }
            covered_end = if covered_end == i32::MIN {
                x1
            } else {
                covered_end.max(x1)
            };
        }
        covered_end = i32::MIN;
        for i in 0..(GRID + BLOCKS) {
            let (y0, y1) = if i % 2 == 0 {
                let k = i / 2;
                let y0 = (((k * 8) as f32 * TILE) - cam.y).floor() as i32;
                (y0, y0 + (2.0 * TILE).ceil() as i32)
            } else {
                let by = i / 2;
                let y0 = (((by * 8 + 2) as f32 * TILE) - cam.y).floor() as i32;
                (y0, y0 + (6.0 * TILE).ceil() as i32)
            };
            if covered_end != i32::MIN && y0 > covered_end {
                let gy0 = covered_end.max(0);
                let gy1 = y0.min(canvas.h);
                if gy0 < gy1 {
                    canvas.fill_rect_i(0, gy0, canvas.w, gy1 - gy0, background);
                }
            }
            covered_end = if covered_end == i32::MIN {
                y1
            } else {
                covered_end.max(y1)
            };
        }
    }
    let bounds = Rect::new(cam.x - 40.0, cam.y - 40.0, vw + 80.0, vh + 80.0);
    let visible = |x: f32, y: f32, w: f32, h: f32| -> bool {
        x + w >= bounds.x
            && x <= bounds.x + bounds.w
            && y + h >= bounds.y
            && y <= bounds.y + bounds.h
    };
    let sx = |x: f32| x - cam.x;
    let sy = |y: f32| y - cam.y;

    // 1. Road network and markings.
    for k in 0..GRID {
        let start = (k * 8) as f32 * TILE;
        let width = 2.0 * TILE;
        if visible(start, cam.y, width, vh) {
            let road = canvas.rect_pixels(sx(start), 0.0, width, vh);
            let sheen = canvas.rect_pixels(sx(grid_coord(k) - 24.0), 0.0, 48.0, vh);
            canvas.fill_rect_avoiding(road, sheen, ROAD);
        }
        if visible(cam.x, start, vw, width) {
            let road = canvas.rect_pixels(0.0, sy(start), vw, width);
            let sheen = canvas.rect_pixels(0.0, sy(grid_coord(k) - 24.0), vw, 48.0);
            canvas.fill_rect_avoiding(road, sheen, ROAD);
        }
    }
    // Subtle lighter road shoulders give the asphalt some depth.
    for k in 0..GRID {
        let center = grid_coord(k);
        if visible(center - 28.0, cam.y, 56.0, vh) {
            canvas.fill_rect(sx(center - 24.0), 0.0, 48.0, vh, ROAD_SHEEN);
            canvas.fill_rect(sx(center - 24.0), 0.0, 1.0, vh, Color::rgba(60, 70, 94, 70));
            canvas.fill_rect(sx(center + 23.0), 0.0, 1.0, vh, Color::rgba(60, 70, 94, 70));
        }
        if visible(cam.x, center - 28.0, vw, 56.0) {
            canvas.fill_rect(0.0, sy(center - 24.0), vw, 48.0, ROAD_SHEEN);
            canvas.fill_rect(0.0, sy(center - 24.0), vw, 1.0, Color::rgba(60, 70, 94, 70));
            canvas.fill_rect(0.0, sy(center + 23.0), vw, 1.0, Color::rgba(60, 70, 94, 70));
        }
    }

    // Dashed centre lines in each block stretch between intersections.
    for k in 0..GRID {
        let center = grid_coord(k);
        if visible(center - 2.0, cam.y, 4.0, vh) {
            for b in 0..BLOCKS {
                let y0 = (b * 8 + 2) as f32 * TILE + 12.0;
                let y1 = (b * 8 + 8) as f32 * TILE - 12.0;
                let mut y = y0;
                while y + 14.0 <= y1 {
                    if y + 14.0 >= cam.y && y <= cam.y + vh {
                        canvas.fill_rect(sx(center - 1.0), sy(y), 2.0, 14.0, LANE);
                    }
                    y += 30.0;
                }
            }
        }
        if visible(cam.x, center - 2.0, vw, 4.0) {
            for b in 0..BLOCKS {
                let x0 = (b * 8 + 2) as f32 * TILE + 12.0;
                let x1 = (b * 8 + 8) as f32 * TILE - 12.0;
                let mut x = x0;
                while x + 14.0 <= x1 {
                    if x + 14.0 >= cam.x && x <= cam.x + vw {
                        canvas.fill_rect(sx(x), sy(center - 1.0), 14.0, 2.0, LANE);
                    }
                    x += 30.0;
                }
            }
        }
    }

    // Zebra crossings on every approach to an intersection.
    for gy in 0..GRID {
        let cy = grid_coord(gy);
        for gx in 0..GRID {
            let cx = grid_coord(gx);
            if !visible(
                cx - TILE - 30.0,
                cy - TILE - 30.0,
                2.0 * TILE + 60.0,
                2.0 * TILE + 60.0,
            ) {
                continue;
            }
            for bar in 0..4 {
                let offset = -42.0 + bar as f32 * 24.0;
                // North and south arms: bars run along the vertical road.
                let north_y = cy - TILE - 28.0;
                let south_y = cy + TILE + 4.0;
                canvas.fill_rect(sx(cx + offset), sy(north_y), 12.0, 24.0, CROSSWALK);
                canvas.fill_rect(sx(cx + offset), sy(south_y), 12.0, 24.0, CROSSWALK);
                // East and west arms: bars run along the horizontal road.
                let west_x = cx - TILE - 28.0;
                let east_x = cx + TILE + 4.0;
                canvas.fill_rect(sx(west_x), sy(cy + offset), 24.0, 12.0, CROSSWALK);
                canvas.fill_rect(sx(east_x), sy(cy + offset), 24.0, 12.0, CROSSWALK);
            }
        }
    }

    // 2. Sidewalk slabs and block interiors.
    for block in &game.city.blocks {
        let rect = block.rect;
        if !visible(rect.x, rect.y, rect.w, rect.h) {
            continue;
        }
        let inner = rect.inset(12.0);
        let slab_rect = canvas.rect_pixels(sx(rect.x), sy(rect.y), rect.w, rect.h);
        let inner_rect = canvas.rect_pixels(sx(inner.x), sy(inner.y), inner.w, inner.h);
        canvas.fill_rect_avoiding(slab_rect, inner_rect, SIDEWALK);
        canvas.stroke_rect(sx(rect.x), sy(rect.y), rect.w, rect.h, 3, SIDEWALK_EDGE);
        match block.kind {
            BlockKind::City => {
                canvas.fill_rect(sx(inner.x), sy(inner.y), inner.w, inner.h, CONCRETE);
                // Subtle paving seams.
                let seam = Color::rgba(18, 22, 32, 70);
                let mut x = inner.x + 26.0;
                while x < inner.x + inner.w {
                    canvas.fill_rect(sx(x), sy(inner.y), 1.0, inner.h, seam);
                    x += 26.0;
                }
                let mut y = inner.y + 26.0;
                while y < inner.y + inner.h {
                    canvas.fill_rect(sx(inner.x), sy(y), inner.w, 1.0, seam);
                    y += 26.0;
                }
            }
            BlockKind::Park => {
                canvas.fill_rect(sx(inner.x), sy(inner.y), inner.w, inner.h, PARK_GRASS);
                let seed = block.bx * 31 + block.by * 17;
                for patch in 0..5 {
                    let fx = ((seed + patch * 37) % 80) as f32 / 80.0;
                    let fy = ((seed * 3 + patch * 53) % 80) as f32 / 80.0;
                    let px = inner.x + inner.w * (0.15 + fx * 0.7);
                    let py = inner.y + inner.h * (0.15 + fy * 0.7);
                    canvas.fill_ellipse(sx(px), sy(py), 24.0, 15.0, PARK_GRASS_LIGHT);
                }
                // Cross paths meet in the centre.
                let center = rect.center();
                canvas.fill_rect(sx(inner.x), sy(center.y - 10.0), inner.w, 20.0, PARK_PATH);
                canvas.fill_rect(sx(center.x - 10.0), sy(inner.y), 20.0, inner.h, PARK_PATH);
                canvas.fill_circle(sx(center.x), sy(center.y), 26.0, PARK_PATH);
                canvas.stroke_circle(
                    sx(center.x),
                    sy(center.y),
                    23.0,
                    2.0,
                    Color::rgba(38, 34, 30, 160),
                );
                if let Some(pond) = block.pond {
                    let c = pond.center();
                    let rx = pond.w * 0.5;
                    let ry = pond.h * 0.5;
                    canvas.fill_ellipse_avoiding_ellipse(
                        sx(c.x),
                        sy(c.y),
                        rx + 4.0,
                        ry + 4.0,
                        sx(c.x),
                        sy(c.y),
                        rx,
                        ry,
                        Color::rgb(54, 58, 62),
                    );
                    canvas.fill_ellipse(sx(c.x), sy(c.y), rx, ry, WATER);
                    canvas.fill_ellipse(
                        sx(c.x - rx * 0.22),
                        sy(c.y - ry * 0.18),
                        rx * 0.46,
                        ry * 0.34,
                        WATER_LIGHT,
                    );
                    canvas.fill_ellipse(
                        sx(c.x - rx * 0.35),
                        sy(c.y - ry * 0.3),
                        rx * 0.16,
                        ry * 0.08,
                        Color::rgba(190, 232, 238, 150),
                    );
                }
            }
            BlockKind::Lot => {
                canvas.fill_rect(sx(inner.x), sy(inner.y), inner.w, inner.h, LOT);
                canvas.stroke_rect(
                    sx(inner.x),
                    sy(inner.y),
                    inner.w,
                    inner.h,
                    2,
                    Color::rgba(90, 99, 124, 90),
                );
                let rows = 2;
                let cols = 4;
                let cell_w = inner.w / cols as f32;
                let cell_h = inner.h / rows as f32;
                let line = Color::rgba(199, 207, 224, 95);
                for row in 1..rows {
                    canvas.fill_rect(
                        sx(inner.x + 10.0),
                        sy(inner.y + row as f32 * cell_h),
                        inner.w - 20.0,
                        2.0,
                        line,
                    );
                }
                for col in 1..cols {
                    let x = inner.x + col as f32 * cell_w;
                    canvas.fill_rect(sx(x), sy(inner.y + 10.0), 2.0, inner.h - 20.0, line);
                }
                canvas.fill_rect(
                    sx(inner.x + 10.0),
                    sy(inner.y + 10.0),
                    inner.w - 20.0,
                    2.0,
                    line,
                );
                canvas.fill_rect(
                    sx(inner.x + 10.0),
                    sy(inner.y + inner.h - 12.0),
                    inner.w - 20.0,
                    2.0,
                    line,
                );
            }
            BlockKind::Plaza => {
                canvas.fill_rect(sx(inner.x), sy(inner.y), inner.w, inner.h, PLAZA);
                let center = inner.center();
                canvas.fill_circle_avoiding(
                    sx(center.x),
                    sy(center.y),
                    58.0,
                    sx(center.x),
                    sy(center.y),
                    34.0,
                    Color::rgb(76, 79, 100),
                );
                canvas.stroke_circle(
                    sx(center.x),
                    sy(center.y),
                    58.0,
                    3.0,
                    Color::rgba(170, 178, 204, 100),
                );
                canvas.fill_circle_avoiding(
                    sx(center.x),
                    sy(center.y),
                    34.0,
                    sx(center.x),
                    sy(center.y),
                    29.0,
                    Color::rgb(48, 63, 85),
                );
                canvas.fill_circle(sx(center.x), sy(center.y), 29.0, WATER);
                canvas.fill_ellipse(
                    sx(center.x - 8.0),
                    sy(center.y - 7.0),
                    13.0,
                    8.0,
                    WATER_LIGHT,
                );
                canvas.stroke_circle(
                    sx(center.x),
                    sy(center.y),
                    34.0,
                    3.0,
                    Color::rgb(110, 116, 140),
                );
                // Radial paving wedges.
                let seam = Color::rgba(36, 39, 52, 120);
                for step in 0..8 {
                    let angle = step as f32 * PI / 4.0;
                    let dx = angle.cos() * 78.0;
                    let dy = angle.sin() * 78.0;
                    canvas.line(
                        sx(center.x + dx * 0.45),
                        sy(center.y + dy * 0.45),
                        sx(center.x + dx),
                        sy(center.y + dy),
                        2,
                        seam,
                    );
                }
            }
        }
    }

    // 3. Building roofs and their rooftop details.
    draw_city_buildings(canvas, game, &visible);

    // 4. Street lamps at block corners.
    for block in &game.city.blocks {
        let rect = block.rect;
        if !visible(rect.x - 20.0, rect.y - 20.0, rect.w + 40.0, rect.h + 40.0) {
            continue;
        }
        let corners = [
            Vec2::new(rect.x + 7.0, rect.y + 7.0),
            Vec2::new(rect.x + rect.w - 7.0, rect.y + 7.0),
            Vec2::new(rect.x + 7.0, rect.y + rect.h - 7.0),
            Vec2::new(rect.x + rect.w - 7.0, rect.y + rect.h - 7.0),
        ];
        for lamp in corners {
            let lx = sx(lamp.x);
            let ly = sy(lamp.y);
            if lx < -30.0 || ly < -30.0 || lx > vw + 30.0 || ly > vh + 30.0 {
                continue;
            }
            canvas.fill_circle(lx, ly, 24.0, Color::rgba(255, 190, 92, 18));
            canvas.fill_circle(lx, ly, 13.0, Color::rgba(255, 204, 120, 34));
            canvas.fill_circle(lx, ly, 3.2, Color::rgb(255, 226, 166));
        }
    }

    // 5. Trees (parks, plazas and sidewalk corners).
    for tree in &game.city.trees {
        let x = sx(tree.pos.x);
        let y = sy(tree.pos.y);
        let r = tree.radius;
        if x + r < 0.0 || y + r < 0.0 || x - r > vw || y - r > vh {
            continue;
        }
        let palette = TREE_PALETTES[(tree.tint as usize) % TREE_PALETTES.len()];
        canvas.fill_ellipse_avoiding_circle(
            x + 4.0,
            y + 5.0,
            r * 1.02,
            r * 0.9,
            x,
            y,
            r,
            Color::rgba(4, 8, 10, 110),
        );
        canvas.fill_circle_avoiding(
            x,
            y,
            r,
            x - r * 0.22,
            y - r * 0.25,
            r * 0.66,
            rgb3(palette.0, 1.0),
        );
        canvas.fill_circle(x - r * 0.22, y - r * 0.25, r * 0.66, rgb3(palette.1, 1.0));
        canvas.fill_circle(
            x - r * 0.4,
            y - r * 0.42,
            r * 0.22,
            Color::rgba(205, 238, 180, 80),
        );
    }

    // 6. Curbside and car-park cars.
    for parked in &game.city.parked {
        let x = sx(parked.pos.x);
        let y = sy(parked.pos.y);
        if x < -40.0 || y < -40.0 || x > vw + 40.0 || y > vh + 40.0 {
            continue;
        }
        let color = CAR_PALETTES[(parked.color as usize) % CAR_PALETTES.len()];
        draw_parked_car(canvas, Vec2::new(x, y), parked.angle, color);
    }

    // 7. Beacons and particles.
    let target_index = game.target_index();
    for (index, beacon) in game.beacons.iter().enumerate() {
        if beacon.collected {
            continue;
        }
        draw_beacon(
            canvas,
            Vec2::new(sx(beacon.pos.x), sy(beacon.pos.y)),
            index,
            Some(index) == target_index,
            game.ticks,
            vw,
            vh,
        );
    }
    for particle in &game.particles {
        let x = sx(particle.pos.x);
        let y = sy(particle.pos.y);
        if x < -10.0 || y < -10.0 || x > vw + 10.0 || y > vh + 10.0 {
            continue;
        }
        let alpha = ((particle.life / particle.max_life).clamp(0.0, 1.0) * 235.0) as u8;
        let color = match particle.color % 3 {
            0 => Color::rgba(255, 214, 110, alpha),
            1 => Color::rgba(110, 235, 240, alpha),
            _ => Color::rgba(255, 246, 220, alpha),
        };
        canvas.fill_circle(
            x,
            y,
            particle.size * (0.5 + 0.5 * particle.life / particle.max_life),
            color,
        );
    }

    // Target off-screen indicator, drawn under the HUD.
    if let Some(index) = target_index {
        draw_target_indicator(canvas, game, &game.beacons[index], index, vw, vh);
    }

    // 8. The player's car.
    draw_player_car(canvas, game, sx, sy);

    // 9. HUD and overlays.
    draw_hud(canvas, game, target_index, vw, vh);
}

fn draw_city_buildings(
    canvas: &mut Canvas,
    game: &Game,
    visible: &dyn Fn(f32, f32, f32, f32) -> bool,
) {
    for block in &game.city.blocks {
        if !visible(block.rect.x, block.rect.y, block.rect.w, block.rect.h) {
            continue;
        }
        for building in &block.buildings {
            let rect = building.rect;
            let x = rect.x - game.camera.x;
            let y = rect.y - game.camera.y;
            let w = rect.w;
            let h = rect.h;
            if x + w < -60.0
                || y + h < -60.0
                || x > canvas.w as f32 + 60.0
                || y > canvas.h as f32 + 60.0
            {
                continue;
            }
            let palette = BUILDING_PALETTES[(building.palette as usize) % BUILDING_PALETTES.len()];
            let base = rgb3(palette.0, 1.0);
            let light = rgb3(palette.1, 1.0);
            let dark = rgb3(palette.2, 1.0);
            let lift = 5.0 + f32::from(building.floors) * 0.45;

            // Soft cast shadow. The opaque wall covers the shadow inside the wall
            // rectangle, so only the visible rim needs blending.
            let wall_rect = canvas.rect_pixels(x, y, w, h);
            let shadow_rect =
                canvas.rect_pixels(x + 9.0 + lift * 0.45, y + 11.0 + lift * 0.75, w, h);
            canvas.fill_rect_avoiding(shadow_rect, wall_rect, Color::rgba(4, 6, 12, 105));
            // Wall block and raised roof plane. The roof covers the wall inside the
            // roof rectangle, so paint only the visible dark rim.
            let roof_w = (w - lift).max(6.0);
            let roof_h = (h - lift).max(6.0);
            let roof_rect = canvas.rect_pixels(x, y, roof_w, roof_h);
            canvas.fill_rect_avoiding(wall_rect, roof_rect, dark);
            canvas.fill_rect(x, y, roof_w, roof_h, base);
            canvas.stroke_rect(x, y, roof_w, roof_h, 2, light);
            // Roof inner lip and highlight.
            canvas.fill_rect(
                x + 2.0,
                y + 2.0,
                roof_w - 4.0,
                2.0,
                Color::rgba(255, 255, 255, 34),
            );
            canvas.fill_rect(
                x + roof_w - lift * 0.75,
                y + roof_h,
                lift * 0.75,
                lift * 0.75,
                dark,
            );

            // Lit windows along the visible right and bottom walls.
            let window_glow = Color::rgba(255, 208, 120, 190);
            let mut wy = y + 8.0;
            while wy + 6.0 < y + h - 4.0 {
                if ((wy as i32 * 7 + building.palette as i32 * 3) % 5) != 0 {
                    canvas.fill_rect(
                        x + roof_w + 1.0,
                        wy,
                        (lift - 2.5).max(1.0),
                        4.0,
                        window_glow,
                    );
                }
                wy += 13.0;
            }
            let mut wx = x + 8.0;
            while wx + 6.0 < x + w - 4.0 {
                if ((wx as i32 * 5 + building.floors as i32) % 4) != 0 {
                    canvas.fill_rect(
                        wx,
                        y + roof_h + 1.0,
                        5.0,
                        (lift - 2.5).max(1.0),
                        window_glow,
                    );
                }
                wx += 14.0;
            }

            // Rooftop details vary by roof_kind and stay inside the roof plane.
            let detail_dark = Color::rgba(12, 16, 26, 140);
            let detail_light = Color::rgba(225, 232, 245, 95);
            match building.roof_kind {
                0 => {
                    // AC units and vents.
                    let count = 2 + (building.floors as i32 % 2);
                    for slot in 0..count {
                        let dx = roof_w * (0.16 + 0.31 * slot as f32);
                        let dy =
                            roof_h * (0.24 + 0.27 * ((slot + building.floors as i32) % 2) as f32);
                        canvas.fill_rect(x + dx, y + dy, 22.0, 16.0, detail_dark);
                        canvas.fill_rect(
                            x + dx + 2.0,
                            y + dy + 2.0,
                            18.0,
                            12.0,
                            Color::rgb(104, 112, 130),
                        );
                        canvas.fill_rect(
                            x + dx + 5.0,
                            y + dy + 5.0,
                            12.0,
                            6.0,
                            Color::rgb(58, 64, 78),
                        );
                    }
                }
                1 => {
                    // Lit skylight strip and vents.
                    let dx = roof_w * 0.17;
                    let dy = roof_h * 0.34;
                    canvas.fill_rect(
                        x + dx,
                        y + dy,
                        roof_w * 0.48,
                        roof_h * 0.22,
                        Color::rgba(14, 20, 32, 220),
                    );
                    canvas.fill_rect(
                        x + dx + 2.0,
                        y + dy + 2.0,
                        roof_w * 0.48 - 4.0,
                        roof_h * 0.22 - 4.0,
                        Color::rgba(93, 217, 238, 165),
                    );
                    canvas.fill_rect(x + roof_w * 0.72, y + roof_h * 0.2, 14.0, 14.0, detail_dark);
                    canvas.fill_rect(
                        x + roof_w * 0.72 + 2.0,
                        y + roof_h * 0.2 + 2.0,
                        10.0,
                        10.0,
                        detail_light,
                    );
                }
                2 => {
                    // Rooftop garden.
                    let gx = x + roof_w * 0.16;
                    let gy = y + roof_h * 0.2;
                    let gw = roof_w * 0.66;
                    let gh = roof_h * 0.58;
                    canvas.fill_rect(gx, gy, gw, gh, Color::rgb(38, 82, 62));
                    canvas.stroke_rect(gx, gy, gw, gh, 2, Color::rgba(150, 190, 150, 110));
                    for slot in 0..4 {
                        let tx = gx
                            + gw * (0.18 + 0.22 * (slot % 2) as f32)
                            + if slot >= 2 { gw * 0.27 } else { 0.0 };
                        let ty = gy + gh * if slot % 2 == 0 { 0.28 } else { 0.68 };
                        canvas.fill_circle(tx, ty, 8.0, Color::rgb(82, 146, 92));
                        canvas.fill_circle(tx - 2.0, ty - 2.0, 4.0, Color::rgb(128, 188, 120));
                    }
                }
                3 => {
                    // Helipad-like ring for taller towers.
                    let c = Vec2::new(x + roof_w * 0.5, y + roof_h * 0.5);
                    canvas.stroke_circle(
                        c.x,
                        c.y,
                        (roof_w.min(roof_h) * 0.29).max(14.0),
                        3.0,
                        Color::rgba(232, 194, 112, 170),
                    );
                    let r = (roof_w.min(roof_h) * 0.12).max(7.0);
                    canvas.fill_rect(
                        c.x - r * 0.28,
                        c.y - r,
                        r * 0.56,
                        r * 2.0,
                        Color::rgba(235, 238, 246, 185),
                    );
                    canvas.fill_rect(
                        c.x + r * 0.28,
                        c.y - r,
                        r * 0.56,
                        r * 2.0,
                        Color::rgba(235, 238, 246, 185),
                    );
                    canvas.fill_rect(
                        c.x - r * 0.28,
                        c.y - r * 0.16,
                        r * 1.12,
                        r * 0.32,
                        Color::rgba(235, 238, 246, 185),
                    );
                }
                _ => {
                    // Rooftop pool with a bright rim.
                    let dx = roof_w * 0.18;
                    let dy = roof_h * 0.24;
                    let pw = roof_w * 0.46;
                    let ph = roof_h * 0.38;
                    canvas.fill_rect(
                        x + dx - 3.0,
                        y + dy - 3.0,
                        pw + 6.0,
                        ph + 6.0,
                        Color::rgb(176, 186, 205),
                    );
                    canvas.fill_rect(x + dx, y + dy, pw, ph, Color::rgb(42, 132, 168));
                    canvas.fill_rect(
                        x + dx + 4.0,
                        y + dy + 4.0,
                        pw * 0.45,
                        4.0,
                        Color::rgba(185, 236, 246, 145),
                    );
                }
            }
            // Small vents along the roof edge.
            canvas.fill_rect(x + roof_w - 18.0, y + 8.0, 8.0, 8.0, detail_dark);
            canvas.fill_rect(x + 8.0, y + roof_h - 16.0, 10.0, 6.0, detail_light);
        }
    }
}

fn draw_parked_car(canvas: &mut Canvas, center: Vec2, angle: f32, color: Color) {
    let corners = oriented_rect(center, angle, 15.0, 8.0);
    canvas.fill_polygon(
        &offset_poly(&corners, Vec2::new(3.0, 4.0)),
        Color::rgba(4, 6, 12, 95),
    );
    canvas.fill_polygon(&corners, color);
    let roof = oriented_rect(center, angle, 7.5, 5.8);
    canvas.fill_polygon(&roof, Color::rgba(17, 23, 37, 185));
    let (sin, cos) = angle.sin_cos();
    let forward = Vec2::new(cos, sin);
    let light = center.add(forward.scale(14.0));
    canvas.fill_circle(light.x, light.y, 1.8, Color::rgba(255, 235, 170, 200));
    let back = center.sub(forward.scale(14.0));
    canvas.fill_circle(back.x, back.y, 1.6, Color::rgba(255, 80, 80, 180));
}

fn oriented_rect(center: Vec2, angle: f32, half_len: f32, half_width: f32) -> [Vec2; 4] {
    let (sin, cos) = angle.sin_cos();
    let forward = Vec2::new(cos, sin);
    let right = Vec2::new(-sin, cos);
    [
        center
            .add(forward.scale(half_len))
            .add(right.scale(half_width)),
        center
            .add(forward.scale(half_len))
            .sub(right.scale(half_width)),
        center
            .sub(forward.scale(half_len))
            .sub(right.scale(half_width)),
        center
            .sub(forward.scale(half_len))
            .add(right.scale(half_width)),
    ]
}

fn offset_poly(points: &[Vec2], offset: Vec2) -> Vec<Vec2> {
    points.iter().map(|p| p.add(offset)).collect()
}

fn draw_beacon(
    canvas: &mut Canvas,
    screen: Vec2,
    index: usize,
    is_target: bool,
    ticks: u64,
    vw: f32,
    vh: f32,
) {
    if screen.x < -70.0 || screen.y < -70.0 || screen.x > vw + 70.0 || screen.y > vh + 70.0 {
        return;
    }
    let pulse = ((ticks as f32 * 0.085 + index as f32 * 0.61).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
    let ring_color = if is_target {
        Color::rgba(108, 232, 238, (170.0 + 55.0 * pulse) as u8)
    } else {
        Color::rgba(255, 206, 92, (150.0 + 45.0 * pulse) as u8)
    };
    let glow_color = if is_target {
        Color::rgba(88, 220, 232, 24)
    } else {
        Color::rgba(255, 195, 72, 22)
    };
    canvas.fill_circle(screen.x, screen.y, 34.0 + pulse * 4.0, glow_color);
    canvas.fill_circle(screen.x, screen.y, 16.0, Color::rgba(255, 218, 132, 45));
    canvas.stroke_circle(screen.x, screen.y, 24.0 + pulse * 5.0, 2.0, ring_color);
    canvas.stroke_circle(
        screen.x,
        screen.y,
        13.0,
        2.0,
        Color::rgba(255, 238, 190, 160),
    );

    // A diamond core so the beacon reads at a glance.
    let r = 8.5 + pulse * 1.5;
    let diamond = [
        Vec2::new(screen.x, screen.y - r * 1.45),
        Vec2::new(screen.x + r, screen.y),
        Vec2::new(screen.x, screen.y + r * 1.45),
        Vec2::new(screen.x - r, screen.y),
    ];
    canvas.fill_polygon(
        &diamond,
        if is_target {
            Color::rgb(178, 246, 250)
        } else {
            Color::rgb(255, 228, 148)
        },
    );
    canvas.fill_circle(screen.x, screen.y, 3.2, WHITE);

    // Sparkle cross.
    let arm = 11.0 + pulse * 5.0;
    let sparkle = Color::rgba(255, 246, 214, 135);
    canvas.fill_rect(screen.x - arm, screen.y - 0.5, arm * 2.0, 1.0, sparkle);
    canvas.fill_rect(screen.x - 0.5, screen.y - arm, 1.0, arm * 2.0, sparkle);
}

fn draw_target_indicator(
    canvas: &mut Canvas,
    game: &Game,
    beacon: &Beacon,
    index: usize,
    vw: f32,
    vh: f32,
) {
    let target_screen = Vec2::new(beacon.pos.x - game.camera.x, beacon.pos.y - game.camera.y);
    let margin = 36.0;
    let inside = target_screen.x > margin
        && target_screen.x < vw - margin
        && target_screen.y > margin
        && target_screen.y < vh - margin;
    let pulse = ((game.ticks as f32 * 0.1 + index as f32 * 0.61).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
    let color = Color::rgba(108, 232, 238, (170.0 + 60.0 * pulse) as u8);
    if inside {
        // Bobbing chevron over the target beacon.
        let bob = (game.ticks as f32 * 0.11).sin() * 2.5;
        let x = target_screen.x;
        let y = target_screen.y - 45.0 + bob;
        let chevron = [
            Vec2::new(x, y + 9.0),
            Vec2::new(x - 8.0, y - 4.0),
            Vec2::new(x + 8.0, y - 4.0),
        ];
        canvas.fill_polygon(&chevron, color);
        canvas.fill_polygon(
            &[
                Vec2::new(x, y + 4.0),
                Vec2::new(x - 4.0, y - 2.0),
                Vec2::new(x + 4.0, y - 2.0),
            ],
            Color::rgba(255, 255, 255, 190),
        );
        return;
    }
    let center = Vec2::new(vw * 0.5, vh * 0.5);
    let direction = target_screen.sub(center);
    let length = direction.length();
    if length < 1.0 {
        return;
    }
    let dir = direction.scale(1.0 / length);
    let half_w = vw * 0.5 - margin;
    let half_h = vh * 0.5 - margin;
    let scale_x = if dir.x.abs() > 0.001 {
        half_w / dir.x.abs()
    } else {
        f32::INFINITY
    };
    let scale_y = if dir.y.abs() > 0.001 {
        half_h / dir.y.abs()
    } else {
        f32::INFINITY
    };
    let distance = scale_x.min(scale_y);
    let pos = center.add(dir.scale(distance));
    let perp = Vec2::new(-dir.y, dir.x);
    let tip = pos.add(dir.scale(12.0));
    let base = pos.sub(dir.scale(8.0));
    let arrow = [tip, base.add(perp.scale(9.0)), base.sub(perp.scale(9.0))];
    canvas.fill_polygon(&arrow, Color::rgba(6, 10, 18, 170));
    let inner = [
        pos.add(dir.scale(8.0)),
        pos.sub(dir.scale(5.0)).add(perp.scale(6.0)),
        pos.sub(dir.scale(5.0)).sub(perp.scale(6.0)),
    ];
    canvas.fill_polygon(&inner, color);
}

fn draw_player_car(
    canvas: &mut Canvas,
    game: &Game,
    sx: impl Fn(f32) -> f32,
    sy: impl Fn(f32) -> f32,
) {
    let car = &game.car;
    let world_corners = car_corners(car.pos, car.heading);
    let screen_corners: Vec<Vec2> = world_corners
        .iter()
        .map(|p| Vec2::new(sx(p.x), sy(p.y)))
        .collect();
    let center = Vec2::new(sx(car.pos.x), sy(car.pos.y));
    let (sin, cos) = car.heading.sin_cos();
    let forward = Vec2::new(cos, sin);
    let right = Vec2::new(-sin, cos);

    // Headlight beams sweep ahead of the car.
    let beam_len = 108.0;
    let beam_spread = 32.0;
    let left_lamp = center.add(forward.scale(16.0)).sub(right.scale(6.0));
    let right_lamp = center.add(forward.scale(16.0)).add(right.scale(6.0));
    let far_left = center
        .add(forward.scale(beam_len))
        .sub(right.scale(beam_spread));
    let far_right = center
        .add(forward.scale(beam_len))
        .add(right.scale(beam_spread));
    let beam = [left_lamp, right_lamp, far_right, far_left];
    canvas.fill_polygon(&beam, Color::rgba(255, 224, 150, 20));
    let beam_core = [
        left_lamp.add(forward.scale(2.0)),
        right_lamp.add(forward.scale(2.0)),
        center
            .add(forward.scale(beam_len * 0.72))
            .add(right.scale(17.0)),
        center
            .add(forward.scale(beam_len * 0.72))
            .sub(right.scale(17.0)),
    ];
    canvas.fill_polygon(&beam_core, Color::rgba(255, 235, 185, 20));

    // Ground shadow.
    let shadow: Vec<Vec2> = screen_corners
        .iter()
        .map(|p| Vec2::new(p.x + 6.0, p.y + 7.0))
        .collect();
    canvas.fill_polygon(&shadow, Color::rgba(3, 5, 11, 125));

    // Wheels peeking out at the four corners.
    for (corner_index, c) in world_corners.iter().enumerate() {
        let wheel_pos = Vec2::new(sx(c.x), sy(c.y)).sub(forward.scale(if corner_index < 2 {
            4.0
        } else {
            -4.0
        }));
        let wheel = oriented_rect(wheel_pos, car.heading, 5.2, 2.7);
        canvas.fill_polygon(&wheel, Color::rgb(14, 16, 23));
        canvas.fill_circle(wheel_pos.x, wheel_pos.y, 1.7, Color::rgb(68, 72, 86));
    }

    // Dark outline, coral body, and bright hood stripe.
    let outline: Vec<Vec2> = screen_corners
        .iter()
        .map(|p| center.add(p.sub(center).scale(1.08)))
        .collect();
    canvas.fill_polygon(&outline, Color::rgb(24, 15, 22));
    canvas.fill_polygon(&screen_corners, Color::rgb(255, 79, 109));
    let hood = oriented_rect(
        Vec2::new(center.x + forward.x * 4.0, center.y + forward.y * 4.0),
        car.heading,
        12.0,
        7.3,
    );
    canvas.fill_polygon(&hood, Color::rgb(255, 111, 134));
    let stripe = oriented_rect(
        Vec2::new(center.x + forward.x * 13.0, center.y + forward.y * 13.0),
        car.heading,
        2.1,
        6.6,
    );
    canvas.fill_polygon(&stripe, Color::rgb(255, 230, 232));

    // Cabin glass and highlights.
    let cabin = oriented_rect(
        Vec2::new(center.x - forward.x * 2.5, center.y - forward.y * 2.5),
        car.heading,
        9.0,
        6.7,
    );
    canvas.fill_polygon(&cabin, Color::rgb(18, 25, 40));
    let windshield = oriented_rect(
        Vec2::new(center.x + forward.x * 5.2, center.y + forward.y * 5.2),
        car.heading,
        2.2,
        5.6,
    );
    canvas.fill_polygon(&windshield, Color::rgb(97, 190, 224));
    let rear_glass = oriented_rect(
        Vec2::new(center.x - forward.x * 9.6, center.y - forward.y * 9.6),
        car.heading,
        1.5,
        4.9,
    );
    canvas.fill_polygon(&rear_glass, Color::rgb(54, 92, 132));

    // Headlights and tail lights.
    for side in [-1.0f32, 1.0] {
        let lamp = center.add(forward.scale(17.5)).add(right.scale(side * 5.6));
        canvas.fill_circle(lamp.x, lamp.y, 2.3, Color::rgb(255, 244, 200));
        let tail = center.sub(forward.scale(17.5)).add(right.scale(side * 5.6));
        canvas.fill_circle(tail.x, tail.y, 1.9, Color::rgb(255, 84, 84));
    }
}

fn draw_hud(canvas: &mut Canvas, game: &Game, target_index: Option<usize>, vw: f32, vh: f32) {
    let w = vw as i32;
    let h = vh as i32;
    let compact = w < 820 || h < 470;

    // Top-left status panel.
    let panel_x = 20;
    let panel_y = 18;
    let panel_w = 352;
    let panel_h = 100;
    canvas.fill_rect_i(panel_x, panel_y, panel_w, panel_h, PANEL);
    canvas.stroke_rect(
        panel_x as f32,
        panel_y as f32,
        panel_w as f32,
        panel_h as f32,
        1,
        PANEL_EDGE,
    );
    canvas.fill_rect_i(panel_x + 14, panel_y + 32, 76, 3, CYAN);
    canvas.text_shadow(panel_x + 14, panel_y + 12, "ELVORA: OPEN ROAD", 2, WHITE);

    let score_text = format!("SCORE {:06}", game.score);
    let seconds = game.elapsed_seconds();
    let minutes = (seconds / 60.0).floor() as u32;
    let secs = seconds - minutes as f32 * 60.0;
    let time_text = format!("TIME {:02}:{:04.1}", minutes, secs);
    canvas.text_shadow(
        panel_x + 14,
        panel_y + 48,
        &score_text,
        2,
        Color::rgb(228, 235, 250),
    );
    let time_x = panel_x + panel_w - 14 - font::text_width(&time_text, 2) as i32;
    canvas.text_shadow(
        time_x,
        panel_y + 48,
        &time_text,
        2,
        Color::rgb(228, 235, 250),
    );

    let beacon_text = format!("BEACONS {:02}/{}", game.collected, game.beacons.len());
    canvas.text_shadow(panel_x + 14, panel_y + 73, &beacon_text, 2, GOLD);
    if let Some(index) = target_index {
        let distance = game.car.pos.distance(game.beacons[index].pos) / 2.0;
        let next_text = format!("NEXT {:03}M", distance.round() as u32);
        let count_x = panel_x + 14 + font::text_width(&beacon_text, 2) as i32 + 14;
        canvas.text_shadow(count_x, panel_y + 73, &next_text, 2, CYAN);
    }

    // Top-right minimap.
    let map_panel_w = 168;
    let map_panel_h = 176;
    let map_panel_x = w - map_panel_w - 20;
    let map_panel_y = 18;
    canvas.fill_rect_i(map_panel_x, map_panel_y, map_panel_w, map_panel_h, PANEL);
    canvas.stroke_rect(
        map_panel_x as f32,
        map_panel_y as f32,
        map_panel_w as f32,
        map_panel_h as f32,
        1,
        PANEL_EDGE,
    );
    canvas.text(
        map_panel_x + 12,
        map_panel_y + 9,
        "CITY MAP",
        1,
        Color::rgba(214, 226, 246, 210),
    );
    let map_size = 140.0;
    let map_x = map_panel_x as f32 + 14.0;
    let map_y = map_panel_y as f32 + 26.0;
    canvas.fill_rect(
        map_x,
        map_y,
        map_size,
        map_size,
        Color::rgba(16, 21, 33, 235),
    );
    canvas.stroke_rect(
        map_x,
        map_y,
        map_size,
        map_size,
        1,
        Color::rgba(110, 128, 160, 100),
    );
    let map_scale = map_size / WORLD_SIZE;
    // Road lines on the minimap.
    for k in 0..GRID {
        let center = grid_coord(k);
        let coord = center * map_scale;
        let road_width = (2.0 * TILE * map_scale).max(2.0);
        canvas.fill_rect(
            map_x + coord - road_width * 0.5,
            map_y,
            road_width,
            map_size,
            Color::rgba(80, 92, 120, 165),
        );
        canvas.fill_rect(
            map_x,
            map_y + coord - road_width * 0.5,
            map_size,
            road_width,
            Color::rgba(80, 92, 120, 165),
        );
    }
    // Beacons on the minimap.
    for (index, beacon) in game.beacons.iter().enumerate() {
        let bx = map_x + beacon.pos.x * map_scale;
        let by = map_y + beacon.pos.y * map_scale;
        if beacon.collected {
            canvas.fill_circle(bx, by, 2.0, Color::rgba(160, 170, 190, 150));
        } else {
            let is_target = target_index == Some(index);
            canvas.fill_circle(
                bx,
                by,
                if is_target { 4.0 } else { 2.8 },
                if is_target { CYAN } else { GOLD },
            );
            if is_target {
                canvas.stroke_circle(bx, by, 6.5, 1.2, Color::rgba(108, 232, 238, 180));
            }
        }
    }
    // Player marker and heading line.
    let px = map_x + game.car.pos.x * map_scale;
    let py = map_y + game.car.pos.y * map_scale;
    let heading_tip = Vec2::new(
        px + game.car.heading.cos() * 8.0,
        py + game.car.heading.sin() * 8.0,
    );
    canvas.line(
        px,
        py,
        heading_tip.x,
        heading_tip.y,
        2,
        Color::rgba(255, 246, 230, 220),
    );
    canvas.fill_circle(px, py, 3.4, Color::rgb(255, 92, 118));
    canvas.fill_circle(px, py, 1.5, WHITE);

    // Bottom-left controls strip.
    let controls = "WASD/ARROWS DRIVE  SPACE HANDBRAKE  R RESTART  ESC QUIT";
    let control_scale = if compact { 1 } else { 2 };
    let controls_w = font::text_width(controls, control_scale as u32) as i32;
    let strip_x = 20;
    let strip_y = h - 16 - 7 * control_scale - 12;
    let strip_w = controls_w + 24;
    canvas.fill_rect_i(strip_x, strip_y, strip_w, 7 * control_scale + 12, PANEL);
    canvas.stroke_rect(
        strip_x as f32,
        strip_y as f32,
        strip_w as f32,
        (7 * control_scale + 12) as f32,
        1,
        Color::rgba(130, 150, 190, 80),
    );
    canvas.text_shadow(
        strip_x + 12,
        strip_y + 6,
        controls,
        control_scale,
        Color::rgba(222, 231, 248, 225),
    );

    // Bottom-right speed panel.
    let speed_panel_w = 170;
    let speed_panel_h = 60;
    let speed_panel_x = w - speed_panel_w - 20;
    let speed_panel_y = h - speed_panel_h - 20;
    canvas.fill_rect_i(
        speed_panel_x,
        speed_panel_y,
        speed_panel_w,
        speed_panel_h,
        PANEL,
    );
    canvas.stroke_rect(
        speed_panel_x as f32,
        speed_panel_y as f32,
        speed_panel_w as f32,
        speed_panel_h as f32,
        1,
        PANEL_EDGE,
    );
    let kmh = (game.speed().abs() * 0.42).round().clamp(0.0, 199.0) as u32;
    let speed_text = format!("{:03} KM/H", kmh);
    canvas.text_shadow(
        speed_panel_x + 12,
        speed_panel_y + 12,
        &speed_text,
        2,
        WHITE,
    );
    let bar_x = (speed_panel_x + 12) as f32;
    let bar_y = (speed_panel_y + 40) as f32;
    let bar_w = (speed_panel_w - 24) as f32;
    canvas.fill_rect(bar_x, bar_y, bar_w, 7.0, Color::rgba(52, 60, 82, 200));
    let fraction = (kmh as f32 / 140.0).clamp(0.0, 1.0);
    let bar_color = if kmh > 115 { GOLD } else { CYAN };
    canvas.fill_rect(bar_x, bar_y, bar_w * fraction, 7.0, bar_color);
    // Tick marks on the bar.
    for tick in 1..5 {
        let tx = bar_x + bar_w * tick as f32 / 5.0;
        canvas.fill_rect(tx, bar_y + 1.0, 1.0, 5.0, Color::rgba(10, 14, 24, 160));
    }

    // Opening hint banner.
    if !game.complete && game.ticks < 260 {
        let alpha = ((260 - game.ticks) as f32 / 70.0).clamp(0.0, 1.0);
        let banner = "COLLECT ALL 12 BEACONS";
        let banner_scale: i32 = 2;
        let bw = font::text_width(banner, banner_scale as u32) as i32;
        let bx = (w - bw) / 2;
        let by = 138;
        let color = Color::rgba(244, 248, 255, (240.0 * alpha) as u8);
        canvas.fill_rect_i(
            bx - 18,
            by - 12,
            bw + 36,
            38,
            Color::rgba(8, 12, 22, (165.0 * alpha) as u8),
        );
        canvas.text_shadow(bx, by, banner, banner_scale, color);
    }

    // Completion panel.
    if game.complete {
        canvas.fill_rect_i(0, 0, w, h, Color::rgba(5, 9, 17, 150));
        let pw = 468;
        let ph = 196;
        let px = (w - pw) / 2;
        let py = (h - ph) / 2;
        canvas.fill_rect_i(px, py, pw, ph, Color::rgba(9, 13, 24, 240));
        canvas.stroke_rect(
            px as f32,
            py as f32,
            pw as f32,
            ph as f32,
            2,
            Color::rgba(108, 232, 238, 190),
        );
        let title = "ROUTE COMPLETE";
        let title_scale: i32 = 4;
        let tw = font::text_width(title, title_scale as u32) as i32;
        canvas.text_shadow(px + (pw - tw) / 2, py + 28, title, title_scale, GOLD);
        let score_line = format!("SCORE {:06}", game.score);
        let sw = font::text_width(&score_line, 2) as i32;
        canvas.text_shadow(px + (pw - sw) / 2, py + 88, &score_line, 2, WHITE);
        let time_line = format!("TIME {:02}:{:04.1}", minutes, secs);
        let tmw = font::text_width(&time_line, 2) as i32;
        canvas.text_shadow(
            px + (pw - tmw) / 2,
            py + 114,
            &time_line,
            2,
            Color::rgb(228, 235, 250),
        );
        let prompt = "PRESS R TO DRIVE AGAIN";
        let prw = font::text_width(prompt, 2) as i32;
        let blink = (game.ticks / 24) % 2 == 0;
        let prompt_color = if blink {
            CYAN
        } else {
            Color::rgba(150, 228, 234, 170)
        };
        canvas.text_shadow(px + (pw - prw) / 2, py + 154, prompt, 2, prompt_color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Game;

    #[test]
    fn rendered_frame_is_not_blank_and_has_expected_size() {
        let mut game = Game::new(6, 640.0, 360.0);
        for _ in 0..30 {
            let input = game.autopilot_input();
            game.step(input);
        }
        let mut renderer = Renderer::new(640, 360);
        renderer.render(&game);
        assert_eq!(renderer.pixels().len(), 640 * 360 * 4);
        let first = [
            renderer.pixels()[0],
            renderer.pixels()[1],
            renderer.pixels()[2],
            renderer.pixels()[3],
        ];
        let differing = renderer
            .pixels()
            .chunks_exact(4)
            .filter(|pixel| *pixel != first)
            .count();
        assert!(
            differing > 640 * 360 / 2,
            "the scene should contain more than one colour"
        );
        assert!(renderer
            .pixels()
            .chunks_exact(4)
            .any(|p| p[0] > 180 && p[1] < 160));
    }

    #[test]
    fn renderer_is_deterministic_for_the_same_state() {
        let mut game = Game::new(7, 320.0, 180.0);
        for _ in 0..45 {
            let input = game.autopilot_input();
            game.step(input);
        }
        let mut first = Renderer::new(320, 180);
        let mut second = Renderer::new(320, 180);
        first.render(&game);
        second.render(&game);
        assert_eq!(first.pixels(), second.pixels());
    }

    #[test]
    fn fractional_tile_seams_are_painted_fully_opaque() {
        let mut game = Game::new(7, 960.0, 540.0);
        // At this camera x, f32 rounding leaves a one-pixel gap between a block
        // column and the next road column (screen x = 667). The background must
        // paint that gap even on a fresh buffer.
        game.camera = Vec2::new(f32::from_bits(0x42c8_0003), 0.0);
        let mut renderer = Renderer::new(960, 540);
        renderer.render(&game);
        assert!(renderer.pixels().chunks_exact(4).all(|p| p[3] == 255));
    }
}
