//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `VICTORY_AMBIENT_SETTLE=<ms>[,<jump>]` has the slow mean follow by the
//! clock, not by the frame (see `settle`).
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! That bounds the title's volume of froxels. The veil itself comes another
//! way: marched along rays (`scattering_transmittance_system`:
//! `CS_Gather_Classified_*` write it at 180x102, the two
//! `CS_ReconstructRaymarchClassified*` take it to 360x204), lit by the
//! transparency probes, which without rays are the open sky indoors.
//! `VICTORY_AMBIENT_MARCH=<multiple>` (with `VICTORY_AMBIENT` a number)
//! holds that image to the multiple of the room's slow mean before either
//! reconstruct reads it. Unset or 0: off. Measured in one interior on a
//! 4 GB card: the image's mean 0.24 (high 0.31) in a clean run, 0.67 (high
//! 0.94) in a veiled one, the room's mean near 0.29 (inferred, not read).
//! So about 1 should leave the clean run as it is and cut the veiled one to
//! under half: an estimate to begin measuring from, not a measured value.
//!
//! Skin (the `..._SSS` lighting shaders) reads the screen probes' radiance
//! atlas and their array of layers itself, and only the traced passes fill
//! those: black skin with every other surface lit. `VICTORY_SKIN_FILL=1`
//! puts one value in both before a frame's first skin draw: the constant,
//! or the share of the slow mean (Linox-IDK's find, LNX-victory 0f9a071,
//! GPL-3.0; places seen on the Series S profile).
//! `VICTORY_SKIN_LAYERS=first|all|off`: the first layer alone and 0 in the
//! others (the default: a harmonic set's constant term), every layer, or
//! the array left as it is. `VICTORY_SKIN_WIDE=1`: for `SKIN`-named
//! materials too (the player's; they came out see-through there).
//!
//! `VICTORY_AMBIENT_SLOTS=152,160,...`: the places in its table of the
//! images the resolve's light is raised in (176 alone when unset; it writes
//! six such, at 152, 160, 168, 176, 184 and 200).
//! `VICTORY_AMBIENT_DUAL=1` tries the second pair of light images in
//! the captured Series S layout. Only for estimated lighting, and only
//! when no custom slot list is set. Both targets share one depth gather.

use std::sync::atomic::AtomicU32;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};
use crate::object::This;

/// Counters and the throttled log line for the stand-in ([`after`], [`fill`],
/// [`clear_march`], [`make`]). A compiled shader, a created pipeline state
/// and a dispatch recorded in a list are counted apart. A recorded dispatch
/// is submitted, not completed: the host does not wait on GPU work, so
/// production cannot see completion (the tests wait on the host's fence).
pub(crate) mod stats {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Why the stand-in did not run for a request. A failed build or an
    /// absent optional pass is not a rejection: its failure is counted once
    /// in the compile/pipeline counters (or logged), and requests record
    /// nothing.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    #[repr(usize)]
    pub(crate) enum Reason {
        /// A buffer or view for the request was not allocated.
        Allocation,
        /// The bound view or table is missing.
        Missing,
        /// Image dimensions are zero or too large for a dispatch.
        Dimensions,
        /// The image format, flags or dimension do not match the pass.
        Format,
    }

    impl Reason {
        pub(crate) const ALL: [Reason; 4] = [
            Reason::Allocation,
            Reason::Missing,
            Reason::Dimensions,
            Reason::Format,
        ];
        pub(crate) const COUNT: usize = 4;

        pub(crate) const fn name(self) -> &'static str {
            match self {
                Reason::Allocation => "allocation",
                Reason::Missing => "missing view",
                Reason::Dimensions => "dimensions",
                Reason::Format => "format",
            }
        }

        const fn at(self) -> usize {
            self as usize
        }
    }

    static COMPILE_ATTEMPTS: AtomicU64 = AtomicU64::new(0);
    static COMPILED: AtomicU64 = AtomicU64::new(0);
    static COMPILE_FAILED: AtomicU64 = AtomicU64::new(0);
    static PIPELINES: AtomicU64 = AtomicU64::new(0);
    static PIPELINE_FAILED: AtomicU64 = AtomicU64::new(0);
    static DISPATCHES: AtomicU64 = AtomicU64::new(0);
    static REJECTED: [AtomicU64; Reason::COUNT] = [const { AtomicU64::new(0) }; Reason::COUNT];

    /// A pass's shader is about to be compiled.
    pub(crate) fn compile_attempt() {
        COMPILE_ATTEMPTS.fetch_add(1, Relaxed);
    }

    /// A pass's shader compiled to bytecode.
    pub(crate) fn compiled() {
        COMPILED.fetch_add(1, Relaxed);
    }

    /// A pass's shader did not compile.
    pub(crate) fn compile_failed() {
        COMPILE_FAILED.fetch_add(1, Relaxed);
    }

    /// A pass's compute pipeline state was created.
    pub(crate) fn pipeline() {
        PIPELINES.fetch_add(1, Relaxed);
    }

    /// A pass's compute pipeline state was not created.
    pub(crate) fn pipeline_failed() {
        PIPELINE_FAILED.fetch_add(1, Relaxed);
    }

    /// A dispatch was recorded in a list. It is submitted, not completed.
    pub(crate) fn dispatched() {
        DISPATCHES.fetch_add(1, Relaxed);
    }

    /// A request was refused for `reason`. A build failure or an absent
    /// optional pass does not call this: it is counted by the build counters
    /// and a request simply records nothing.
    pub(crate) fn reject(reason: Reason) {
        REJECTED[reason.at()].fetch_add(1, Relaxed);
    }

    /// The counters taken since the last call, and in between.
    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub(crate) struct Stats {
        pub(crate) compile_attempts: u64,
        pub(crate) compiled: u64,
        pub(crate) compile_failed: u64,
        pub(crate) pipelines: u64,
        pub(crate) pipeline_failed: u64,
        pub(crate) dispatches: u64,
        pub(crate) rejected: [u64; Reason::COUNT],
    }

    impl Stats {
        /// Requests refused, for any reason.
        pub(crate) fn dropped(&self) -> u64 {
            self.rejected.iter().sum()
        }

        pub(crate) fn of(&self, reason: Reason) -> u64 {
            self.rejected[reason.at()]
        }

        /// Whether anything happened since the last take.
        pub(crate) fn any(&self) -> bool {
            self.compile_attempts > 0 || self.dispatches > 0 || self.dropped() > 0 || self.pipeline_failed > 0
        }

        /// One line for the once-a-second log.
        pub(crate) fn line(&self) -> String {
            let reasons: Vec<String> = Reason::ALL
                .iter()
                .filter(|r| self.of(**r) > 0)
                .map(|r| format!("{} {}", r.name(), self.of(*r)))
                .collect();
            format!(
                "ambient stand-in: {} compile attempts ({} shaders compiled, {} failed), {} pipelines created ({} failed); {} dispatches recorded in lists (not GPU completions); {} rejected ({})",
                self.compile_attempts,
                self.compiled,
                self.compile_failed,
                self.pipelines,
                self.pipeline_failed,
                self.dispatches,
                self.dropped(),
                if reasons.is_empty() { "none".to_owned() } else { reasons.join(", ") },
            )
        }
    }

    /// The counters since the last call; zero afterwards.
    pub(crate) fn take() -> Stats {
        Stats {
            compile_attempts: COMPILE_ATTEMPTS.swap(0, Relaxed),
            compiled: COMPILED.swap(0, Relaxed),
            compile_failed: COMPILE_FAILED.swap(0, Relaxed),
            pipelines: PIPELINES.swap(0, Relaxed),
            pipeline_failed: PIPELINE_FAILED.swap(0, Relaxed),
            dispatches: DISPATCHES.swap(0, Relaxed),
            rejected: std::array::from_fn(|i| REJECTED[i].swap(0, Relaxed)),
        }
    }
}

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Rebuilds the in-scatter marched along rays from its gathered image:
    /// followed before it runs, not after ([`clear_march`]).
    March,
}

