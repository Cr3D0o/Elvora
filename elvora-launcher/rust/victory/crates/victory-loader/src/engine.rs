//! Verified RAGE 9 engine-level graphics quality controls for
//! `game_scarlett_master.exe` (build `1.0.2.1`, Xbox Series X|S).
//!
//! Ported conceptually from `HSgod/ps5-fpsunlocker-gta6` (`low_shadows` and
//! `low_volumetric`), with every RVA and expected byte sequence independently
//! disassembled and verified against `game_scarlett_master.exe` (`1.0.2.1`):
//!
//! - **`VICTORY_LOW_SHADOWS`** (`0`/unset = stock, `1`/`1280`/`low` = 1280 px
//!   shadow atlas tier [PS5 `low_shadows=1` match], `2`/`1024`/`ultra` = 1024 px
//!   engine default fallback, `1536`/`med` = tier 0, `2048`/`high` = tier 2):
//!   Patches the central `GetShadowMapResolution(out, tier, half_flag, ...)`
//!   helper at `+0x1ce8bb0` (which indexes the `u32[4]` tier table at
//!   `+0x63deff8`: `[1536, 1280, 2048, 4096]`). All four engine callers
//!   (`+0xcc38e6` primary shadow atlas, `+0xcc39e2` secondary half-res atlas,
//!   `+0x5a40f85`, and `CSettingsManager::ApplySettings -> +0x5ad0aae` which
//!   computes `1024.0f / shadow_res` into `+0x84ddbc0`) call `+0x1ce8bb0`, so
//!   patching it once keeps both render-target sizes and shader texel scales
//!   synchronized.
//!
//! - **`VICTORY_LOW_VOLUMETRIC`** (`0`/unset = stock, `1` = 128 px / 7 mips
//!   [PS5 `low_volumetric=1` match]):
//!   Patches the volumetric / reflection map setter at `+0x1c9bea0` (called
//!   from `CSettingsManager::ApplySettings` at `+0x2243605 -> +0x599c810 ->
//!   +0x1c9bea0`). Clearing its `setg al` (`0f 9f c0` -> `90 90 90`) leaves
//!   `eax = 0`, fixing the map resolution (`+0x8551628`) to `128 << 0 = 128`
//!   and mip count (`+0x855162c`) to `7 + 0 = 7` (instead of `256` / `8`).
//!
//! - **`VICTORY_VOLUMETRIC_QUALITY`**, **`VICTORY_TREE_QUALITY`**,
//!   **`VICTORY_TREE_TESS`**, **`VICTORY_GRASS_SHADOWS`**,
//!   **`VICTORY_SHADOW_EXTRAS`** and **`VICTORY_TESS_LOW`**: byte-checked
//!   overrides of the matching settings hand-offs in
//!   `CSettingsManager::ApplySettings` and the shadow settings apply.
//!
//! Each setting is OFF by default, compared byte-for-byte before writing, and
//! publishes its outcome in `VICTORY_ENGINE_STATUS_<NAME>` (`Done` / `Differs`
//! / `Failed`).

#[cfg(windows)]
use crate::patched::Patched;
use crate::resolution::Site;
#[cfg(windows)]
use crate::resolution::matches;

/// Shadow map resolution override requested via `VICTORY_LOW_SHADOWS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowPreset {
    /// Tier 1 (`1280` px, `1280x5120` 4-cascade atlas): exact PS5 `low_shadows=1`.
    Low1280,
    /// Engine fallback (`1024` px, `1024x4096` 4-cascade atlas): smallest native size.
    UltraLow1024,
    /// Tier 0 (`1536` px).
    Med1536,
    /// Tier 2 (`2048` px).
    High2048,
}

impl ShadowPreset {
    pub fn parse(spec: &str) -> Option<Self> {
        match spec.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "off" | "stock" => None,
            "1" | "low" | "1280" => Some(Self::Low1280),
            "2" | "ultra" | "ultralow" | "1024" => Some(Self::UltraLow1024),
            "med" | "medium" | "1536" => Some(Self::Med1536),
            "high" | "2048" => Some(Self::High2048),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low1280 => "1280px (tier 1)",
            Self::UltraLow1024 => "1024px (ultra-low)",
            Self::Med1536 => "1536px (tier 0)",
            Self::High2048 => "2048px (tier 2)",
        }
    }
}

