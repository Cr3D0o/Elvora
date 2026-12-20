//! Bounded frame analysis for ASTRIX Vision.
//!
//! The capture source is colour-only. This module derives a small 32x18 luma grid and uses it
//! to detect a real scene cut and unchanged duplicate frames. It is deliberately not a motion
//! estimate and never substitutes a synthetic frame for a captured one.

pub const LUMA_COLUMNS: usize = 32;
pub const LUMA_ROWS: usize = 18;
pub const LUMA_SAMPLES: usize = LUMA_COLUMNS * LUMA_ROWS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneFlags {
    pub cut: bool,
    pub duplicate: bool,
}

/// Classify a UI transition as a cut, keep small motion eligible for interpolation, and mark an
/// unchanged picture as a duplicate. The thresholds come from measured ScreenCaptureKit frames:
/// a large transition has a mean difference above 0.20, or above 0.12 with more than 35% of the
/// grid changed; a still picture stays below 0.0008.
pub fn scene_flags(previous: &[f32], current: &[f32]) -> SceneFlags {
    if previous.len() != current.len() || previous.is_empty() {
        return SceneFlags::default();
    }
    let mut total = 0.0_f32;
    let mut changed = 0_usize;
    for (old, new) in previous.iter().zip(current.iter()) {
        let difference = (old - new).abs();
        total += difference;
        if difference > 0.18 {
            changed += 1;
        }
    }
    let count = previous.len() as f32;
    let mean = total / count;
    let fraction = changed as f32 / count;
    // The 32x18 grid changes on fewer than half its cells across a slow UI transition even when
    // large text and buttons move. Warping across that is a ghosted generated frame, so it is a
    // cut. Fast camera pans also fail this check; a missing intermediate is better than a wrong
    // warp.
    let cut = mean > 0.20 || (mean > 0.12 && fraction > 0.35);
    // A ScreenCaptureKit stream can repeat the same composited picture. A duplicate is not a
    // source interval, so the pipeline must not generate an intermediate frame from it.
    let duplicate = mean < 0.0008;
    SceneFlags { cut, duplicate }
}

/// Sample 32x18 BT.709 luma cells from a tightly packed BGRA buffer. Returns false when the
/// dimensions, stride or destination do not fit a complete 32x18 sample grid.
pub fn luma_sample_bgra(
    bytes: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    out: &mut [f32],
) -> bool {
    if width == 0
        || height == 0
        || bytes_per_row < width.saturating_mul(4)
        || out.len() < LUMA_SAMPLES
    {
        return false;
    }
    let Some(required) = bytes_per_row.checked_mul(height) else {
        return false;
    };
    if bytes.len() < required {
        return false;
    }
    for row in 0..LUMA_ROWS {
        let y = ((row * height + height / (LUMA_ROWS * 2)) / LUMA_ROWS).min(height - 1);
        let line = &bytes[y * bytes_per_row..];
        for column in 0..LUMA_COLUMNS {
            let x = ((column * width + width / (LUMA_COLUMNS * 2)) / LUMA_COLUMNS).min(width - 1);
            let pixel = &line[x * 4..x * 4 + 4];
            let b = f32::from(pixel[0]) / 255.0;
            let g = f32::from(pixel[1]) / 255.0;
            let r = f32::from(pixel[2]) / 255.0;
            out[row * LUMA_COLUMNS + column] = 0.0722 * b + 0.7152 * g + 0.2126 * r;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_grid() -> Vec<f32> {
        vec![0.10; LUMA_SAMPLES]
    }

    #[test]
    fn large_transition_is_a_cut() {
        let base = base_grid();
        let mut transition = base.clone();
        for value in transition
            .iter_mut()
            .take((base.len() as f64 * 0.40) as usize)
        {
            *value = 0.60;
        }
        let flags = scene_flags(&base, &transition);
        assert!(flags.cut);
        assert!(!flags.duplicate);
    }

    #[test]
    fn small_motion_stays_eligible() {
        let base = base_grid();
        let mut motion = base.clone();
        for value in motion.iter_mut().take((base.len() as f64 * 0.10) as usize) {
            *value = 0.30;
        }
        let flags = scene_flags(&base, &motion);
        assert!(!flags.cut);
        assert!(!flags.duplicate);
    }

    #[test]
    fn unchanged_picture_is_duplicate() {
        let base = base_grid();
        let flags = scene_flags(&base, &base);
        assert!(!flags.cut);
        assert!(flags.duplicate);
    }

    #[test]
    fn mismatched_or_empty_grids_are_neutral() {
        assert_eq!(scene_flags(&[], &[]), SceneFlags::default());
        assert_eq!(scene_flags(&[0.1], &[0.2, 0.3]), SceneFlags::default());
    }

    #[test]
    fn luma_sampling_reads_bgra_cells() {
        let width = 64;
        let height = 36;
        let stride = width * 4 + 8;
        let mut bytes = vec![0_u8; stride * height];
        for y in 0..height {
            for x in 0..width {
                let index = y * stride + x * 4;
                bytes[index] = 255; // B
                bytes[index + 1] = 255; // G
                bytes[index + 2] = 255; // R
                bytes[index + 3] = 255;
            }
        }
        let mut out = [0.0_f32; LUMA_SAMPLES];
        assert!(luma_sample_bgra(&bytes, width, height, stride, &mut out));
        assert!(out.iter().all(|value| (*value - 1.0).abs() < 1e-5));
        assert!(out[0..LUMA_SAMPLES].iter().all(|value| *value <= 1.0));
    }

    #[test]
    fn luma_sampling_rejects_bad_layouts() {
        let mut out = [0.0_f32; LUMA_SAMPLES];
        assert!(!luma_sample_bgra(&[], 0, 1, 4, &mut out));
        assert!(!luma_sample_bgra(&[0; 16], 2, 2, 12, &mut out));
        assert!(!luma_sample_bgra(&[0; 16], 2, 2, 4, &mut [0.0; 4]));
    }
}