/// Most thread groups a compute dispatch can have in one dimension (D3D12).
const MOST_GROUPS: u32 = 65_535;

/// Whether the image `d` can be dispatched by passes using 8-wide groups
/// (and 8 x 8 x `depth` for the air, which is 2): width, height and slices
/// above zero, the width fitting a `uint`, and each group count within
/// D3D12's 65,535.
pub(crate) fn dims_ok(d: &D3D12_RESOURCE_DESC, depth: u32) -> bool {
    let w = d.Width;
    let h = u64::from(d.Height);
    let n = u32::from(d.DepthOrArraySize);
    if w == 0 || w > u64::from(u32::MAX) || h == 0 || n == 0 {
        return false;
    }
    let fits = |count: u64, per: u64| count.div_ceil(per) <= u64::from(MOST_GROUPS);
    fits(w, 8) && fits(h, 8) && fits(u64::from(n), u64::from(depth))
}

/// Whether image sizes can be dispatched by the pass of `role`: the keep,
/// place and gather dispatches are fixed; the air pass covers
/// `slices.div_ceil(2)` groups in z, the resolve `size.div_ceil(8)` in x
/// and y.
pub(crate) fn views_ok(role: Role, size: [u32; 2], slices: u32) -> bool {
    let fits = |count: u32, per: u32| count > 0 && count.div_ceil(per) <= MOST_GROUPS;
    let depth = if role == Role::Air { 2 } else { 1 };
    fits(size[0], 8) && fits(size[1], 8) && fits(slices, depth)
}

/// Whether `fill` can write `d`'s texels: R32_UINT with unordered access,
/// a 2D (array) or 3D texture, and dispatches within limits.
fn fill_ok(d: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT;
    d.Format == DXGI_FORMAT_R32_UINT
        && d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
        && (d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D)
        && dims_ok(d, 1)
}

/// Whether `clear_march` can clamp `d`: R16G16B16A16_FLOAT with unordered
/// access, a 2D texture, and dispatches within limits.
fn march_ok(d: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
    d.Format == DXGI_FORMAT_R16G16B16A16_FLOAT
        && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
        && dims_ok(d, 1)
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has(b"CS_ReconstructRaymarchClassified") {
        Some(Role::March)
    } else {
        None
    }
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the reconstructs read the gathered in-scatter (R16G16B16A16_FLOAT,
/// 180x102 on Series S; `Full` reads both, `NoAlpha` the first. The image
/// of that format at 72 is velocity).
pub(crate) const MARCH: [(u8, u32); 2] = [(1, 96), (1, 112)];
/// Where a skin lighting shader reads the probes' radiance atlas (R32_UINT,
/// 7680x90 on Series S) and their 13 layers (R32_UINT, 160x90x13 there).
pub(crate) const SKIN_ATLAS: (u8, u32) = (0, 968);
pub(crate) const SKIN_LAYERS: (u8, u32) = (1, 80);

fn slots(set: &str) -> Vec<u32> {
    let named: Vec<u32> = set.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    if named.is_empty() { vec![LIGHT.1] } else { named }
}

/// The places in [`LIGHT`]'s table of the images the resolve's light is
/// raised in (`VICTORY_AMBIENT_SLOTS`).
pub(crate) fn light_slots() -> &'static [u32] {
    static SLOTS: OnceLock<Vec<u32>> = OnceLock::new();
    SLOTS.get_or_init(|| slots(&std::env::var("VICTORY_AMBIENT_SLOTS").unwrap_or_default()))
}

fn dual_enabled(value: Option<&str>, custom: bool, mode: Set) -> bool {
    value == Some("1") && !custom && matches!(mode, Set::Estimate(_))
}

pub(crate) fn dual_resolve() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        dual_enabled(
            std::env::var("VICTORY_AMBIENT_DUAL").ok().as_deref(),
            std::env::var_os("VICTORY_AMBIENT_SLOTS").is_some(),
            set(),
        )
    })
}

/// Only a single full-size, single-sample R32_UINT UAV at mip and plane zero.
/// The other pair with render-target access has more writers and is excluded.
pub(crate) fn resolve_uav(
    image: &D3D12_RESOURCE_DESC,
    view: Option<&[u32; 10]>,
    size: (u64, u32),
) -> bool {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT;
    image.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && image.DepthOrArraySize == 1
        && image.MipLevels == 1
        && image.SampleDesc.Count == 1
        && image.Format == DXGI_FORMAT_R32_UINT
        && image.Flags == D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        && size.0 != 0 && size.1 != 0 && size == (image.Width, image.Height)
        && view.is_none_or(|v| {
            v[0] == DXGI_FORMAT_R32_UINT.0 as u32
                && v[1] == D3D12_UAV_DIMENSION_TEXTURE2D.0 as u32
                && v[2] == 0 && v[3] == 0
        })
}

/// Two pairs of slots in the same resolve. Check both the title objects
/// and their host copies. The two outputs must be distinct in both.
pub(crate) fn resolve_pairs([a, b, c, d]: [(usize, usize); 4]) -> bool {
    a == b && c == d && a.0 != c.0 && a.1 != c.1 && ![a.0, a.1, c.0, c.1].contains(&0)
}

/// `VICTORY_SKIN_FILL=1`: skin's probe images get the stand-in's light.
/// Do not set it on the Series S profile of title 1.0.2.1: a target dump
/// there (run serie-74) shows the two slots it fills hold shadow masks
/// (`CS_GenerateShadowMasks`) and the light loop's masks
/// (`CS_PrescalarizeLightLoop`), not probes. Kept for the profile it was
/// written on (Linox-IDK/LNX-victory `0f9a071`).
pub(crate) fn skin_fill() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SKIN_FILL").is_some_and(|v| v != "0"))
}

/// `VICTORY_SKIN_LAYERS`: whether the first layer alone is lit, or `None`
/// when the layers are left.
pub(crate) fn skin_layers() -> Option<bool> {
    static MODE: OnceLock<Option<bool>> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_SKIN_LAYERS").unwrap_or_default().trim() {
        "off" => None,
        "all" => Some(false),
        _ => Some(true),
    })
}

fn skin_named(container: &[u8], wide: bool) -> bool {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    has(b"MATERIAL_SHEEN_ANISOTROPY_SSS") || (wide && has(b"SKIN"))
}

/// Whether a shader is named for skin, with the fill on (else none is).
pub(crate) fn skin(container: &[u8]) -> bool {
    skin_fill() && skin_named(container, std::env::var_os("VICTORY_SKIN_WIDE").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_default()))
}

/// Whether the stand-in is on: set, and the title's rays find nothing.
pub(crate) fn on() -> bool {
    set() != Set::Off && !crate::pipeline::builder_runs()
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

fn multiple(set: &str) -> f32 {
    set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
}

/// The most the in-scatter marched along rays holds, as a multiple of the
/// room's slow mean (`VICTORY_AMBIENT_MARCH=<multiple>`; unset or 0: what
/// the title has. About 1 to begin with: see the module's text).
pub(crate) fn march() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| multiple(&std::env::var("VICTORY_AMBIENT_MARCH").unwrap_or_default()))
}