/// Reads `VICTORY_LOW_SHADOWS`. `None` if unset, `0`, or unrecognized (logged).
pub fn asked_low_shadows() -> Option<ShadowPreset> {
    let spec = std::env::var("VICTORY_LOW_SHADOWS").ok()?;
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("stock") {
        return None;
    }
    let preset = ShadowPreset::parse(trimmed);
    if preset.is_none() {
        eprintln!("VIctory: VICTORY_LOW_SHADOWS={spec}: expected 0 (stock), 1/1280 (low), 2/1024 (ultra-low), 1536, or 2048");
    }
    preset
}

/// Reads `VICTORY_LOW_VOLUMETRIC` (`1` = force 128 px / 7 mips).
pub fn asked_low_volumetric() -> bool {
    std::env::var("VICTORY_LOW_VOLUMETRIC")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "low" | "128"))
}

/// Parses a RAGE 9 quality tier (`enum.0xaae5818c`: `0=Low, 1=Medium, 2=High, 3=Ultra`).
pub fn parse_quality_tier(spec: &str) -> Option<u32> {
    match spec.trim().to_ascii_lowercase().as_str() {
        "0" | "low" => Some(0),
        "1" | "med" | "medium" => Some(1),
        "2" | "high" => Some(2),
        "3" | "ultra" => Some(3),
        _ => None,
    }
}

/// Reads `VICTORY_VOLUMETRIC_QUALITY` (`0`/`low`, `1`/`med`, `2`/`high`, `3`/`ultra`; unset/`stock`/`off` = untouched).
pub fn asked_volumetric_quality() -> Option<u32> {
    let spec = std::env::var("VICTORY_VOLUMETRIC_QUALITY").ok()?;
    let s = spec.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("stock") || s.eq_ignore_ascii_case("off") {
        return None;
    }
    parse_quality_tier(s)
}

/// Reads `VICTORY_TREE_QUALITY` (`low`/`0`, `med`/`1`, `high`/`2`, `ultra`/`3`; unset/`stock`/`off` = untouched).
pub fn asked_tree_quality() -> Option<u32> {
    let spec = std::env::var("VICTORY_TREE_QUALITY").ok()?;
    let s = spec.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("stock") || s.eq_ignore_ascii_case("off") {
        return None;
    }
    parse_quality_tier(s)
}

/// Reads `VICTORY_TREE_TESS` (`0`/`off` = force `treeTessellationEnabled = false`).
pub fn asked_disable_tree_tess() -> bool {
    std::env::var("VICTORY_TREE_TESS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
}

/// Reads `VICTORY_GRASS_SHADOWS` (`0`/`off`/`low` = force `shadowGrassShadows = Low (0)`).
pub fn asked_disable_grass_shadows() -> bool {
    std::env::var("VICTORY_GRASS_SHADOWS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "low" | "false"))
}

/// Reads `VICTORY_SHADOW_EXTRAS` (`0`/`off` = disable `shadowAlphaTintedShadows` & `shadowParticleShadows`).
pub fn asked_disable_shadow_extras() -> bool {
    std::env::var("VICTORY_SHADOW_EXTRAS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
}

/// Reads `VICTORY_TESS_LOW` (`1`/`on`/`low` = force `tessellation = Low (0)` & `deepsurfaceQuality = Low (0)`).
pub fn asked_tess_low() -> bool {
    std::env::var("VICTORY_TESS_LOW")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "low" | "true"))
}

/// Verified image RVA of the `u32[4]` shadow map resolution table
/// `[1536, 1280, 2048, 4096]` in `game_scarlett_master.exe` `1.0.2.1`.
pub const SHADOW_TABLE_RVA: usize = 0x63deff8;

/// Verified image RVAs written by [`VOLUMETRIC_RES`]:
/// dirty flag (`+0x8554a74`), tier flag (`+0x8551640`), resolution (`+0x8551628`),
/// and mip count (`+0x855162c`).
pub const VOLUMETRIC_DIRTY_RVA: usize = 0x8554a74;
pub const VOLUMETRIC_TIER_RVA: usize = 0x8551640;
pub const VOLUMETRIC_RES_RVA: usize = 0x8551628;
pub const VOLUMETRIC_MIPS_RVA: usize = 0x855162c;

/// `+0x1ce8bb0`..`+0x1ce8bd3` (`game_scarlett_master.exe` `1.0.2.1`):
/// `GetShadowMapResolution(out, tier, half_flag, ...)` prologue and tier-table lookup.
pub const SHADOW_RES: Site = Site {
    at: 0x1ce8bb0,
    what: "shadow map resolution tier lookup",
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, // push rsi; push rdi; push rbx; sub rsp, 20h
        0xbe, 0x00, 0x04, 0x00, 0x00, // mov esi, 400h (1024 default)
        0x83, 0xfa, 0x03, // cmp edx, 3                   [+12]
        0x77, 0x0d, // ja +0xd (to +0x1ce8bce)      [+15]
        0x89, 0xd0, // mov eax, edx                 [+17]
        0x4c, 0x8d, 0x15, 0x2e, 0x64, 0x6f, 0x04, // lea r10, [+0x63deff8]        [+19]
        0x41, 0x8b, 0x34, 0x82, // mov esi, [r10+rax*4]         [+26]
        0x48, 0x8b, 0x7c, 0x24, 0x60, // mov rdi, [rsp+60h]           [+30]
    ],
};

