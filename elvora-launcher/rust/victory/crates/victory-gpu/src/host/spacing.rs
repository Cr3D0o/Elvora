//! Frame spacing at the host present counter, before rounding FPS. This
//! is not scanout time. Record no driver queries and no per-draw events.
use std::time::{Duration, Instant};

/// Observe texture pressure without walking the heap again. A full pass
/// cannot admit new textures, but it may still refresh existing copies.
/// The allocation total includes tiled levels, just as resource::room does.
pub(super) struct TextureMeter([u64; 3]);

impl TextureMeter {
    pub(super) fn take() -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        Self([
            crate::draw::HEAP_TEXTURES_FULL.load(Relaxed),
            crate::resource::KINDS[2].load(Relaxed),
            crate::resource::KINDS[4].load(Relaxed),
        ])
    }

    fn changes(&mut self, now: Self) -> [u64; 3] {
        let before = std::mem::replace(self, now);
        std::array::from_fn(|i| self.0[i].wrapping_sub(before.0[i]))
    }

    pub(super) fn append(&mut self, line: &mut String) {
        use std::fmt::Write;
        let [full, released, remade] = self.changes(Self::take());
        let bytes = crate::resource::texture_filled();
        let _ = write!(line, " tex_bytes={bytes} tex_full={full} tex_released={released} tex_remade={remade}");
        if let Some(limit) = crate::resource::texture_limit() {
            let _ = write!(line, " tex_limit={limit}");
        }
    }
}

/// Only the reasons reported by pipeline::note_why, for both draws and
/// dispatches. These overlap the indirect counters. An unfamiliar reason
/// must stay visible even when deliberate omissions dominate the total.
#[cfg(any(feature = "diagnostics", test))]
#[derive(Default)]
pub(super) struct Omissions {
    profile: u64,
    building: u64,
    other: u64,
}

#[cfg(any(feature = "diagnostics", test))]
impl Omissions {
    pub(super) fn add(&mut self, why: &str, n: u64) {
        match why {
            "named in VICTORY_LEAVE_OUT, left out"
            | "shades ray-tracing hits without BVH, left out"
            | "ray activation shader without BVH, left out"
            | "a stage of the ray-tracing structure builder, which is off" => self.profile += n,
            "being made" => self.building += n,
            s if s.starts_with("skipped shader ") => self.profile += n,
            _ => self.other += n,
        }
    }

    pub(super) fn append(&mut self, line: &mut String) {
        use std::fmt::Write;
        let Self { profile, building, other } = std::mem::take(self);
        let _ = write!(line, " omitted_profile={profile} omitted_wait={building} omitted_other={other}");
    }
}

#[derive(Default)]
pub(super) struct Spacing {
    previous: Option<Instant>,
    us: Vec<u32>,
}

impl Spacing {
    pub(super) fn presented(&mut self, now: Instant) {
        if let Some(prev) = self.previous.replace(now) {
            self.add(now.duration_since(prev));
        }
    }

    fn add(&mut self, duration: Duration) {
        // Round up so a frame even one tick over 50 ms is counted late.
        self.us.push(duration.as_nanos().div_ceil(1_000).min(u128::from(u32::MAX)) as u32);
    }

    pub(super) fn report(&mut self) -> String {
        let n = self.us.len();
        if n == 0 {
            return String::new();
        }
        let within = self.us.iter().filter(|&&us| us <= 50_000).count();
        let worst = self.us.iter().copied().max().unwrap_or_default();
        let p90 = *self.us.select_nth_unstable((9 * n).div_ceil(10) - 1).1;
        self.us.clear();
        format!(" frame_samples={n} within_50ms={within} p90_us={p90} max_us={worst}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_omissions_cover_the_whole_window_and_keep_unknown_reasons() {
        let mut m = Omissions::default();
        m.add("named in VICTORY_LEAVE_OUT, left out", 498);
        m.add("a stage of the ray-tracing structure builder, which is off", 78);
        m.add("ray activation shader without BVH, left out", 1);
        m.add("being made", 3);
        m.add("being made", 1);
        m.add("compute 02384a60fda6f2d0", 1);
        m.add("indirect kind 3: no arguments", 2);
        let mut line = String::new();
        m.append(&mut line);
        assert_eq!(line, " omitted_profile=577 omitted_wait=4 omitted_other=3");
        line.clear();
        m.append(&mut line);
        assert_eq!(line, " omitted_profile=0 omitted_wait=0 omitted_other=0");
    }

    #[test]
    fn texture_activity_is_scoped_to_an_interval_and_each_meter() {
        let mut a = TextureMeter([31, 21, 11]);
        let mut b = TextureMeter([30, 20, 10]);
        assert_eq!(a.changes(TextureMeter([37, 24, 13])), [6, 3, 2]);
        assert_eq!(a.changes(TextureMeter([37, 25, 13])), [0, 1, 0]);
        assert_eq!(b.changes(TextureMeter([37, 25, 13])), [7, 5, 3]);
    }

    #[test]
    fn measures_between_presentations_including_the_report_boundary() {
        let mut spacing = Spacing::default();
        let start = Instant::now();
        spacing.presented(start);
        assert_eq!(spacing.report(), "");
        spacing.presented(start + Duration::from_millis(50));
        assert_eq!(spacing.report(), " frame_samples=1 within_50ms=1 p90_us=50000 max_us=50000");
        spacing.presented(start + Duration::from_nanos(100_000_001));
        assert_eq!(spacing.report(), " frame_samples=1 within_50ms=0 p90_us=50001 max_us=50001");
        assert_eq!(spacing.report(), "");
    }

    #[test]
    fn percentile_is_nearest_rank_over_individual_present_intervals() {
        let mut spacing = Spacing::default();
        for ms in [70, 25, 28, 56, 44, 61, 45, 36, 48, 50] {
            spacing.add(Duration::from_millis(ms));
        }
        assert_eq!(spacing.report(), " frame_samples=10 within_50ms=7 p90_us=61000 max_us=70000");
    }
}