/// How many times the estimate the title's own result may keep
/// (`VICTORY_AMBIENT_MOST=<multiple>`, 4 when unset). Without rays the
/// probes hold the sky's light indoors too; at 4 times the estimate a room
/// looked towards a window or the sky goes very bright.
fn most() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_MOST").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(4.0)
    })
}

/// How the slow mean of the light around follows the frames
/// (`VICTORY_AMBIENT_SETTLE=<time constant in ms>[,<jump factor>]`, e.g.
/// `250,3`; unset or 0: 0.04 of the way a frame, which is 25 frames: 0.8 s
/// at 30 frames a second, 4-6 s at 4-6). Set, it is the same share of the
/// way a second whatever the frame rate, and a change by more than the jump
/// factor (3 when not given; 0: none) is taken at once, as a new room is.
fn settle() -> Option<[f32; 2]> {
    static SET: OnceLock<Option<[f32; 2]>> = OnceLock::new();
    *SET.get_or_init(|| parse_settle(&std::env::var("VICTORY_AMBIENT_SETTLE").unwrap_or_default()))
}

fn parse_settle(set: &str) -> Option<[f32; 2]> {
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok());
    let ms = parts.next().flatten().filter(|v| v.is_finite() && *v > 0.0)?;
    let jump = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(3.0);
    Some([ms, jump])
}

/// The share of the way the slow mean goes at a keeping that comes `ms`
/// after the last.
fn follow(ms: f32) -> f32 {
    settle().map_or(0.04, |[constant, _]| 1.0 - (-ms / constant).exp())
}

/// Milliseconds since the last keeping ([`Role::Radiance`], once a frame);
/// the first, and after a pause of over a second, as a frame of 30.
fn frame_ms() -> f32 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.swap(now, std::sync::atomic::Ordering::Relaxed);
    match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    }
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), UAV(u3), UAV(u4)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float first_only;
    float jump; uint slices;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are. Points: three a point, red, green and blue,
// each a mean and a direction. Both are four words a cell or a point, read
// through structured views (u1, u2) and written through byte-address views
// of the same buffers (u3, u4). Wine's compiler (vkd3d-shader 1.18) has no
// structured buffer stores, and D3DMetal reads the y component of a
// structured atomic's coordinate as an extra byte offset (an element index
// i written through InterlockedExchange lands at word i + i / 4), so neither
// plain stores nor atomics work there. Its RWByteAddressBuffer stores but
// does not load. Its compiler also lacks GetDimensions on RW textures: the
// image sizes come in Set (`width`, `height`, `slices`).
RWStructuredBuffer<uint> cells : register(u1);
RWStructuredBuffer<uint> points : register(u2);
RWByteAddressBuffer put_cells : register(u3);
RWByteAddressBuffer put_points : register(u4);
float4 cell(uint i) {
    uint at = i * 4;
    return float4(asfloat(cells[at]), asfloat(cells[at + 1]), asfloat(cells[at + 2]), asfloat(cells[at + 3]));
}
void put_cell(uint i, float4 v) {
    uint at = i * 16;
    put_cells.Store(at, asuint(v.x));
    put_cells.Store(at + 4, asuint(v.y));
    put_cells.Store(at + 8, asuint(v.z));
    put_cells.Store(at + 12, asuint(v.w));
}
float4 get_point(uint i) {
    uint at = i * 4;
    return float4(asfloat(points[at]), asfloat(points[at + 1]), asfloat(points[at + 2]), asfloat(points[at + 3]));
}
void put_point(uint i, float4 v) {
    uint at = i * 16;
    put_points.Store(at, asuint(v.x));
    put_points.Store(at + 4, asuint(v.y));
    put_points.Store(at + 8, asuint(v.z));
    put_points.Store(at + 12, asuint(v.w));
}
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(width, height) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        // NaN or infinity: every exponent bit set (no `isnan`/`isinf`, which
        // Wine's compiler lacks).
        c = any((asuint(c) & 0x7f800000u) == 0x7f800000u) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        sum += c / max(1.0, dot(c, LUMA) / 20.0);
    }
    put_cell(at.y * CX + at.x, float4(sum / 25.0, 1.0));
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cell(i).rgb;
    float4 was = cell(CELLS);
    float3 now = sum / CELLS;
    // (`jump` > 0: a change of more than that factor either way is
    // followed at once, as a new room is.)
    float a = max(dot(now, LUMA), 1e-5), b = max(dot(was.rgb, LUMA), 1e-5);
    float share = (jump > 0.0 && max(a / b, b / a) > jump) ? 1.0 : follow;
    put_cell(CELLS, float4(was.a > 0.0 ? lerp(was.rgb, now, share) : now, 1.0));
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    put_cell(CELLS + 1 + at.y * CX + at.x, float4(p, p.z * p.z));
}
#endif