/// `+0x1c9bea0`..`+0x1c9bece` (`game_scarlett_master.exe` `1.0.2.1`):
/// Volumetric / reflection map resolution & mip setter called from
/// `CSettingsManager::ApplySettings` (`+0x2243605 -> +0x599c810 -> +0x1c9bea0`).
pub const VOLUMETRIC_RES: Site = Site {
    at: 0x1c9bea0,
    what: "volumetric/reflection map resolution setter",
    bytes: &[
        0x31, 0xc0, // xor eax, eax
        0x85, 0xc9, // test ecx, ecx
        0xb9, 0x80, 0x00, 0x00, 0x00, // mov ecx, 80h (128)
        0xc6, 0x05, 0xc4, 0x8b, 0x8b, 0x06, 0x01, // mov byte [+0x8554a74], 1
        0x0f, 0x9f, 0xc0, // setg al                      [+16]
        0xc4, 0xe2, 0x79, 0xf7, 0xc9, // shlx ecx, ecx, eax
        0x89, 0x05, 0x82, 0x57, 0x8b, 0x06, // mov [+0x8551640], eax
        0x83, 0xc0, 0x07, // add eax, 7
        0x89, 0x0d, 0x61, 0x57, 0x8b, 0x06, // mov [+0x8551628], ecx
        0x89, 0x05, 0x5f, 0x57, 0x8b, 0x06, // mov [+0x855162c], eax
        0xc3, // ret
    ],
};

/// `+0x22436c7`..`+0x22436d5` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` loading `volumetricsRaymarchQuality` (`[rsi+0x194]`)
/// before `vzeroupper; call +0x5ed7ba0` (writes `[+0x849ad38]`).
pub const VOL_RAYMARCH_CALL: Site = Site {
    at: 0x22436c7,
    what: "volumetrics raymarch quality override",
    bytes: &[
        0x8b, 0x8e, 0x94, 0x01, 0x00, 0x00, // mov ecx, [rsi+0x194]
        0xc5, 0xf8, 0x77, // vzeroupper
        0xe8, 0xcb, 0x44, 0xc9, 0x03, // call +0x5ed7ba0
    ],
};

/// `+0x22436d5`..`+0x22436e0` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` loading `volumetricsLightingQuality` (`[rsi+0x190]`)
/// before `call +0x5ed7bb0` (writes `[+0x849ad3c]`).
pub const VOL_LIGHT_CALL: Site = Site {
    at: 0x22436d5,
    what: "volumetrics lighting quality override",
    bytes: &[
        0x8b, 0x8e, 0x90, 0x01, 0x00, 0x00, // mov ecx, [rsi+0x190]
        0xe8, 0xd0, 0x44, 0xc9, 0x03, // call +0x5ed7bb0
    ],
};