#ifdef GATHER
void gather_add(
    float4 c, float3 L, float3 p, float r2,
    inout float whole, inout float3 toward, inout float3 light,
    inout float3 red, inout float3 green, inout float3 blue
) {
    float3 d = c.xyz - p;
    float dd = dot(d, d);
    float w = c.w / (dd + r2);
    float3 dir = d / sqrt(dd + 0.25 * r2);
    whole += w;
    toward += w * dir;
    light += w * L;
    red += w * L.r * dir;
    green += w * L.g * dir;
    blue += w * L.b * dir;
}
#ifdef SHARE
// Each 16 x 2 group covers a full tile of points. All lanes visit all
// 64 x 36 cells, in order, sharing one pair of loads per cell. No tail,
// no early return: every lane must reach both barriers in each iteration.
// Wine's compiler (vkd3d-shader) rejects every store to a groupshared
// array with E5017 "Store to indexed TGSM", even at a constant index;
// scalar groupshared variables compile. So the tile uses 32 scalar
// where/light pairs and the 32 reads are unrolled in the same order.
#define TILE 32
groupshared float4 sw0; groupshared float3 sl0;
groupshared float4 sw1; groupshared float3 sl1;
groupshared float4 sw2; groupshared float3 sl2;
groupshared float4 sw3; groupshared float3 sl3;
groupshared float4 sw4; groupshared float3 sl4;
groupshared float4 sw5; groupshared float3 sl5;
groupshared float4 sw6; groupshared float3 sl6;
groupshared float4 sw7; groupshared float3 sl7;
groupshared float4 sw8; groupshared float3 sl8;
groupshared float4 sw9; groupshared float3 sl9;
groupshared float4 sw10; groupshared float3 sl10;
groupshared float4 sw11; groupshared float3 sl11;
groupshared float4 sw12; groupshared float3 sl12;
groupshared float4 sw13; groupshared float3 sl13;
groupshared float4 sw14; groupshared float3 sl14;
groupshared float4 sw15; groupshared float3 sl15;
groupshared float4 sw16; groupshared float3 sl16;
groupshared float4 sw17; groupshared float3 sl17;
groupshared float4 sw18; groupshared float3 sl18;
groupshared float4 sw19; groupshared float3 sl19;
groupshared float4 sw20; groupshared float3 sl20;
groupshared float4 sw21; groupshared float3 sl21;
groupshared float4 sw22; groupshared float3 sl22;
groupshared float4 sw23; groupshared float3 sl23;
groupshared float4 sw24; groupshared float3 sl24;
groupshared float4 sw25; groupshared float3 sl25;
groupshared float4 sw26; groupshared float3 sl26;
groupshared float4 sw27; groupshared float3 sl27;
groupshared float4 sw28; groupshared float3 sl28;
groupshared float4 sw29; groupshared float3 sl29;
groupshared float4 sw30; groupshared float3 sl30;
groupshared float4 sw31; groupshared float3 sl31;
[RootSignature(RS)]
[numthreads(16, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID, uint local : SV_GroupIndex) {
#else
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
#endif
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
#ifdef SHARE
    [loop] for (uint tile = 0; tile < CELLS; tile += TILE) {
        if (local == 0u) { sw0 = cell(CELLS + 1 + tile + 0u); sl0 = cell(tile + 0u).rgb; }
        if (local == 1u) { sw1 = cell(CELLS + 1 + tile + 1u); sl1 = cell(tile + 1u).rgb; }
        if (local == 2u) { sw2 = cell(CELLS + 1 + tile + 2u); sl2 = cell(tile + 2u).rgb; }
        if (local == 3u) { sw3 = cell(CELLS + 1 + tile + 3u); sl3 = cell(tile + 3u).rgb; }
        if (local == 4u) { sw4 = cell(CELLS + 1 + tile + 4u); sl4 = cell(tile + 4u).rgb; }
        if (local == 5u) { sw5 = cell(CELLS + 1 + tile + 5u); sl5 = cell(tile + 5u).rgb; }
        if (local == 6u) { sw6 = cell(CELLS + 1 + tile + 6u); sl6 = cell(tile + 6u).rgb; }
        if (local == 7u) { sw7 = cell(CELLS + 1 + tile + 7u); sl7 = cell(tile + 7u).rgb; }
        if (local == 8u) { sw8 = cell(CELLS + 1 + tile + 8u); sl8 = cell(tile + 8u).rgb; }
        if (local == 9u) { sw9 = cell(CELLS + 1 + tile + 9u); sl9 = cell(tile + 9u).rgb; }
        if (local == 10u) { sw10 = cell(CELLS + 1 + tile + 10u); sl10 = cell(tile + 10u).rgb; }
        if (local == 11u) { sw11 = cell(CELLS + 1 + tile + 11u); sl11 = cell(tile + 11u).rgb; }
        if (local == 12u) { sw12 = cell(CELLS + 1 + tile + 12u); sl12 = cell(tile + 12u).rgb; }
        if (local == 13u) { sw13 = cell(CELLS + 1 + tile + 13u); sl13 = cell(tile + 13u).rgb; }
        if (local == 14u) { sw14 = cell(CELLS + 1 + tile + 14u); sl14 = cell(tile + 14u).rgb; }
        if (local == 15u) { sw15 = cell(CELLS + 1 + tile + 15u); sl15 = cell(tile + 15u).rgb; }
        if (local == 16u) { sw16 = cell(CELLS + 1 + tile + 16u); sl16 = cell(tile + 16u).rgb; }
        if (local == 17u) { sw17 = cell(CELLS + 1 + tile + 17u); sl17 = cell(tile + 17u).rgb; }
        if (local == 18u) { sw18 = cell(CELLS + 1 + tile + 18u); sl18 = cell(tile + 18u).rgb; }
        if (local == 19u) { sw19 = cell(CELLS + 1 + tile + 19u); sl19 = cell(tile + 19u).rgb; }
        if (local == 20u) { sw20 = cell(CELLS + 1 + tile + 20u); sl20 = cell(tile + 20u).rgb; }
        if (local == 21u) { sw21 = cell(CELLS + 1 + tile + 21u); sl21 = cell(tile + 21u).rgb; }
        if (local == 22u) { sw22 = cell(CELLS + 1 + tile + 22u); sl22 = cell(tile + 22u).rgb; }
        if (local == 23u) { sw23 = cell(CELLS + 1 + tile + 23u); sl23 = cell(tile + 23u).rgb; }
        if (local == 24u) { sw24 = cell(CELLS + 1 + tile + 24u); sl24 = cell(tile + 24u).rgb; }
        if (local == 25u) { sw25 = cell(CELLS + 1 + tile + 25u); sl25 = cell(tile + 25u).rgb; }
        if (local == 26u) { sw26 = cell(CELLS + 1 + tile + 26u); sl26 = cell(tile + 26u).rgb; }
        if (local == 27u) { sw27 = cell(CELLS + 1 + tile + 27u); sl27 = cell(tile + 27u).rgb; }
        if (local == 28u) { sw28 = cell(CELLS + 1 + tile + 28u); sl28 = cell(tile + 28u).rgb; }
        if (local == 29u) { sw29 = cell(CELLS + 1 + tile + 29u); sl29 = cell(tile + 29u).rgb; }
        if (local == 30u) { sw30 = cell(CELLS + 1 + tile + 30u); sl30 = cell(tile + 30u).rgb; }
        if (local == 31u) { sw31 = cell(CELLS + 1 + tile + 31u); sl31 = cell(tile + 31u).rgb; }
        GroupMemoryBarrierWithGroupSync();
        gather_add(sw0, sl0, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw1, sl1, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw2, sl2, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw3, sl3, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw4, sl4, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw5, sl5, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw6, sl6, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw7, sl7, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw8, sl8, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw9, sl9, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw10, sl10, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw11, sl11, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw12, sl12, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw13, sl13, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw14, sl14, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw15, sl15, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw16, sl16, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw17, sl17, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw18, sl18, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw19, sl19, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw20, sl20, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw21, sl21, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw22, sl22, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw23, sl23, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw24, sl24, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw25, sl25, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw26, sl26, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw27, sl27, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw28, sl28, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw29, sl29, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw30, sl30, p, r2, whole, toward, light, red, green, blue);
        gather_add(sw31, sl31, p, r2, whole, toward, light, red, green, blue);
        GroupMemoryBarrierWithGroupSync();
    }
#else
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cell(CELLS + 1 + i);
        float3 L = cell(i).rgb;
        gather_add(c, L, p, r2, whole, toward, light, red, green, blue);
    }
#endif
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    put_point(at0, float4(red / whole - light.r * toward, light.r));
    put_point(at0 + 1, float4(green / whole - light.g * toward, light.g));
    put_point(at0 + 2, float4(blue / whole - light.b * toward, light.b));
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w = width, h = height, d = slices;
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float4 p0 = get_point(at0), p1 = get_point(at0 + 1), p2 = get_point(at0 + 2);
    float3 seen_there = float3(p0.w, p1.w, p2.w);
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cell(CELLS).rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    // A NaN or infinity in the air is summed along every view ray through
    // it: black or white patches floating in the room (tested as in `keep`).
    if (any((asuint(c) & 0x7f800000u) == 0x7f800000u)) { scattered[at] = float3(0.0, 0.0, 0.0); return; }
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef MARCH
RWTexture2D<float4> marched : register(u0);
// No more than a multiple of the room's light as the last seconds showed
// it (`air` is that multiple here); the hue and the fourth channel stay.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void clear_march(uint3 at : SV_DispatchThreadID) {
    uint w = width, h = height;
    if (at.x >= w || at.y >= h) return;
    float4 c = marched[at.xy];
    // (NaN or infinity: tested as in `keep`.)
    if (any((asuint(c.rgb) & 0x7f800000u) == 0x7f800000u)) { marched[at.xy] = float4(0.0, 0.0, 0.0, c.a); return; }
    float cap = air * dot(cell(CELLS).rgb, LUMA);
    float has = dot(c.rgb, LUMA);
    if (has > cap) marched[at.xy] = float4(c.rgb * (cap / has), c.a);
}
#endif