/// `+0x22436e9`..`+0x22436f4` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` loading `treeTessellationEnabled` (`[rsi+0x17c]`)
/// before `call +0x5ebb980` (writes `byte [+0x876fea0]`).
pub const TREE_TESS_CALL: Site = Site {
    at: 0x22436e9,
    what: "tree tessellation override",
    bytes: &[
        0x8a, 0x8e, 0x7c, 0x01, 0x00, 0x00, // mov cl, [rsi+0x17c]
        0xe8, 0x8c, 0x82, 0xc7, 0x03, // call +0x5ebb980
    ],
};

/// `+0x22436f4`..`+0x22436ff` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` loading `shadowGrassShadows` (`[rsi+0x154]`)
/// before `call +0x58cb810`.
pub const SHADOW_GRASS_CALL: Site = Site {
    at: 0x22436f4,
    what: "grass shadows quality override",
    bytes: &[
        0x8b, 0x8e, 0x54, 0x01, 0x00, 0x00, // mov ecx, [rsi+0x154]
        0xe8, 0x11, 0x81, 0x68, 0x03, // call +0x58cb810
    ],
};

/// `+0x22436ff`..`+0x224370a` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` loading `treeQuality` (`[rsi+0x178]`)
/// for the primary tree LOD setter `call +0x5eb7870`.
pub const TREE_QUAL_1_CALL: Site = Site {
    at: 0x22436ff,
    what: "tree quality override (primary)",
    bytes: &[
        0x8b, 0x8e, 0x78, 0x01, 0x00, 0x00, // mov ecx, [rsi+0x178]
        0xe8, 0x66, 0x41, 0xc7, 0x03, // call +0x5eb7870
    ],
};

/// `+0x2243715`..`+0x2243720` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` loading `treeQuality` (`[rsi+0x178]`)
/// for the secondary tree LOD setter `call +0x5ebb990`.
pub const TREE_QUAL_2_CALL: Site = Site {
    at: 0x2243715,
    what: "tree quality override (secondary)",
    bytes: &[
        0x8b, 0x8e, 0x78, 0x01, 0x00, 0x00, // mov ecx, [rsi+0x178]
        0xe8, 0x70, 0x82, 0xc7, 0x03, // call +0x5ebb990
    ],
};

/// `+0x5ad0a73`..`+0x5ad0a93` (`game_scarlett_master.exe` `1.0.2.1`):
/// Inside shadow settings apply (`+0x5ad09f0`), loading `shadowAlphaTintedShadows`
/// (`[rsi+0x150]`) and `shadowParticleShadows` (`[rsi+0x159]`).
pub const SHADOW_ALPHA_PARTICLE: Site = Site {
    at: 0x5ad0a73,
    what: "alpha-tinted & particle shadows override",
    bytes: &[
        0x8a, 0x8e, 0x50, 0x01, 0x00, 0x00, // mov cl, [rsi+0x150]
        0xe8, 0xf2, 0x4e, 0x53, 0xfa, // call +0x5970
        0x88, 0x05, 0xa1, 0xc3, 0xa0, 0x02, // mov byte [+0x84dce25], al
        0x45, 0x31, 0xc9, // xor r9d, r9d
        0x8a, 0x86, 0x59, 0x01, 0x00, 0x00, // mov al, [rsi+0x159]
        0x88, 0x05, 0xa1, 0xc3, 0xa0, 0x02, // mov byte [+0x84dce34], al
    ],
};

/// `+0x2243738`..`+0x2243749` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` loading `tessellation` (`[rsi+0x80]`) and
/// `deepsurfaceQuality` (`[rsi+0xb8]`) before `call +0x2607a00`.
pub const TESS_DEEPSURF_CALL: Site = Site {
    at: 0x2243738,
    what: "tessellation & deepsurface quality override",
    bytes: &[
        0x8b, 0x8e, 0x80, 0x00, 0x00, 0x00, // mov ecx, [rsi+0x80]
        0x8b, 0x96, 0xb8, 0x00, 0x00, 0x00, // mov edx, [rsi+0xb8]
        0xe8, 0xb7, 0x42, 0x3c, 0x00, // call +0x2607a00
    ],
};

/// Replacement bytes for [`SHADOW_RES`] for `preset`.
///
/// Only bytes `12..19` (`cmp edx, 3; ja +0xd; mov eax, edx`) are changed:
/// - Table tiers replace them with `mov edx, <tier>; mov eax, edx`, keeping
///   `edx` valid for the downstream cascade/mip check (`cmp edx, 2`) at `+0x1ce8bf2`.
/// - `UltraLow1024` replaces them with `mov edx, 1; jmp +0xb` (landing on
///   `mov rdi, [rsp+60h]` at byte 30 = `+0x1ce8bce`), keeping `esi = 1024` and
///   `edx = 1`.
pub fn shadow_res_code(preset: ShadowPreset) -> Vec<u8> {
    let mut code = SHADOW_RES.bytes.to_vec();
    match preset {
        ShadowPreset::Med1536 => {
            code[12..19].copy_from_slice(&[0xba, 0x00, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        }
        ShadowPreset::Low1280 => {
            code[12..19].copy_from_slice(&[0xba, 0x01, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        }
        ShadowPreset::High2048 => {
            code[12..19].copy_from_slice(&[0xba, 0x02, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        }
        ShadowPreset::UltraLow1024 => {
            // mov edx, 1 ; jmp +0x0b (19 + 11 = 30 -> +0x1ce8bce)
            code[12..19].copy_from_slice(&[0xba, 0x01, 0x00, 0x00, 0x00, 0xeb, 0x0b]);
        }
    }
    code
}

/// Replacement bytes for [`VOLUMETRIC_RES`]: NOPs out `setg al` (`+16..+19`)
/// so `eax` remains `0`, fixing resolution to `128` and mip count to `7`.
pub fn low_volumetric_code() -> Vec<u8> {
    let mut code = VOLUMETRIC_RES.bytes.to_vec();
    code[16..19].copy_from_slice(&[0x90, 0x90, 0x90]);
    code
}

/// Replaces a 6-byte `mov ecx, [rsi+off]` prefix in a `Site` with
/// `mov ecx, tier; nop` (`b9 <u32> 90`), preserving the trailing call.
pub fn replace_ecx_imm(site: &Site, tier: u32) -> Vec<u8> {
    let mut code = site.bytes.to_vec();
    code[0] = 0xb9; // mov ecx, imm32
    code[1..5].copy_from_slice(&tier.to_le_bytes());
    code[5] = 0x90; // nop
    code
}

/// Replaces the 6-byte `mov cl, [rsi+0x17c]` prefix of [`TREE_TESS_CALL`] with
/// `mov cl, 0; 4x nop`.
pub fn disable_tree_tess_code() -> Vec<u8> {
    let mut code = TREE_TESS_CALL.bytes.to_vec();
    code[0..6].copy_from_slice(&[0xb1, 0x00, 0x90, 0x90, 0x90, 0x90]);
    code
}

/// Forces `shadowAlphaTintedShadows = 0` (`mov cl, 0`) and
/// `shadowParticleShadows = 0` (`mov al, 0`) inside [`SHADOW_ALPHA_PARTICLE`].
pub fn disable_shadow_extras_code() -> Vec<u8> {
    let mut code = SHADOW_ALPHA_PARTICLE.bytes.to_vec();
    code[0..6].copy_from_slice(&[0xb1, 0x00, 0x90, 0x90, 0x90, 0x90]);
    code[20..26].copy_from_slice(&[0xb0, 0x00, 0x90, 0x90, 0x90, 0x90]);
    code
}

/// Forces `tessellation = 0` (`mov ecx, 0`) and `deepsurfaceQuality = 0`
/// (`mov edx, 0`) in [`TESS_DEEPSURF_CALL`].
pub fn tess_low_code() -> Vec<u8> {
    let mut code = TESS_DEEPSURF_CALL.bytes.to_vec();
    code[0..6].copy_from_slice(&[0xb9, 0x00, 0x00, 0x00, 0x00, 0x90]);
    code[6..12].copy_from_slice(&[0xba, 0x00, 0x00, 0x00, 0x00, 0x90]);
    code
}

/// One concrete replacement bound to a verified [`Site`].
#[cfg(windows)]
struct Change<'a> {
    site: &'a Site,
    code: Vec<u8>,
}

/// Writes `code` over an already-verified `site`.
///
/// # Safety
/// `site` has already passed byte comparison and `code.len() <= site.bytes.len()`,
/// and no thread is executing title code yet.
#[cfg(windows)]
unsafe fn write_checked(base: usize, site: &Site, code: &[u8]) -> Patched {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let at = base + site.at;
    let mut old = 0;
    // SAFETY: inside the image (verified); made writable only for the copy and
    // restored immediately, followed by an instruction-cache flush.
    unsafe {
        if VirtualProtect(at as *const _, code.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Patched::Failed("Windows would not make it writable");
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
        VirtualProtect(at as *const _, code.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len());
    }
    Patched::Done
}

/// Applies a group of dependent [`Change`]s transactionally: every site's
/// length and original bytes are verified before any site is written.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
#[cfg(windows)]
unsafe fn apply_set(base: usize, size: usize, changes: &[Change<'_>]) -> Patched {
    for change in changes {
        if change.code.len() > change.site.bytes.len() {
            return Patched::Failed("replacement longer than the bytes compared");
        }
        // SAFETY: the caller's promise.
        let found = unsafe { matches(base, size, change.site) };
        if found != Patched::Done {
            return found;
        }
    }
    for change in changes {
        // SAFETY: every site in `changes` passed the comparison above.
        let done = unsafe { write_checked(base, change.site, &change.code) };
        if done != Patched::Done {
            return done;
        }
    }
    Patched::Done
}

#[cfg(windows)]
fn record_status(env_name: &str, result: Patched) {
    let status = match result {
        Patched::Done => "Done",
        Patched::Differs => "Differs",
        Patched::Failed(_) => "Failed",
    };
    // SAFETY: called single-threaded at startup before title execution.
    unsafe {
        std::env::set_var(env_name, status);
    }
}

/// Logs and prints the outcome of one patch group, one line per site.
#[cfg(windows)]
fn report(changes: &[Change<'_>], done: Patched, value: &str) {
    for change in changes {
        let offset = format!("{:#x}", change.site.at);
        match done {
            Patched::Done => tracing::info!(site = %offset, what = change.site.what, value, "engine: patched"),
            Patched::Differs => tracing::warn!(site = %offset, what = change.site.what, "engine: not patched (bytes differ; another build?)"),
            Patched::Failed(why) => tracing::warn!(site = %offset, what = change.site.what, why, "engine: not patched"),
        }
        println!("engine         {} ({value}) at title+{offset}: {done:?}", change.site.what);
    }
}

/// Applies all asked RAGE 9 engine-level settings patches transactionally,
/// logging each result and publishing `VICTORY_ENGINE_STATUS_*`.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    if let Some(preset) = asked_low_shadows() {
        let changes = [Change {
            site: &SHADOW_RES,
            code: shadow_res_code(preset),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { apply_set(base, size, &changes) };
        record_status("VICTORY_ENGINE_STATUS_LOW_SHADOWS", done);
        report(&changes, done, preset.label());
    }

    if asked_low_volumetric() {
        let changes = [Change {
            site: &VOLUMETRIC_RES,
            code: low_volumetric_code(),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { apply_set(base, size, &changes) };
        record_status("VICTORY_ENGINE_STATUS_LOW_VOLUMETRIC", done);
        report(&changes, done, "128px / 7 mips");
    }

    if let Some(tier) = asked_volumetric_quality() {
        let changes = [
            Change {
                site: &VOL_RAYMARCH_CALL,
                code: replace_ecx_imm(&VOL_RAYMARCH_CALL, tier),
            },
            Change {
                site: &VOL_LIGHT_CALL,
                code: replace_ecx_imm(&VOL_LIGHT_CALL, tier),
            },
        ];
        // SAFETY: the caller's promise.
        let done = unsafe { apply_set(base, size, &changes) };
        record_status("VICTORY_ENGINE_STATUS_VOLUMETRIC_QUALITY", done);
        report(&changes, done, &format!("tier {tier}"));
    }

    if asked_disable_tree_tess() {
        let changes = [Change {
            site: &TREE_TESS_CALL,
            code: disable_tree_tess_code(),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { apply_set(base, size, &changes) };
        record_status("VICTORY_ENGINE_STATUS_TREE_TESS", done);
        report(&changes, done, "off");
    }

    if let Some(tier) = asked_tree_quality() {
        let changes = [
            Change {
                site: &TREE_QUAL_1_CALL,
                code: replace_ecx_imm(&TREE_QUAL_1_CALL, tier),
            },
            Change {
                site: &TREE_QUAL_2_CALL,
                code: replace_ecx_imm(&TREE_QUAL_2_CALL, tier),
            },
        ];
        // SAFETY: the caller's promise.
        let done = unsafe { apply_set(base, size, &changes) };
        record_status("VICTORY_ENGINE_STATUS_TREE_QUALITY", done);
        report(&changes, done, &format!("tier {tier}"));
    }

    if asked_disable_grass_shadows() {
        let changes = [Change {
            site: &SHADOW_GRASS_CALL,
            code: replace_ecx_imm(&SHADOW_GRASS_CALL, 0),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { apply_set(base, size, &changes) };
        record_status("VICTORY_ENGINE_STATUS_GRASS_SHADOWS", done);
        report(&changes, done, "low/off");
    }

    if asked_disable_shadow_extras() {
        let changes = [Change {
            site: &SHADOW_ALPHA_PARTICLE,
            code: disable_shadow_extras_code(),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { apply_set(base, size, &changes) };
        record_status("VICTORY_ENGINE_STATUS_SHADOW_EXTRAS", done);
        report(&changes, done, "off");
    }

    if asked_tess_low() {
        let changes = [Change {
            site: &TESS_DEEPSURF_CALL,
            code: tess_low_code(),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { apply_set(base, size, &changes) };
        record_status("VICTORY_ENGINE_STATUS_TESS_LOW", done);
        report(&changes, done, "low");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rip_target(site: &Site, disp_end: usize) -> usize {
        let disp = i32::from_le_bytes(site.bytes[disp_end - 4..disp_end].try_into().unwrap());
        ((site.at + disp_end) as i64 + i64::from(disp)) as usize
    }

    #[test]
    fn parse_shadow_presets() {
        assert_eq!(ShadowPreset::parse("0"), None);
        assert_eq!(ShadowPreset::parse("off"), None);
        assert_eq!(ShadowPreset::parse("1"), Some(ShadowPreset::Low1280));
        assert_eq!(ShadowPreset::parse("1280"), Some(ShadowPreset::Low1280));
        assert_eq!(ShadowPreset::parse("2"), Some(ShadowPreset::UltraLow1024));
        assert_eq!(ShadowPreset::parse("1024"), Some(ShadowPreset::UltraLow1024));
        assert_eq!(ShadowPreset::parse("1536"), Some(ShadowPreset::Med1536));
        assert_eq!(ShadowPreset::parse("2048"), Some(ShadowPreset::High2048));
        assert_eq!(ShadowPreset::parse("bogus"), None);
    }

    #[test]
    fn shadow_site_geometry_and_replacements() {
        assert_eq!(SHADOW_RES.bytes.len(), 35);
        // `ja +0x0d` at 15..17 lands at byte 30 (`mov rdi, [rsp+60h]`).
        assert_eq!(SHADOW_RES.bytes[15], 0x77);
        assert_eq!(17 + usize::from(SHADOW_RES.bytes[16]), 30);
        // `lea r10, [rip+disp]` at 19..26 points to SHADOW_TABLE_RVA.
        assert_eq!(&SHADOW_RES.bytes[19..22], &[0x4c, 0x8d, 0x15]);
        assert_eq!(rip_target(&SHADOW_RES, 26), SHADOW_TABLE_RVA);
        assert_eq!(&SHADOW_RES.bytes[30..35], &[0x48, 0x8b, 0x7c, 0x24, 0x60]);

        let low = shadow_res_code(ShadowPreset::Low1280);
        assert_eq!(low.len(), SHADOW_RES.bytes.len());
        assert_eq!(&low[..12], &SHADOW_RES.bytes[..12]);
        assert_eq!(&low[12..19], &[0xba, 0x01, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        assert_eq!(&low[19..], &SHADOW_RES.bytes[19..]);

        let ultra = shadow_res_code(ShadowPreset::UltraLow1024);
        assert_eq!(ultra.len(), SHADOW_RES.bytes.len());
        assert_eq!(ultra[17], 0xeb);
        assert_eq!(19 + usize::from(ultra[18]), 30, "short jmp lands on mov rdi, [rsp+60h]");
        assert_eq!(&ultra[19..], &SHADOW_RES.bytes[19..]);
    }

    #[test]
    fn volumetric_site_geometry_and_replacement() {
        assert_eq!(VOLUMETRIC_RES.bytes.len(), 46);
        // `mov byte [rip+disp], 1` ends at byte 16, disp is 11..15, next rip is 16.
        let dirty_disp = i32::from_le_bytes(VOLUMETRIC_RES.bytes[11..15].try_into().unwrap());
        assert_eq!((VOLUMETRIC_RES.at + 16) as i64 + i64::from(dirty_disp), VOLUMETRIC_DIRTY_RVA as i64);
        assert_eq!(&VOLUMETRIC_RES.bytes[16..19], &[0x0f, 0x9f, 0xc0]);
        assert_eq!(rip_target(&VOLUMETRIC_RES, 30), VOLUMETRIC_TIER_RVA);
        assert_eq!(rip_target(&VOLUMETRIC_RES, 39), VOLUMETRIC_RES_RVA);
        assert_eq!(rip_target(&VOLUMETRIC_RES, 45), VOLUMETRIC_MIPS_RVA);
        assert_eq!(VOLUMETRIC_RES.bytes[45], 0xc3);

        let patched = low_volumetric_code();
        assert_eq!(patched.len(), VOLUMETRIC_RES.bytes.len());
        assert_eq!(&patched[..16], &VOLUMETRIC_RES.bytes[..16]);
        assert_eq!(&patched[16..19], &[0x90, 0x90, 0x90]);
        assert_eq!(&patched[19..], &VOLUMETRIC_RES.bytes[19..]);
    }

    /// Optional golden check against a real title PE when `VICTORY_TITLE_EXE`
    /// is set in the environment: confirms the sites match byte-for-byte.
    #[test]
    fn golden_title_exe_bytes_if_present() {
        let Ok(path) = std::env::var("VICTORY_TITLE_EXE") else {
            return;
        };
        let pe = std::fs::read(&path).expect("read VICTORY_TITLE_EXE");
        let pe_off = u32::from_le_bytes(pe[0x3c..0x40].try_into().unwrap()) as usize;
        let num_sec = u16::from_le_bytes(pe[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(pe[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
        let sec_base = pe_off + 24 + opt_size;
        let rva_to_off = |rva: usize| -> usize {
            for i in 0..num_sec {
                let s = sec_base + i * 40;
                let vs = u32::from_le_bytes(pe[s + 8..s + 12].try_into().unwrap()) as usize;
                let va = u32::from_le_bytes(pe[s + 12..s + 16].try_into().unwrap()) as usize;
                let raw = u32::from_le_bytes(pe[s + 20..s + 24].try_into().unwrap()) as usize;
                if rva >= va && rva < va + vs {
                    return raw + (rva - va);
                }
            }
            panic!("RVA {rva:#x} not found in PE sections");
        };

        for site in [
            &SHADOW_RES,
            &VOLUMETRIC_RES,
            &VOL_RAYMARCH_CALL,
            &VOL_LIGHT_CALL,
            &TREE_TESS_CALL,
            &SHADOW_GRASS_CALL,
            &TREE_QUAL_1_CALL,
            &TREE_QUAL_2_CALL,
            &SHADOW_ALPHA_PARTICLE,
            &TESS_DEEPSURF_CALL,
        ] {
            let off = rva_to_off(site.at);
            assert_eq!(
                &pe[off..off + site.bytes.len()],
                site.bytes,
                "site {} at {:#x} mismatched real PE",
                site.what,
                site.at
            );
        }
        let tbl_off = rva_to_off(SHADOW_TABLE_RVA);
        let tiers: [u32; 4] = [
            u32::from_le_bytes(pe[tbl_off..tbl_off + 4].try_into().unwrap()),
            u32::from_le_bytes(pe[tbl_off + 4..tbl_off + 8].try_into().unwrap()),
            u32::from_le_bytes(pe[tbl_off + 8..tbl_off + 12].try_into().unwrap()),
            u32::from_le_bytes(pe[tbl_off + 12..tbl_off + 16].try_into().unwrap()),
        ];
        assert_eq!(tiers, [1536, 1280, 2048, 4096]);
    }
}