#if defined(RAISE) || defined(FILL)
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
#endif

#ifdef FILL
#ifdef VOLUME
RWTexture3D<uint> filled : register(u0);
#else
RWTexture2DArray<uint> filled : register(u0);
#endif
// One value everywhere, or in the first layer alone and 0 in the others:
// the constant, or the share of the slow mean.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void fill(uint3 at : SV_DispatchThreadID) {
    uint w = width, h = height, n = slices;
    if (at.x >= w || at.y >= h || at.z >= n) return;
    float3 c = constant > 0.0 ? float3(1.0, 0.98, 0.94) * constant : cell(CELLS).rgb * level;
    filled[at] = (first_only > 0.0 && at.z > 0) ? 0u : pack(c);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * get_point(at0);
        sg += w * get_point(at0 + 1);
        sb += w * get_point(at0 + 2);
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cell(CELLS).rgb, 0.2) * level * open;
    float3 was = unpack(light[p]);
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    light[p] = pack(max(was, found));
}
#endif
"#;

/// The shader's `Set` cbuffer as 32-bit root constants ([`SOURCE`]): how
/// many words it has, and where the host fills the image sizes in them (Wine's
/// compiler cannot ask a RW texture for its size).
const SET_WORDS: u32 = 14;
const SET_WIDTH: usize = 6;
const SET_HEIGHT: usize = 7;
const SET_FOLLOW: usize = 8;
const SET_MOST: usize = 9;
const SET_AIR: usize = 10;
const SET_FIRST_ONLY: usize = 11;
const SET_JUMP: usize = 12;
const SET_SLICES: usize = 13;

/// Bytes of the cells' buffer and of the points'. (Each cell and each point
/// is four words of them: `i * 4 + 0..3` in [`SOURCE`].)
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;
/// Views of what [`fill`] writes, a ring (the march clamp's view lives with
/// its host texture: `HostTexture::march_uav`).
/// shortcut: a view must last until its list has run, and nothing here
/// waits for that: the ring is only long. The clamp takes up to 8 a frame,
/// so 4,096 come round after about 500 frames, where 64 came round after 8;
/// upgrade to slots retired by the list's fence if lists are ever held that
/// long (found by Codex's review of pull request #15).
const FILL_VIEWS: u32 = 4096;

static AMBIENT_COMPUTE_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bytes of the ambient stand-in's compute buffers alive now.
pub(crate) fn account_bytes() -> u64 {
    AMBIENT_COMPUTE_BYTES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Admission and accounting guard for one ambient compute buffer: holds its
/// reservation until the buffer exists, then counts its bytes until dropped.
struct ComputeBytes {
    bytes: u64,
    ticket: Option<crate::mem::Ticket>,
    accounted: bool,
}

impl ComputeBytes {
    fn reserve(bytes: u64, what: &'static str) -> Option<Self> {
        let ticket = crate::mem::reserve(
            crate::mem::Space::Gpu,
            crate::mem::Need::Optional,
            bytes,
            what,
        )
        .ok()?;
        Some(ComputeBytes { bytes, ticket: Some(ticket), accounted: false })
    }

    fn committed(mut self) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        AMBIENT_COMPUTE_BYTES.fetch_add(self.bytes, Relaxed);
        crate::mem::event(crate::mem::EventKind::Alloc, crate::mem::Owner::Compute, self.bytes);
        self.ticket = None;
        self.accounted = true;
        self
    }
}

impl Drop for ComputeBytes {
    fn drop(&mut self) {
        if self.accounted {
            AMBIENT_COMPUTE_BYTES.fetch_sub(self.bytes, std::sync::atomic::Ordering::Relaxed);
            crate::mem::event(crate::mem::EventKind::Free, crate::mem::Owner::Compute, self.bytes);
        }
    }
}

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    shared_gather: Option<ID3D12PipelineState>,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    /// Skin's fill (`VICTORY_SKIN_FILL`): its two programs and its views,
    /// made only with the switch on, and apart: a failure here leaves the
    /// stand-in itself standing.
    fill: Option<(ID3D12PipelineState, ID3D12PipelineState, ID3D12DescriptorHeap)>,
    /// The marched in-scatter's clamp (`VICTORY_AMBIENT_MARCH`), made as the
    /// fill is.
    march: Option<ID3D12PipelineState>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
    _cells_admitted: ComputeBytes,
    _points_admitted: ComputeBytes,
    step: u32,
    next: AtomicU32,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// Compiles `part` of [`SOURCE`] for `entry` and makes its pipeline state,
/// counting and naming each stage that fails.
fn build(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    part: &str,
    entry: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    let source = format!("#define {part}\n{SOURCE}");
    let entry_c = std::ffi::CString::new(entry).unwrap_or_default();
    stats::compile_attempt();
    let (compiled, text) = crate::host::compile_log(
        &source,
        windows::core::PCSTR(entry_c.as_ptr().cast()),
        s!("cs_5_1"),
    );
    let code = match compiled {
        Ok(code) => {
            stats::compiled();
            code
        }
        Err(e) => {
            stats::compile_failed();
            tracing::warn!(
                part,
                entry,
                error = %e,
                compiler = text.as_deref().unwrap_or("(no message)"),
                "ambient stand-in: a pass's shader did not compile"
            );
            return Err(e);
        }
    };
    // SAFETY: the root signature is live; the bytecode is read during creation.
    let made = unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        })
    };
    match made {
        Ok(pso) => {
            stats::pipeline();
            Ok(pso)
        }
        Err(e) => {
            stats::pipeline_failed();
            tracing::warn!(part, entry, error = %e, "ambient stand-in: a pass's pipeline state was not created");
            Err(e)
        }
    }
}

/// Why the stand-in was not made: an admission refusal can be retried once
/// memory is available; any other failure is permanent for the run.
#[derive(Debug)]
struct MakeError {
    error: windows::core::Error,
    admission: bool,
}

impl MakeError {
    fn refused() -> MakeError {
        MakeError { error: windows::core::Error::empty(), admission: true }
    }
}

impl From<windows::core::Error> for MakeError {
    fn from(error: windows::core::Error) -> MakeError {
        MakeError { error, admission: false }
    }
}

impl std::fmt::Display for MakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.admission { f.write_str("admission refused") } else { self.error.fmt(f) }
    }
}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> Result<Pass, MakeError> {
    // Reserve before building the pipelines: a refusal must be cheap and
    // retryable, not a permanent failure of the stand-in.
    let cells_admitted = ComputeBytes::reserve(CELL_BYTES, "ambient compute buffer (cells)")
        .ok_or_else(MakeError::refused)?;
    let points_admitted = ComputeBytes::reserve(POINT_BYTES, "ambient compute buffer (points)")
        .ok_or_else(MakeError::refused)?;
    // As the shader's `RS`, made here: Wine's compiler embeds none.
    use crate::rootsig::Param;
    let root = crate::rootsig::make(
        device,
        &[
            Param::Constants { register: 0, count: SET_WORDS },
            Param::SrvTable { register: 0, count: 1, visibility: D3D12_SHADER_VISIBILITY_ALL },
            Param::UavTable { register: 0, count: 1 },
            Param::Uav(1),
            Param::Uav(2),
            Param::Uav(3),
            Param::Uav(4),
        ],
        "indirect light stand-in",
    )
    .map_err(|e| {
        tracing::warn!(error = %e, "ambient stand-in: the root signature was not made");
        e
    })?;
    let keep = build(device, &root, "KEEP", "keep")?;
    let mean = build(device, &root, "KEEP", "mean")?;
    let place = build(device, &root, "PLACE", "place")?;
    let gather = build(device, &root, "GATHER", "gather")?;
    // The first frame of an A/B run can have the original path selected.
    let prepare_shared = crate::opt_in!("VICTORY_GATHER_SHARED");
    #[cfg(feature = "diagnostics")]
    let prepare_shared = prepare_shared || crate::ab::bit("VICTORY_GATHER_SHARED").is_some();
    let shared_gather = prepare_shared
        .then(|| build(device, &root, "GATHER\n#define SHARE", "gather"))
        .and_then(|made| made.inspect_err(|e| tracing::warn!(error = % e, "using the original ambient gather")).ok());
    let raise = build(device, &root, "RAISE", "raise")?;
    let air = build(device, &root, "AIR", "clear_air")?;
    let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    let views = || -> windows::core::Result<ID3D12DescriptorHeap> {
        // SAFETY: plain heap creation.
        unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: FILL_VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
    };
    let march = (march() > 0.0)
        .then(|| build(device, &root, "MARCH", "clear_march"))
        .and_then(|made| made.inspect_err(|e| tracing::warn!(error = %e, "no clamp of the marched in-scatter")).ok());
    let fill = skin_fill()
        .then(|| -> windows::core::Result<_> {
            let fill = build(device, &root, "FILL", "fill")?;
            let volume = build(device, &root, "FILL\n#define VOLUME", "fill")?;
            let heap = views().inspect_err(|e| {
                tracing::warn!(error = %e, "ambient stand-in: no view heap for the skin fill");
            })?;
            Ok((fill, volume, heap))
        })
        .and_then(|made| made.inspect_err(|e| tracing::warn!(error = %e, "skin: no fill of its probe images")).ok());
    let made = |bytes| {
        buffer(bytes).ok_or_else(|| {
            tracing::warn!(bytes, "ambient stand-in: no GPU buffer");
            windows::core::Error::empty()
        })
    };
    let cells = made(CELL_BYTES)?;
    let cells_admitted = cells_admitted.committed();
    let points = made(POINT_BYTES)?;
    let points_admitted = points_admitted.committed();
    Ok(Pass {
        root,
        keep,
        mean,
        place,
        gather,
        shared_gather,
        raise,
        air,
        fill,
        march,
        cells,
        points,
        _cells_admitted: cells_admitted,
        _points_admitted: points_admitted,
        // SAFETY: a plain query.
        step: unsafe { device.GetDescriptorHandleIncrementSize(kind) },
        next: AtomicU32::new(0),
    })
}

static PASS: OnceLock<Pass> = OnceLock::new();
static PASS_DEAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PASS_BUILD: Mutex<()> = Mutex::new(());

fn pass() -> Option<&'static Pass> {
    use std::sync::atomic::Ordering;
    if PASS_DEAD.load(Ordering::Acquire) {
        return None;
    }
    if let Some(pass) = PASS.get() {
        return Some(pass);
    }
    let _guard = PASS_BUILD.lock().unwrap_or_else(|e| e.into_inner());
    if PASS_DEAD.load(Ordering::Acquire) {
        return None;
    }
    if let Some(pass) = PASS.get() {
        return Some(pass);
    }
    let Some(host) = host() else {
        PASS_DEAD.store(true, Ordering::Release);
        tracing::warn!("ambient stand-in: no host D3D12 device");
        return None;
    };
    match make(&host.device, |bytes| host.uav_buffer(bytes)) {
        Ok(pass) => {
            let _ = PASS.set(pass);
            PASS.get()
        }
        Err(e) if e.admission => {
            // A refusal is recoverable: leave the pass unset so a later use
            // tries again when memory is available.
            tracing::warn!("ambient stand-in: compute buffers refused by admission; will retry");
            None
        }
        Err(e) => {
            PASS_DEAD.store(true, Ordering::Release);
            tracing::warn!(error = % e, "no stand-in for the indirect light: its shaders or resources were not made");
            None
        }
    }
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// Another UAV of this very resolve, using the same depth and dimensions.
    pub(crate) second: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    if !views_ok(role, views.size, views.slices) {
        stats::reject(stats::Reason::Dimensions);
        static BAD: std::sync::Once = std::sync::Once::new();
        BAD.call_once(|| {
            tracing::warn!(
                ?role,
                width = views.size[0],
                height = views.size[1],
                slices = views.slices,
                "no stand-in for the indirect light: image dimensions cannot be dispatched"
            );
        });
        return false;
    }
    let (level, constant) = match set() {
        Set::Off => return false,
        Set::Estimate(level) => (level, 0.0f32),
        Set::Constant(level) => (0.0, level),
    };
    if role != Role::Radiance && constant == 0.0 && !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    if role == Role::March || role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 4 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; SET_WORDS as usize];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[SET_WIDTH] = views.size[0];
    words[SET_HEIGHT] = views.size[1];
    words[SET_SLICES] = views.slices;
    // (The mean alone reads these two; the clock is asked at a keeping only.)
    if role == Role::Radiance {
        words[SET_FOLLOW] = follow(frame_ms()).to_bits();
        words[SET_JUMP] = settle().map_or(0.0, |[_, jump]| jump).to_bits();
    }
    words[SET_MOST] = most().to_bits();
    words[SET_AIR] = air().to_bits();
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        list.count_command();
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, SET_WORDS, words.as_ptr().cast(), 0);
        if let Some(depth) = views.depth {
            l.SetComputeRootDescriptorTable(1, depth);
        }
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(5, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(6, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            list.count_command();
            stats::dispatched();
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air => run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2)),
            // (Returned above: before its program, not after.)
            Role::March => {}
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    if crate::opt_in!("VICTORY_GATHER_SHARED") && let Some(shared) = &pass.shared_gather {
                        run(shared, 10, 45, 1);
                    } else {
                        run(&pass.gather, 20, 45, 1);
                    }
                }
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                if let Some(second) = views.second && constant == 0.0 {
                    // run ends with a UAV barrier. Only the output changes.
                    // The depth SRV, cells and gathered points are still bound.
                    l.SetComputeRootDescriptorTable(2, second);
                    run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                }
            }
        }
    }
    true
}

/// One value in every texel of `image` (a texture a draw is about to read:
/// to unordered access, filled, back), or in its first layer alone and 0 in
/// the others: the constant, or the share of the slow mean. Sets the list's
/// view heap and replaces its compute root signature and pipeline; false if
/// it recorded nothing.
pub(crate) fn fill(list: &HostList, image: This, first_only: bool) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    let Some(host) = host() else {
        return false;
    };
    let Some((flat, deep, views)) = &pass.fill else {
        return false;
    };
    let (level, constant) = match set() {
        Set::Off => return false,
        Set::Estimate(level) => (level, 0.0f32),
        Set::Constant(level) => (0.0, level),
    };
    if constant == 0.0 && !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(texture) = crate::resource::host_resource(image) else {
        stats::reject(stats::Reason::Missing);
        return false;
    };
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    if !fill_ok(&d) {
        if dims_ok(&d, 1) {
            stats::reject(stats::Reason::Format);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(format = d.Format.0, flags = d.Flags.0, width = d.Width, "skin: a probe image that cannot be filled");
            });
        } else {
            stats::reject(stats::Reason::Dimensions);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(width = d.Width, height = d.Height, layers = d.DepthOrArraySize, "skin: a probe image with dimensions that cannot be filled");
            });
        }
        return false;
    }
    let volume = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let layers = u32::from(d.DepthOrArraySize);
    let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: d.Format,
        ViewDimension: if volume { D3D12_UAV_DIMENSION_TEXTURE3D } else { D3D12_UAV_DIMENSION_TEXTURE2DARRAY },
        Anonymous: if volume {
            D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: layers },
            }
        } else {
            D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_UAV {
                    MipSlice: 0,
                    FirstArraySlice: 0,
                    ArraySize: layers,
                    PlaneSlice: 0,
                },
            }
        },
    };
    const WRITTEN: u32 = D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32;
    const READ: u32 =
        (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0) as u32;
    crate::list::ensure_state(list, image, WRITTEN);
    list.keep(texture);
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let slot = pass.next.fetch_add(1, Ordering::Relaxed) % FILL_VIEWS;
    let mut words = [0u32; SET_WORDS as usize];
    words[0] = level.to_bits();
    words[1] = constant.to_bits();
    words[SET_WIDTH] = d.Width as u32;
    words[SET_HEIGHT] = d.Height;
    words[SET_FIRST_ONLY] = f32::from(u8::from(first_only)).to_bits();
    words[SET_SLICES] = layers;
    let l = &list.list;
    // SAFETY: an open list; a slot of our heap; a live texture the list
    // keeps, in the unordered-access state; buffers the list keeps.
    unsafe {
        let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + (slot * pass.step) as usize,
        };
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: views.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(slot * pass.step),
        };
        host.device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, Some(&view), cpu);
        l.SetDescriptorHeaps(&[Some(views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, SET_WORDS, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(2, gpu);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(5, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(6, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(if volume { deep } else { flat });
        l.Dispatch((d.Width as u32).div_ceil(8), d.Height.div_ceil(8), layers);
        list.count_command();
        stats::dispatched();
    }
    uav_barrier(l);
    list.count_command();
    crate::list::ensure_state(list, image, READ);
    #[cfg(feature = "diagnostics")]
    {
        crate::capture::note_target(image);
        list.note_op(|| format!("ambient SkinFill target={image:p} layers={layers} first_only={first_only}"));
    }
    static TOLD: Mutex<u32> = Mutex::new(0);
    let mut said = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if *said < 4 {
        *said += 1;
        tracing::info!(width = d.Width, height = d.Height, layers, volume, first_only, "skin: a probe image gets the stand-in's light");
    }
    true
}

/// Holds `image` (the gathered in-scatter a reconstruct is about to read:
/// to unordered access, clamped, back) to [`march`] times the slow mean's
/// luminance, hue kept. Sets the list's view heap and replaces its compute
/// root signature and pipeline; false if it recorded nothing.
pub(crate) fn clear_march(list: &HostList, image: This) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    let Some(host) = host() else {
        return false;
    };
    let Some(clamp) = &pass.march else {
        return false;
    };
    // (The slow mean: none with the constant, none before a keeping.)
    if !matches!(set(), Set::Estimate(_)) || !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(copy) = crate::resource::host_copy(image) else {
        stats::reject(stats::Reason::Missing);
        return false;
    };
    // SAFETY: a live resource.
    let d = unsafe { copy.texture.GetDesc() };
    if !march_ok(&d) {
        if dims_ok(&d, 1) {
            stats::reject(stats::Reason::Format);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(format = d.Format.0, flags = d.Flags.0, width = d.Width, "marched in-scatter: an image that cannot be clamped");
            });
        } else {
            stats::reject(stats::Reason::Dimensions);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(width = d.Width, height = d.Height, "marched in-scatter: dimensions that cannot be clamped");
            });
        }
        return false;
    }
    let views = match copy.march_uav(&host.device) {
        Ok(views) => views,
        Err(e) => {
            stats::reject(stats::Reason::Allocation);
            static WARN: std::sync::Once = std::sync::Once::new();
            WARN.call_once(|| tracing::warn!(error = %e, "no UAV for the marched in-scatter"));
            return false;
        }
    };
    const WRITTEN: u32 = D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32;
    const READ: u32 =
        (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0) as u32;
    list.settle(&copy, WRITTEN);
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let mut words = [0u32; SET_WORDS as usize];
    words[SET_WIDTH] = d.Width as u32;
    words[SET_HEIGHT] = d.Height;
    words[SET_AIR] = march().to_bits();
    let l = &list.list;
    // (The title's gathers before it wrote the image through other views.)
    uav_barrier(l);
    list.count_command();
    // SAFETY: an open list; the list's texture state holds this exact copy
    // and its immutable heap until reset; buffers the list keeps.
    unsafe {
        let gpu = views.GetGPUDescriptorHandleForHeapStart();
        l.SetDescriptorHeaps(&[Some(views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, SET_WORDS, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(2, gpu);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(5, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(6, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(clamp);
        l.Dispatch((d.Width as u32).div_ceil(8), d.Height.div_ceil(8), 1);
        list.count_command();
        stats::dispatched();
    }
    uav_barrier(l);
    list.count_command();
    list.settle(&copy, READ);
    #[cfg(feature = "diagnostics")]
    {
        crate::capture::note_target(image);
        list.note_op(|| format!("ambient March target={image:p}"));
    }
    static TOLD: Mutex<u32> = Mutex::new(0);
    let mut said = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if *said < 4 {
        *said += 1;
        tracing::info!(width = d.Width, height = d.Height, most = march(), "the marched in-scatter is held to the light of the room");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ambient compute buffers reserve before allocation, count their bytes
    /// in the compute bucket, and release both on drop.
    #[test]
    fn compute_buffers_are_admitted_and_counted() {
        let _normal = crate::mem::force_pressure(Some(crate::mem::Pressure::Normal));
        let before = account_bytes();
        let committed = crate::mem::accounted().committed().expect("accounting does not overflow");
        {
            let _budget = crate::mem::force_budget(Some(crate::mem::BudgetOverride {
                limits: crate::mem::Limits {
                    host_soft: Some(committed),
                    host_hard: Some(committed),
                },
                unified: true,
                figures: None,
            }));
            assert!(ComputeBytes::reserve(CELL_BYTES, "test ambient compute buffer").is_none());
            assert_eq!(account_bytes(), before);
            assert!(crate::mem::recent_events().iter().any(|e| {
                e.kind == crate::mem::EventKind::Refuse && e.owner == crate::mem::Owner::Admission
            }));
        }
        {
            let huge = u64::MAX / 4;
            let _budget = crate::mem::force_budget(Some(crate::mem::BudgetOverride {
                limits: crate::mem::Limits {
                    host_soft: Some(huge),
                    host_hard: Some(huge),
                },
                unified: true,
                figures: None,
            }));
            let guard = ComputeBytes::reserve(CELL_BYTES, "test")
                .expect("compute buffer admitted");
            assert_eq!(account_bytes(), before, "not counted before it exists");
            let guard = guard.committed();
            assert_eq!(account_bytes(), before + CELL_BYTES);
            assert!(crate::mem::recent_events().iter().any(|e| {
                e.kind == crate::mem::EventKind::Alloc
                    && e.owner == crate::mem::Owner::Compute
                    && e.bytes == CELL_BYTES
            }));
            drop(guard);
            assert_eq!(account_bytes(), before);
            assert!(crate::mem::recent_events().iter().any(|e| {
                e.kind == crate::mem::EventKind::Free
                    && e.owner == crate::mem::Owner::Compute
                    && e.bytes == CELL_BYTES
            }));
        }
    }

    /// An admission refusal of the ambient compute buffers does not disable
    /// the stand-in permanently: the next call builds it once admitted.
    #[test]
    fn pass_retries_after_admission_refusal() {
        use std::sync::atomic::Ordering;
        let Some(_host) = host() else {
            return;
        };
        if PASS.get().is_some() || PASS_DEAD.load(Ordering::Acquire) {
            return; // an earlier test already built or permanently failed it
        }
        let _normal = crate::mem::force_pressure(Some(crate::mem::Pressure::Normal));
        let before = account_bytes();
        let committed = crate::mem::accounted().committed().expect("accounting does not overflow");
        {
            let _budget = crate::mem::force_budget(Some(crate::mem::BudgetOverride {
                limits: crate::mem::Limits {
                    host_soft: Some(committed),
                    host_hard: Some(committed),
                },
                unified: true,
                figures: None,
            }));
            assert!(pass().is_none(), "ambient pass refused by admission");
            assert_eq!(account_bytes(), before);
        }
        {
            let huge = u64::MAX / 4;
            let _budget = crate::mem::force_budget(Some(crate::mem::BudgetOverride {
                limits: crate::mem::Limits {
                    host_soft: Some(huge),
                    host_hard: Some(huge),
                },
                unified: true,
                figures: None,
            }));
            assert!(pass().is_some(), "ambient pass retried after refusal");
            assert_eq!(account_bytes(), before + CELL_BYTES + POINT_BYTES);
        }
    }

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
        assert_eq!(parse_settle(""), None);
        assert_eq!(parse_settle("0"), None);
        assert_eq!(parse_settle("250"), Some([250.0, 3.0]));
        assert_eq!(parse_settle("250, 0"), Some([250.0, 0.0]));
        assert_eq!(multiple(""), 0.0);
        assert_eq!(multiple("0"), 0.0);
        assert_eq!(multiple("-1"), 0.0);
        assert_eq!(multiple("nan"), 0.0);
        assert_eq!(multiple(" 1.5 "), 1.5);
    }

    #[test]
    fn dual_resolve_requires_an_opt_in_without_custom_slots() {
        let estimated = Set::Estimate(0.8);
        assert!(!dual_enabled(None, false, estimated));
        assert!(!dual_enabled(Some("0"), false, estimated));
        assert!(!dual_enabled(Some("yes"), false, estimated));
        assert!(!dual_enabled(Some("1"), true, estimated));
        assert!(!dual_enabled(Some("1"), false, Set::Off));
        assert!(!dual_enabled(Some("1"), false, Set::Constant(1.0)));
        assert!(dual_enabled(Some("1"), false, estimated));
    }

    #[test]
    fn dual_resolve_requires_two_matching_pairs_with_distinct_backing() {
        let (a, b) = ((11, 101), (12, 102));
        assert!(resolve_pairs([a, a, b, b]));
        assert!(!resolve_pairs([a, a, b, a]));
        assert!(!resolve_pairs([a, (11, 103), b, b]));
        assert!(!resolve_pairs([a, a, (12, 101), (12, 101)]));
        assert!(!resolve_pairs([a, a, (11, 102), (11, 102)]));
        assert!(!resolve_pairs([a, a, (0, 0), (0, 0)]));
    }

    #[test]
    fn dual_resolve_rejects_other_sizes_formats_layers_and_views() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC};
        let size = (640, 360);
        let image = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: size.0,
            Height: size.1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Format: DXGI_FORMAT_R32_UINT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let view = [42, 4, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(resolve_uav(&image, Some(&view), size));
        assert!(resolve_uav(&image, None, size));
        for (field, value) in [(0, 41), (1, 5), (2, 1), (3, 1)] {
            let mut other = view;
            other[field] = value;
            assert!(!resolve_uav(&image, Some(&other), size));
        }
        for other in [
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..image },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..image },
            D3D12_RESOURCE_DESC { Width: 320, ..image },
            D3D12_RESOURCE_DESC { Height: 180, ..image },
            D3D12_RESOURCE_DESC { MipLevels: 2, ..image },
            D3D12_RESOURCE_DESC { Format: Default::default(), ..image },
            D3D12_RESOURCE_DESC {
                Flags: image.Flags | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..image
            },
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..image },
        ] {
            assert!(!resolve_uav(&other, Some(&view), size));
        }
    }

    #[test]
    fn skin_settings() {
        assert_eq!(slots(""), [176]);
        assert_eq!(slots("152, 160,x"), [152, 160]);
        assert!(skin_named(b"..PS_MATERIAL_SHEEN_ANISOTROPY_SSS_1234..", false));
        assert!(!skin_named(b"..PS_PLAYER_SKIN_1234..", false));
        assert!(skin_named(b"..PS_PLAYER_SKIN_1234..", true));
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"..CS_ReconstructRaymarchClassifiedFull_2d384eab_Wrapped.."), Some(Role::March));
        assert_eq!(role(b"CS_ReconstructRaymarchClassifiedNoAlpha_2d384eab"), Some(Role::March));
        assert_eq!(role(b"CS_ReconstructRaymarch_High_66f3d2a0"), None);
        assert_eq!(role(b"CS_TemporalResolve"), None);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        // The fixed dispatch dimensions and unguarded final tile are
        // valid only as long as these constants describe the same grid.
        for exact in ["#define CX 64", "#define CY 36", "#define PX 160", "#define PY 90", "#define TILE 32"] {
            assert!(SOURCE.lines().any(|l| l == exact), "{exact}");
        }
        // The tiled gather compiles too: it avoids groupshared arrays, whose
        // stores vkd3d-shader rejects with E5017, by using scalar shared slots.
        let (compiled, text) = crate::host::compile_log(
            &format!("#define GATHER\n#define SHARE\n{SOURCE}"),
            s!("gather"),
            s!("cs_5_1"),
        );
        if let Err(e) = compiled {
            panic!("the tiled gather: {e:?}: {text:?}");
        }
        // Every other pass, alone: a pass that does not compile is missing
        // from the stand-in.
        let part = |defines: &str, entry: &str| {
            let entry = std::ffi::CString::new(entry).unwrap();
            crate::host::compile(
                &format!("{defines}\n{SOURCE}"),
                windows::core::PCSTR(entry.as_ptr().cast()),
                s!("cs_5_1"),
            )
        };
        for (defines, entry) in [
            ("#define KEEP", "keep"),
            ("#define KEEP", "mean"),
            ("#define PLACE", "place"),
            ("#define GATHER", "gather"),
            ("#define RAISE", "raise"),
            ("#define AIR", "clear_air"),
            ("#define MARCH", "clear_march"),
            ("#define FILL", "fill"),
            ("#define FILL\n#define VOLUME", "fill"),
        ] {
            part(defines, entry).unwrap_or_else(|e| panic!("{defines} {entry}: {e:?}"));
        }
        let Some(host) = host() else {
            return;
        };
        let made = make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
        if crate::opt_in!("VICTORY_GATHER_SHARED") {
            assert!(made.shared_gather.is_some());
        }
        // (Made only with its switch on, so compiled here by itself.)
        crate::host::compile(&format!("#define MARCH\n{SOURCE}"), s!("clear_march"), s!("cs_5_1")).expect("the march clamp");
    }
}

#[cfg(test)]
mod device;
