//! VORTEX readiness, environment and launch planning.
//!
//! Swift keeps the UI and process lifecycle. This module owns the runtime selection, prerequisite
//! checks, cache placement/migration, performance switches, pipeline-ahead gate and the exact
//! child environment handed to `tools/macos/victory.sh`.

use crate::cache::{self, resolve_symlinks_path, standardize_path, CacheIdentityError, CacheState};
use crate::evidence;
use crate::manifest::{self, ManifestMetadata, ManifestVerifyRequest};
use crate::prebuild;
use crate::report;
use crate::runtime::{self, RuntimeStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};

const SUPPORTED_PROFILES: [&str; 7] = [
    "16gb",
    "24gb",
    "m1max",
    "m5pro",
    "m5air-16gb",
    "fps30",
    "zerocopy",
];
const EMPTY_ACCOUNT_PICKER_TITLE_ID: &str = "XBXF944C";
const PIPELINE_AHEAD_QUEUE_LIMIT: usize = 2_048;
const PIPELINE_AHEAD_PAUSE_FILE: &str = "pipeline-ahead.pause";
const LOW_DETAIL_DRAWS: &str = "CascadeShadows,HairStrand,VisHair";
const GPU_BUDGET_FLOOR: i64 = 2_560;
const GPU_BUDGET_CEILING: i64 = 49_152;

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or_else(|| Path::new(""))
}

fn ancestor(path: &Path, count: usize) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..count {
        current = parent(&current).to_path_buf();
    }
    current
}

fn home_directory(request_home: Option<&str>) -> PathBuf {
    request_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())))
}

fn user_checkout(external_checkout: Option<&str>) -> PathBuf {
    if let Some(explicit) = external_checkout.filter(|value| !value.is_empty()) {
        return PathBuf::from(explicit);
    }
    default_user_checkout()
}

fn has_runtime_script(root: &Path) -> bool {
    is_executable(&root.join("tools/macos/victory.sh"))
}

fn has_built_runtime(root: &Path) -> bool {
    is_executable(&root.join("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
}

fn is_runnable_checkout(root: &Path) -> bool {
    has_runtime_script(root) && has_built_runtime(root)
}

/// Resolution order for tests and callers: explicit checkout, a runnable bundled
/// `elvora-launcher/rust/victory` tree, runnable home checkouts, then the bundled script-only
/// tree for readiness, then script-only home checkouts. The source-only tree must not shadow a
/// configured checkout that can actually pass Play.
fn resolve_checkout(external_checkout: Option<&str>, bundled: Option<&Path>, home: &Path) -> PathBuf {
    if let Some(explicit) = external_checkout.filter(|value| !value.is_empty()) {
        return PathBuf::from(explicit);
    }
    let fork = home.join("Documents/victory-4gb");
    let legacy = home.join("Documents/VIctory-macOS");
    if let Some(bundled) = bundled.filter(|root| is_runnable_checkout(root)) {
        return bundled.to_path_buf();
    }
    if is_runnable_checkout(&fork) {
        return fork;
    }
    if is_runnable_checkout(&legacy) {
        return legacy;
    }
    if let Some(bundled) = bundled.filter(|root| has_runtime_script(root)) {
        return bundled.to_path_buf();
    }
    if has_runtime_script(&fork) {
        return fork;
    }
    legacy
}

/// Finds a bundled VIctory runtime checkout by walking ancestors of `start` (bounded).
fn checkout_near(start: &Path, depth: usize) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    for _ in 0..depth {
        for relative in [
            "elvora-launcher/rust/victory",
            "Resources/victory",
            "victory",
            "Resources/victory-4gb",
            "victory-4gb",
        ] {
            let candidate = current.join(relative);
            if has_runtime_script(&candidate) {
                return Some(candidate);
            }
        }
        let parent = current.parent()?;
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    None
}

/// The `elvora-launcher/rust/victory` tree in this repository, app resources, executable
/// ancestors or the current directory. Compile-time manifest ancestors cover development builds.
fn bundled_victory_checkout() -> Option<PathBuf> {
    let mut starts = Vec::new();
    if let Ok(executable) = std::env::current_exe() {
        if let Some(folder) = executable.parent() {
            starts.push(folder.to_path_buf());
        }
    }
    if let Ok(working) = std::env::current_dir() {
        starts.push(working);
    }
    starts.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    for start in starts {
        if let Some(found) = checkout_near(&start, 6) {
            return Some(found);
        }
    }
    None
}

/// The bundled VIctory runtime build when its runtime script and `victory.exe` exist, else a
/// runnable home checkout; script-only candidates are kept for readiness only when no built
/// checkout exists. `external_checkout` / `VICTORY_ROOT` wins over all.
fn default_user_checkout() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()));
    resolve_checkout(None, bundled_victory_checkout().as_deref(), &home)
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())).join(rest);
    }
    PathBuf::from(raw)
}

fn swift_whitespace(character: char) -> bool {
    character.is_whitespace()
        && !matches!(
            character,
            '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        )
}

fn trim_swift_whitespace(value: &str) -> &str {
    value.trim_matches(swift_whitespace)
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_readable_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => fs::File::open(path).is_ok(),
        _ => false,
    }
}

#[cfg(target_os = "macos")]
fn physical_memory_bytes() -> u64 {
    let mut value: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let name = CString::new("hw.memsize").unwrap();
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut u64).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result == 0 && value > 0 {
        value
    } else {
        8 << 30
    }
}

#[cfg(not(target_os = "macos"))]
fn physical_memory_bytes() -> u64 {
    8 << 30
}

pub fn selects_only_player(title_id: Option<&str>) -> bool {
    title_id
        .map(|value| value.to_uppercase() == EMPTY_ACCOUNT_PICKER_TITLE_ID)
        .unwrap_or(false)
}

pub fn default_performance_mode(title_id: Option<&str>, memory: u64) -> &'static str {
    if selects_only_player(title_id) && memory <= (8_u64 << 30) {
        "optimised"
    } else {
        "checkout"
    }
}

pub fn memory_warning(title_id: Option<&str>, memory: u64) -> Option<String> {
    if !selects_only_player(title_id) || memory > (8_u64 << 30) {
        return None;
    }
    let gb = (memory / (1 << 30)).max(1);
    Some(format!(
        "This Mac has {gb} GB of memory. GTA VI's runtime is documented for 16 GB or more, so it may stop after a black screen."
    ))
}

fn metal_framework(wine: &Path) -> PathBuf {
    let wine_root = ancestor(wine, 2);
    wine_root.join("lib/external/D3DMetal.framework")
}

fn parse_plist_version(data: &[u8], plist_path: &Path) -> Option<String> {
    if let Ok(text) = std::str::from_utf8(data) {
        let key = "<key>CFBundleShortVersionString</key>";
        if let Some(position) = text.find(key) {
            let rest = &text[position + key.len()..];
            if let Some(start) = rest.find("<string>") {
                let value_start = start + "<string>".len();
                if let Some(end) = rest[value_start..].find("</string>") {
                    let value = rest[value_start..value_start + end].trim();
                    if !value.is_empty() {
                        return Some(value.to_owned());
                    }
                }
            }
        }
    }
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(plist_path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value: Value = serde_json::from_slice(&output.stdout).ok()?;
    value
        .get("CFBundleShortVersionString")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn d3d_metal_version(framework: &Path) -> Option<String> {
    let candidates = [
        framework.join("Versions/A/Resources/Info.plist"),
        framework.join("Contents/Info.plist"),
        framework.join("Resources/Info.plist"),
    ];
    let binary = framework.join("Versions/A/D3DMetal");
    let top = framework.join("D3DMetal");
    for plist in candidates {
        let Ok(data) = fs::read(&plist) else {
            continue;
        };
        let Some(version) = parse_plist_version(&data, &plist) else {
            continue;
        };
        if is_executable(&binary) || is_executable(&top) {
            return Some(version);
        }
    }
    None
}

fn supports_d3d_metal(version: &str) -> bool {
    let lower = version.to_lowercase();
    let before_b = lower.split('b').next().unwrap_or("");
    let numbers: Vec<i64> = before_b
        .split('.')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect();
    let Some(&major) = numbers.first() else {
        return false;
    };
    if major != 4 {
        return major > 4;
    }
    let minor = numbers.get(1).copied().unwrap_or(0);
    if minor > 0 {
        return true;
    }
    let Some(b_index) = lower.find('b') else {
        return true;
    };
    let digits: String = lower[b_index + 1..]
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    digits.parse::<i64>().unwrap_or(0) >= 3
}

fn supports_metal_host(wine: &Path) -> bool {
    let dlls = ancestor(wine, 2).join("lib/wine/x86_64-windows");
    ["winemetal.dll", "victorymsc.dll"]
        .iter()
        .all(|name| dlls.join(name).exists())
}

fn resolved_host(wine: &Path, environment: &HashMap<String, String>) -> Option<String> {
    let requested = environment
        .get("VICTORY_HOST")
        .map(|value| trim_swift_whitespace(value).to_owned())
        .unwrap_or_default();
    if !requested.is_empty() {
        return if requested == "metal" || requested == "d3d12" {
            Some(requested)
        } else {
            None
        };
    }
    Some(if supports_metal_host(wine) {
        "metal".to_owned()
    } else {
        "d3d12".to_owned()
    })
}

fn windows_path(url: &Path) -> String {
    format!("Z:{}", path_text(&standardize_path(url)).replace('/', "\\"))
}

fn augmented_path(current: Option<&str>, home: &Path) -> String {
    let common = [
        format!("{}/.cargo/bin", path_text(home)),
        "/opt/homebrew/opt/rustup/bin".to_owned(),
        "/opt/homebrew/bin".to_owned(),
        "/usr/local/bin".to_owned(),
    ];
    let mut parts: Vec<String> = current
        .unwrap_or("")
        .split(':')
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect();
    for entry in common {
        if !parts.contains(&entry) {
            parts.insert(0, entry);
        }
    }
    parts.join(":")
}

pub(crate) fn scale_text(value: f64) -> String {
    let rounded = (value * 1_000.0).round() / 1_000.0;
    if rounded == rounded.round() {
        format!("{}.0", rounded as i64)
    } else {
        let text = format!("{rounded:.3}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        text.to_owned()
    }
}

// MARK: - Cache and environment helpers

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tuning {
    #[serde(default, rename = "textureHeapMB")]
    pub texture_heap_mb: Option<i64>,
    #[serde(default)]
    pub texture_heap_spare: Option<i64>,
    #[serde(default)]
    pub idle_release_seconds: Option<i64>,
    #[serde(default, rename = "shaderArena420MiB")]
    pub shader_arena420_mib: bool,
    #[serde(default)]
    pub written_cache: bool,
    #[serde(default)]
    pub pipeline_ahead: bool,
    #[serde(default)]
    pub render_scale: Option<f64>,
    #[serde(default)]
    pub low_detail: bool,
    #[serde(default)]
    pub ram_low: Option<f64>,
    #[serde(default)]
    pub ram_free: Option<f64>,
    /// `VICTORY_SWAP_OUT=1`: cold CPU memory of the game process goes to the Mac's swap file while
    /// RAM is low, so the card's resources keep the physical memory (the 8 GB Mac ladder).
    #[serde(default)]
    pub swap_out: bool,
    #[serde(default)]
    pub lever: Option<String>,
}

impl Tuning {
    pub fn environment(&self) -> HashMap<String, String> {
        let mut values = HashMap::new();
        if let Some(value) = self.texture_heap_mb {
            values.insert("VICTORY_TEXTURE_HEAP_MB".to_owned(), value.to_string());
        }
        if let Some(value) = self.texture_heap_spare {
            values.insert("VICTORY_TEXTURE_HEAP_SPARE".to_owned(), value.to_string());
        }
        if let Some(value) = self.idle_release_seconds {
            values.insert("VICTORY_IDLE_RELEASE_S".to_owned(), value.to_string());
        }
        if self.shader_arena420_mib {
            values.insert("VICTORY_SHADER_ARENA_420MIB".to_owned(), "1".to_owned());
        }
        if self.written_cache {
            values.insert("VICTORY_WRITTEN_CACHE".to_owned(), "1".to_owned());
        }
        if self.pipeline_ahead {
            values.insert("VICTORY_PIPELINE_AHEAD".to_owned(), "1".to_owned());
        }
        if self.low_detail {
            values.insert("VICTORY_LEAVE_OUT".to_owned(), LOW_DETAIL_DRAWS.to_owned());
            values.insert("VICTORY_RENDER_SCALE".to_owned(), "0.5".to_owned());
            values.insert("VICTORY_UPSCALER".to_owned(), "6".to_owned());
        } else if let Some(scale) = self.render_scale {
            values.insert("VICTORY_RENDER_SCALE".to_owned(), scale_text(scale));
        }
        if let Some(value) = self.ram_low {
            values.insert("VICTORY_RAM_LOW".to_owned(), scale_text(value));
        }
        if let Some(value) = self.ram_free {
            values.insert("VICTORY_RAM_FREE".to_owned(), scale_text(value));
        }
        if self.swap_out {
            values.insert("VICTORY_SWAP_OUT".to_owned(), "1".to_owned());
        }
        values
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TuningStateRequest {
    #[serde(default, rename = "gpuBudgetMB")]
    pub gpu_budget_mb: Option<i64>,
    #[serde(default)]
    pub render_scale: Option<f64>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub low_detail: bool,
    #[serde(default)]
    pub ceiling_probe: bool,
    #[serde(default)]
    pub pipeline_ahead_enabled: bool,
    #[serde(default)]
    pub selected_lever: Option<String>,
    #[serde(default)]
    pub ram_low: Option<f64>,
    #[serde(default)]
    pub ram_free: Option<f64>,
    #[serde(default)]
    pub warmup_frames: Option<i64>,
}

pub fn automatic_tuning(
    memory_gb: i64,
    state: &TuningStateRequest,
    low_detail: bool,
    lever: Option<&str>,
) -> Tuning {
    let selected = lever
        .map(str::to_owned)
        .or_else(|| state.selected_lever.clone());
    if let Some(selected) = selected {
        let mut tuning = Tuning {
            render_scale: state.render_scale,
            low_detail,
            ram_low: state.ram_low,
            ram_free: state.ram_free,
            lever: Some(selected.clone()),
            ..Tuning::default()
        };
        match selected.as_str() {
            "written-cache" => tuning.written_cache = true,
            "idle-release" => tuning.idle_release_seconds = Some(30),
            "pipeline-ahead" => tuning.pipeline_ahead = true,
            _ => {}
        }
        return tuning;
    }
    if memory_gb > 8 {
        return Tuning {
            pipeline_ahead: state.pipeline_ahead_enabled,
            render_scale: state.render_scale,
            low_detail,
            ram_low: state.ram_low,
            ram_free: state.ram_free,
            ..Tuning::default()
        };
    }
    Tuning {
        texture_heap_mb: Some(16),
        texture_heap_spare: Some(0),
        idle_release_seconds: Some(30),
        shader_arena420_mib: true,
        written_cache: true,
        pipeline_ahead: state.pipeline_ahead_enabled,
        render_scale: state.render_scale,
        low_detail,
        ram_low: state.ram_low,
        ram_free: state.ram_free,
        swap_out: true,
        lever: None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Performance {
    #[serde(rename = "memoryGB")]
    pub memory_gb: i64,
    pub profile: String,
    pub console: String,
    pub host: String,
    #[serde(rename = "gpuBudgetMB")]
    pub gpu_budget_mb: i64,
    pub memory_saver: bool,
    pub mode: String,
    pub ceiling_probe: bool,
    pub tuning: Tuning,
}

impl Performance {
    fn with_pipeline_ahead(&self, enabled: bool) -> Self {
        let mut copy = self.clone();
        copy.tuning.pipeline_ahead = enabled;
        copy
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineAheadDecision {
    pub status: String,
    pub reason: String,
    pub queue_limit: usize,
    pub pause_file: Option<String>,
    pub environment: HashMap<String, String>,
}

impl PipelineAheadDecision {
    fn new(status: &str, reason: &str) -> Self {
        Self {
            status: status.to_owned(),
            reason: reason.to_owned(),
            queue_limit: PIPELINE_AHEAD_QUEUE_LIMIT,
            pause_file: None,
            environment: HashMap::new(),
        }
    }
    fn not_requested() -> Self {
        Self::new("notRequested", "the launch did not ask for it")
    }
    fn not_applicable(reason: &str) -> Self {
        Self::new("notApplicable", reason)
    }
    fn disabled(reason: &str) -> Self {
        Self::new("disabled", reason)
    }
    pub fn enabled(&self) -> bool {
        self.status == "enabled"
    }
}

#[derive(Debug, Clone)]
struct ManifestInfo {
    version: i64,
    mode: String,
    truncated: bool,
    fingerprint: String,
}

#[derive(Debug, Clone, Default)]
struct WarmInfo {
    manifest_fingerprint: String,
    runtime_fingerprint: Option<String>,
    completed: bool,
    succeeded: bool,
    bad: i64,
    current_fingerprint_bad: i64,
    ledger_verified: Option<bool>,
    host_library_bytes_after: Option<i64>,
}

fn warm_is_complete(warm: &WarmInfo, manifest: &ManifestInfo) -> bool {
    warm.manifest_fingerprint == manifest.fingerprint
        && warm.completed
        && warm.succeeded
        && warm.bad == 0
        && warm.current_fingerprint_bad == 0
        && warm.ledger_verified != Some(false)
        && warm
            .runtime_fingerprint
            .as_deref()
            .map(|value| !value.is_empty())
            .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
fn decide_pipeline_ahead(
    requested: bool,
    cache_applied: bool,
    manifest: Option<&ManifestInfo>,
    warm: Option<&WarmInfo>,
    report: &report::CacheReport,
    mode: &str,
    cache_url: Option<&Path>,
    library_mapped: Option<bool>,
) -> PipelineAheadDecision {
    if !requested {
        return PipelineAheadDecision::not_requested();
    }
    if !cache_applied {
        return PipelineAheadDecision::disabled("the identity cache is not active");
    }
    let Some(manifest) = manifest else {
        return PipelineAheadDecision::disabled("no recorded manifest exists for this identity");
    };
    if manifest.version != 1 {
        return PipelineAheadDecision::disabled("the recorded manifest schema is not supported");
    }
    if manifest.truncated {
        return PipelineAheadDecision::disabled("the recorded manifest is incomplete");
    }
    if manifest.mode != mode {
        return PipelineAheadDecision::disabled(&format!(
            "the manifest is for {}, not {mode}",
            manifest.mode
        ));
    }
    let Some(warm) = warm else {
        return PipelineAheadDecision::disabled("no warm result exists for this manifest");
    };
    if !warm_is_complete(warm, manifest) {
        return PipelineAheadDecision::disabled("the manifest is not completely warmed");
    }
    if report.prebuild_partial {
        return PipelineAheadDecision::disabled("the host pipeline prebuild is partial");
    }
    if !report.prebuilt {
        return PipelineAheadDecision::disabled("the host pipeline prebuild is missing");
    }
    if report.library_bytes <= 0 {
        return PipelineAheadDecision::disabled("the host pipeline library is empty");
    }
    let mapped = library_mapped.or(report.library_mapped);
    if mapped == Some(false) {
        return PipelineAheadDecision::disabled("the runtime refused the host pipeline library");
    }
    if let Some(after) = warm.host_library_bytes_after {
        if after > report.library_bytes {
            return PipelineAheadDecision::disabled(
                "the host pipeline library is older than the warm result",
            );
        }
    }
    let Some(cache_url) = cache_url else {
        return PipelineAheadDecision::disabled("the identity cache path is unavailable");
    };
    let pipelines = cache_url.join("pipelines");
    let prebuilt_index = pipelines.join("prebuilt-pipelines.txt");
    if !evidence::read_prebuild_index(&prebuilt_index, Some(&[])).verified {
        return PipelineAheadDecision::disabled("the host pipeline prebuild has no verified keys");
    }
    let host_library = pipelines.join("host-pipelines.bin");
    if !prebuild::verify_library(&host_library) {
        return PipelineAheadDecision::disabled("the host pipeline library failed its seal check");
    }
    let pause = standardize_path(cache_url).join(PIPELINE_AHEAD_PAUSE_FILE);
    let environment = HashMap::from([
        ("VICTORY_PIPELINE_AHEAD".to_owned(), "1".to_owned()),
        (
            "VICTORY_PIPELINE_AHEAD_MAX".to_owned(),
            PIPELINE_AHEAD_QUEUE_LIMIT.to_string(),
        ),
        (
            "VICTORY_PIPELINE_AHEAD_PAUSE_FILE".to_owned(),
            windows_path(&pause),
        ),
    ]);
    PipelineAheadDecision {
        status: "enabled".to_owned(),
        reason: "warm manifest and host pipeline library verified".to_owned(),
        queue_limit: PIPELINE_AHEAD_QUEUE_LIMIT,
        pause_file: Some(path_text(&pause)),
        environment,
    }
}

fn manifest_info_from_value(value: &Value) -> Option<ManifestInfo> {
    Some(ManifestInfo {
        version: value.get("version").and_then(Value::as_i64).unwrap_or(1),
        mode: value.get("mode").and_then(Value::as_str)?.to_owned(),
        truncated: value
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        fingerprint: value.get("fingerprint").and_then(Value::as_str)?.to_owned(),
    })
}

fn warm_info_from_value(value: &Value) -> Option<WarmInfo> {
    Some(WarmInfo {
        manifest_fingerprint: value
            .get("manifestFingerprint")
            .and_then(Value::as_str)?
            .to_owned(),
        runtime_fingerprint: value
            .get("runtimeFingerprint")
            .and_then(Value::as_str)
            .map(str::to_owned),
        completed: value
            .get("completed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        succeeded: value
            .get("succeeded")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        bad: value.get("bad").and_then(Value::as_i64).unwrap_or(0),
        current_fingerprint_bad: value
            .get("currentFingerprintBad")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        ledger_verified: value.get("ledgerVerified").and_then(Value::as_bool),
        host_library_bytes_after: value.get("hostLibraryBytesAfter").and_then(Value::as_i64),
    })
}

fn load_manifest_info(
    store_root: &Path,
    title_id: &str,
    identity: &str,
    mode: &str,
) -> Option<ManifestInfo> {
    let safe_identity = cache::safe_component(identity);
    let path = store_root
        .join(cache::safe_component(title_id))
        .join(&safe_identity)
        .join(format!(
            "manifest-{}-{}.json",
            safe_identity,
            cache::safe_component(mode)
        ));
    let metadata = fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > (8 << 20) {
        return None;
    }
    let data = fs::read(&path).ok()?;
    let value: Value = serde_json::from_slice(&data).ok()?;
    let version = value.get("version").and_then(Value::as_i64).unwrap_or(1);
    if version != 1 {
        return None;
    }
    let title = value.get("titleID").and_then(Value::as_str)?.to_owned();
    let build = value.get("build").and_then(Value::as_str)?.to_owned();
    let manifest_identity = value.get("identity").and_then(Value::as_str)?.to_owned();
    let manifest_mode = value.get("mode").and_then(Value::as_str)?.to_owned();
    let source_run_token = value
        .get("sourceRunToken")
        .and_then(Value::as_str)?
        .to_owned();
    let recorded_at = value.get("recordedAt").and_then(Value::as_f64)?;
    let keys: Vec<String> = value
        .get("keys")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if keys.len() != value.get("keys")?.as_array()?.len() {
        return None;
    }
    let truncated = value
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let fingerprint = value.get("fingerprint").and_then(Value::as_str)?.to_owned();
    let recorded_at_millis = (recorded_at * 1_000.0).round() as i64;
    let verified = manifest::verify(&ManifestVerifyRequest {
        metadata: ManifestMetadata {
            title_id: title,
            build,
            identity: manifest_identity,
            mode: manifest_mode.clone(),
            source_run_token,
            recorded_at_millis,
        },
        keys,
        truncated,
        fingerprint: fingerprint.clone(),
    });
    if !verified.keys_valid || !verified.fingerprint_valid {
        return None;
    }
    Some(ManifestInfo {
        version,
        mode: manifest_mode,
        truncated,
        fingerprint,
    })
}

fn load_warm_info(folder: &Path, manifest: &ManifestInfo) -> Option<WarmInfo> {
    let path = folder.join("vx-warm.json");
    let metadata = fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > (16 << 20) {
        return None;
    }
    let data = fs::read(&path).ok()?;
    let value: Value = serde_json::from_slice(&data).ok()?;
    let version = value.get("version").and_then(Value::as_i64).unwrap_or(1);
    if version > 1 {
        return None;
    }
    let result = value.get("results")?.get(&manifest.fingerprint)?;
    warm_info_from_value(result)
}

#[derive(Debug, Clone)]
pub struct EnvironmentError {
    pub raw_path: String,
}

pub fn validate_environment(
    cache_windows_path: &str,
    cache_url: &Path,
    environment: &HashMap<String, String>,
) -> Result<(), EnvironmentError> {
    let Some(raw) = environment
        .get("VICTORY_DATA_DIR")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    else {
        return Ok(());
    };
    let windows = raw.replace('\\', "/").to_lowercase();
    let cache_windows = cache_windows_path.replace('\\', "/").to_lowercase();
    if windows == cache_windows || windows.starts_with(&format!("{cache_windows}/")) {
        return Err(EnvironmentError { raw_path: raw });
    }
    let data = raw.strip_prefix("Z:").unwrap_or(&raw);
    let data_path = path_text(&resolve_symlinks_path(Path::new(data)));
    let cache_path = path_text(&resolve_symlinks_path(cache_url));
    if data_path == cache_path || data_path.starts_with(&format!("{cache_path}/")) {
        return Err(EnvironmentError { raw_path: raw });
    }
    Ok(())
}

pub fn wide_list_count(cache_dir: &Path) -> usize {
    let wide = cache_dir.join("wide");
    let Ok(entries) = fs::read_dir(&wide) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && name.ends_with(".txt")
        })
        .count()
}

pub fn migrate_wide_lists(prefix: &Path, cache_dir: &Path) -> usize {
    let users = prefix.join("drive_c/users");
    let Ok(accounts) = fs::read_dir(&users) else {
        return 0;
    };
    let mut copied = 0;
    for account in accounts.flatten() {
        let name = account.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let source = account.path().join("AppData/Local/victory/cache/wide");
        let Ok(files) = fs::read_dir(&source) else {
            continue;
        };
        for file in files.flatten() {
            let file_name = file.file_name();
            let file_name_text = file_name.to_string_lossy();
            if file_name_text.starts_with('.') || !file_name_text.ends_with(".txt") {
                continue;
            }
            let file_path = file.path();
            let Ok(metadata) = fs::metadata(&file_path) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let destination = cache_dir.join("wide").join(&file_name);
            if destination.exists() {
                continue;
            }
            let Some(destination_parent) = destination.parent() else {
                continue;
            };
            if fs::create_dir_all(destination_parent).is_err() {
                continue;
            }
            if fs::copy(&file_path, &destination).is_ok() {
                copied += 1;
            }
        }
    }
    copied
}

fn split_newlines_swift(text: &str) -> Vec<&str> {
    text.split(|character: char| {
        matches!(
            character,
            '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        )
    })
    .filter(|line| !line.is_empty())
    .collect()
}

pub fn migrate_pipeline_history(prefix: &Path, cache_dir: &Path) -> usize {
    let users = prefix.join("drive_c/users");
    let Ok(accounts) = fs::read_dir(&users) else {
        return 0;
    };
    let mut sources: Vec<(PathBuf, i64)> = Vec::new();
    for account in accounts.flatten() {
        let name = account.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let source = account
            .path()
            .join("AppData/Local/victory/cache/pipelines/early-pipelines.txt");
        if let Ok(metadata) = fs::metadata(&source) {
            if source.exists() {
                sources.push((source, metadata.len() as i64));
            }
        }
    }
    let mut selected: Option<(PathBuf, i64)> = None;
    for candidate in sources {
        if selected
            .as_ref()
            .map(|current| current.1 < candidate.1)
            .unwrap_or(true)
        {
            selected = Some(candidate);
        }
    }
    let Some((source, _)) = selected else {
        return 0;
    };
    let Ok(source_text) = fs::read_to_string(&source) else {
        return 0;
    };
    let destination = cache_dir.join("pipelines/early-pipelines.txt");
    let existing = fs::read_to_string(&destination).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut merged: Vec<String> = Vec::new();
    let combined = format!("{existing}\n{source_text}");
    for line in split_newlines_swift(&combined) {
        let key = line.trim().to_lowercase();
        if key.chars().count() == 32
            && key.chars().all(|character| character.is_ascii_hexdigit())
            && seen.insert(key.clone())
        {
            merged.push(key);
        }
    }
    let current: Vec<String> = split_newlines_swift(&existing)
        .into_iter()
        .map(|line| line.trim().to_lowercase())
        .filter(|line| !line.is_empty())
        .collect();
    if merged.len() <= current.len() || merged.is_empty() {
        return 0;
    }
    let Some(parent) = destination.parent() else {
        return 0;
    };
    if fs::create_dir_all(parent).is_err() {
        return 0;
    }
    let body = format!("{}\n", merged.join("\n"));
    let temporary = parent.join(format!(
        ".early-pipelines-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    if fs::write(&temporary, body.as_bytes()).is_err() {
        let _ = fs::remove_file(&temporary);
        return 0;
    }
    if fs::rename(&temporary, &destination).is_err() {
        let _ = fs::remove_file(&temporary);
        return 0;
    }
    merged.len() - current.len()
}

fn fault_tracking_enabled(profile: &Path, environment: &HashMap<String, String>) -> bool {
    if let Some(raw) = environment.get("VICTORY_FAULT_TRACKING") {
        return trim_swift_whitespace(raw) == "1";
    }
    let Ok(text) = fs::read_to_string(profile) else {
        return false;
    };
    for line in text.split('\n') {
        let value = line.trim();
        if let Some(rest) = value.strip_prefix("VICTORY_FAULT_TRACKING=") {
            return rest == "1";
        }
    }
    false
}

// MARK: - Storage and readiness

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageReport {
    pub same_volume: bool,
    pub dump_local: bool,
    pub cache_local: bool,
    #[serde(rename = "freeGB")]
    pub free_gb: i64,
    pub free_known: bool,
    #[serde(default)]
    pub dump_volume: Option<String>,
    #[serde(default)]
    pub cache_volume: Option<String>,
}

impl StorageReport {
    pub fn is_ready(&self) -> bool {
        self.dump_local && self.cache_local
    }

    pub fn issues(&self) -> Vec<&'static str> {
        let mut values = Vec::new();
        if !self.dump_local {
            values.push("the game dump is on a network volume");
        }
        if !self.cache_local {
            values.push("the runtime cache is on a network volume");
        }
        values
    }

    pub fn summary(&self) -> String {
        let mut text = format!(
            "Game on {}",
            self.dump_volume.as_deref().unwrap_or("an unknown volume")
        );
        if !self.same_volume {
            text.push_str(&format!(
                ", cache on {}",
                self.cache_volume.as_deref().unwrap_or("another volume")
            ));
        }
        if self.free_known {
            text.push_str(&format!(" · {} GB free", self.free_gb));
        } else {
            text.push_str(" · free space unavailable");
        }
        let issues = self.issues();
        if !issues.is_empty() {
            text.push_str(" · ");
            text.push_str(&issues.join("; "));
        }
        if self.same_volume && self.free_known && self.free_gb < 10 {
            text.push_str(" · little free space for shader caches");
        }
        text
    }
}

#[derive(Debug, Clone, Default)]
struct VolumeValues {
    name: Option<String>,
    key: Option<String>,
    local: Option<bool>,
    free: Option<u64>,
}

fn existing_ancestor(path: &Path) -> PathBuf {
    let mut candidate = standardize_path(path);
    while !candidate.exists() {
        let parent = candidate.parent().map(Path::to_path_buf);
        match parent {
            Some(next) if next != candidate => candidate = next,
            _ => break,
        }
    }
    candidate
}

#[cfg(target_os = "macos")]
fn volume_values(path: &Path) -> VolumeValues {
    use std::os::unix::ffi::OsStrExt;
    let candidate = existing_ancestor(path);
    let Ok(c_path) = CString::new(candidate.as_os_str().as_bytes()) else {
        return VolumeValues::default();
    };
    let mut buffer: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut buffer) } != 0 {
        return VolumeValues::default();
    }
    let mount = unsafe { std::ffi::CStr::from_ptr(buffer.f_mntonname.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let name = Path::new(&mount)
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Macintosh HD".to_owned());
    let flags = buffer.f_flags as u32;
    const MNT_LOCAL_FLAG: u32 = 0x0000_1000;
    let free = (buffer.f_bavail as u64).saturating_mul(buffer.f_bsize as u64);
    VolumeValues {
        name: Some(name),
        key: Some(mount),
        local: Some(flags & MNT_LOCAL_FLAG != 0),
        free: Some(free),
    }
}

#[cfg(not(target_os = "macos"))]
fn volume_values(_path: &Path) -> VolumeValues {
    VolumeValues::default()
}

pub fn storage_report(dump: &Path, cache_path: &Path) -> StorageReport {
    let dump_values = volume_values(dump);
    let cache_values = volume_values(cache_path);
    let same_volume = match (&dump_values.key, &cache_values.key) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    };
    StorageReport {
        same_volume,
        dump_local: dump_values.local.unwrap_or(true),
        cache_local: cache_values.local.unwrap_or(true),
        free_gb: (dump_values.free.unwrap_or(0) / (1 << 30)) as i64,
        free_known: dump_values.free.is_some(),
        dump_volume: dump_values.name,
        cache_volume: cache_values.name,
    }
}

#[derive(Debug, Clone, Serialize)]
struct ReadinessItem {
    requirement: &'static str,
    ready: bool,
    detail: String,
}

#[derive(Debug, Clone, Serialize)]
struct ReadinessResult {
    items: Vec<ReadinessItem>,
    cache: Option<CacheState>,
    warning: Option<String>,
}

fn cache_report_summary(report: &report::CacheReport) -> String {
    if report.files == 0 {
        return "shader cache empty: the first run compiles pipelines".to_owned();
    }
    let count = if report.reached_limit {
        format!("at least {}", report.files)
    } else {
        report.files.to_string()
    };
    format!(
        "shader cache {} MB in {} file(s)",
        report.bytes / (1 << 20),
        count
    )
}

fn stage_root(for_executable: &Path, home: &Path) -> PathBuf {
    let folder = for_executable
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let name = if folder.is_empty() { "game" } else { folder };
    let standardized = standardize_path(for_executable);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path_text(&standardized).bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    home.join("Library/Caches/Elvora/Victory")
        .join(format!("{name}-{hash:x}-stage"))
}

fn legacy_stage_root(for_executable: &Path, home: &Path) -> PathBuf {
    let folder = for_executable
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("");
    home.join("Library/Caches/Elvora/Victory")
        .join(format!("{folder}-stage"))
}

fn verified_stage(stage: &Path, for_executable: &Path) -> Option<PathBuf> {
    let folder = standardize_path(parent(for_executable));
    let candidate = stage.join(for_executable.file_name()?);
    let source_rpf = folder.join("Game/appdata0.rpf");
    if !stage.join("appdata0.rpf").exists() || !candidate.exists() {
        return None;
    }
    if resolve_symlinks_path(&candidate) != resolve_symlinks_path(for_executable)
        || resolve_symlinks_path(&stage.join("appdata0.rpf")) != resolve_symlinks_path(&source_rpf)
    {
        return None;
    }
    let entries: Vec<_> = fs::read_dir(stage).ok()?.flatten().collect();
    if entries.is_empty() {
        return None;
    }
    let folder_text = path_text(&folder);
    let folder_prefix = if folder_text.ends_with('/') {
        folder_text.clone()
    } else {
        format!("{folder_text}/")
    };
    for entry in entries {
        let metadata = fs::symlink_metadata(entry.path()).ok()?;
        if !metadata.file_type().is_symlink() {
            return None;
        }
        let target = path_text(&resolve_symlinks_path(&entry.path()));
        if target != folder_text && !target.starts_with(&folder_prefix) {
            return None;
        }
    }
    Some(candidate)
}

fn staged_executable(for_executable: &Path, home: &Path) -> Option<PathBuf> {
    for stage in [
        stage_root(for_executable, home),
        legacy_stage_root(for_executable, home),
    ] {
        if let Some(candidate) = verified_stage(&stage, for_executable) {
            return Some(candidate);
        }
    }
    None
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupScriptRequest {
    #[serde(default)]
    pub environment: HashMap<String, String>,
    #[serde(default)]
    pub external_checkout: Option<String>,
}

pub fn setup_script(request: &SetupScriptRequest) -> Value {
    let mut roots = Vec::new();
    if let Some(path) = request
        .environment
        .get("VICTORY_ROOT")
        .or_else(|| request.environment.get("ELVORA_VICTORY_ROOT"))
        .filter(|value| !value.is_empty())
    {
        roots.push(expand_tilde(path));
    }
    if let Some(path) = request
        .environment
        .get("ELVORA_VICTORY_SCRIPT")
        .filter(|value| !value.is_empty())
    {
        roots.push(ancestor(&expand_tilde(path), 3));
    }
    roots.push(user_checkout(request.external_checkout.as_deref()));
    let path = roots
        .iter()
        .map(|root| root.join("setup.sh"))
        .find(|candidate| is_executable(candidate));
    serde_json::json!({ "path": path.map(|value| path_text(&value)) })
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessRequest {
    pub executable: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default, rename = "titleID")]
    pub title_id: Option<String>,
    #[serde(default)]
    pub build: Option<String>,
    #[serde(default)]
    pub environment: HashMap<String, String>,
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub physical_memory: Option<u64>,
    #[serde(default)]
    pub home: Option<String>,
    #[serde(default, rename = "driverCacheURL")]
    pub driver_cache_url: Option<String>,
    #[serde(default)]
    pub external_checkout: Option<String>,
}

pub fn readiness(request: &ReadinessRequest) -> Value {
    let home = home_directory(request.home.as_deref());
    let memory = request
        .physical_memory
        .unwrap_or_else(physical_memory_bytes);
    let original = PathBuf::from(&request.executable);
    let original_folder = parent(&original).to_path_buf();
    let executable = if original_folder.join("appdata0.rpf").exists() {
        original.clone()
    } else {
        staged_executable(&original, &home).unwrap_or_else(|| original.clone())
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(path) = request
        .environment
        .get("VICTORY_ROOT")
        .or_else(|| request.environment.get("ELVORA_VICTORY_ROOT"))
        .filter(|value| !value.is_empty())
    {
        roots.push(expand_tilde(path));
    }
    if let Some(path) = request
        .environment
        .get("ELVORA_VICTORY_SCRIPT")
        .filter(|value| !value.is_empty())
    {
        roots.push(ancestor(&expand_tilde(path), 3));
    }
    roots.push(user_checkout(request.external_checkout.as_deref()));
    let script = request.script.as_ref().map(PathBuf::from).or_else(|| {
        roots
            .iter()
            .map(|root| root.join("tools/macos/victory.sh"))
            .find(|candidate| is_executable(candidate))
    });
    let root = script
        .as_ref()
        .map(|value| ancestor(value, 3))
        .or_else(|| roots.first().cloned());
    let wine: Option<PathBuf> = match request
        .environment
        .get("WINE")
        .filter(|value| !value.is_empty())
    {
        Some(explicit) => {
            let url = expand_tilde(explicit);
            if is_executable(&url) {
                Some(url)
            } else {
                None
            }
        }
        None => root.as_ref().and_then(|root| {
            let cache = home.join("Library/Caches/victory-macos/target/wine-cx/bin/wine");
            [root.join("target/wine-cx/bin/wine"), cache]
                .into_iter()
                .find(|candidate| is_executable(candidate))
        }),
    };
    let metal = wine.as_ref().map(|wine| metal_framework(wine));
    let metal_version = metal.as_ref().and_then(|path| d3d_metal_version(path));
    let host = match &wine {
        None => "d3d12".to_owned(),
        Some(wine) => {
            resolved_host(wine, &request.environment).unwrap_or_else(|| "unknown".to_owned())
        }
    };
    let runtime = root
        .as_ref()
        .map(|root| {
            runtime::inspect(
                root,
                Some(&host),
                request
                    .environment
                    .get("VICTORY_DIAGNOSTICS")
                    .map(|value| value == "1")
                    .unwrap_or(false),
            )
        })
        .unwrap_or(RuntimeStatus::Missing);
    let victory = root
        .as_ref()
        .map(|root| root.join("target/x86_64-pc-windows-gnullvm/release/victory.exe"));
    let profile_name = request
        .environment
        .get("VICTORY_SET")
        .filter(|value| !value.is_empty())
        .cloned()
        .unwrap_or_else(|| {
            let gb = memory / (1 << 30);
            if gb >= 32 {
                "m1max".to_owned()
            } else if gb >= 24 {
                "24gb".to_owned()
            } else {
                "16gb".to_owned()
            }
        });
    let profile = root
        .as_ref()
        .map(|root| root.join(format!("tools/macos/sets/{profile_name}.txt")));
    let game_folder = parent(&executable).to_path_buf();
    let prefix = if let Some(value) = request.environment.get("WINEPREFIX") {
        PathBuf::from(value)
    } else if let Some(root) = &root {
        root.join("target/wineprefix-play")
    } else {
        PathBuf::new()
    };
    let has_prefix = prefix.exists();

    let mut items = Vec::new();
    items.push(ReadinessItem {
        requirement: "script",
        ready: script.is_some(),
        detail: script
            .as_ref()
            .map(|value| path_text(value))
            .unwrap_or_else(|| {
                "No tools/macos/victory.sh was found. Set VICTORY_ROOT or run setup.".to_owned()
            }),
    });
    items.push(ReadinessItem {
        requirement: "wine",
        ready: wine.is_some(),
        detail: wine
            .as_ref()
            .map(|value| path_text(value))
            .unwrap_or_else(|| "No Wine under target/wine-cx. Run ./setup.sh.".to_owned()),
    });
    let wineserver = wine.as_ref().map(|wine| parent(wine).join("wineserver"));
    items.push(ReadinessItem {
        requirement: "wineserver",
        ready: wineserver
            .as_ref()
            .map(|path| is_executable(path))
            .unwrap_or(false),
        detail: wineserver
            .as_ref()
            .map(|value| path_text(value))
            .unwrap_or_else(|| "wineserver is missing beside Wine.".to_owned()),
    });
    items.push(ReadinessItem {
        requirement: "d3dMetal",
        ready: metal_version
            .as_deref()
            .map(supports_d3d_metal)
            .unwrap_or(false),
        detail: metal_version
            .as_ref()
            .map(|version| {
                format!(
                    "GPTK {version} at {}",
                    metal
                        .as_ref()
                        .map(|value| path_text(value))
                        .unwrap_or_default()
                )
            })
            .unwrap_or_else(|| {
                "D3DMetal is missing or unreadable. Install Apple's Game Porting Toolkit 4.0 beta 3 or newer.".to_owned()
            }),
    });
    items.push(ReadinessItem {
        requirement: "victory",
        ready: victory
            .as_ref()
            .map(|path| is_executable(path))
            .unwrap_or(false),
        detail: match &victory {
            Some(path) => {
                if script.is_some() {
                    runtime.detail()
                } else {
                    path_text(path)
                }
            }
            None => "victory.exe is missing. Run ./setup.sh.".to_owned(),
        },
    });
    items.push(ReadinessItem {
        requirement: "profile",
        ready: profile
            .as_ref()
            .map(|path| {
                fs::metadata(path)
                    .map(|metadata| path.exists() && metadata.len() > 0)
                    .unwrap_or(false)
            })
            .unwrap_or(false),
        detail: profile
            .as_ref()
            .map(|value| path_text(value))
            .unwrap_or_else(|| "No VIctory profile was found.".to_owned()),
    });
    items.push(ReadinessItem {
        requirement: "title",
        ready: is_readable_file(&executable),
        detail: path_text(&executable),
    });
    let flat_archive = game_folder.join("appdata0.rpf");
    let nested_archive = game_folder.join("Game/appdata0.rpf");
    let packages_detail = if flat_archive.exists() {
        path_text(&flat_archive)
    } else if nested_archive.exists() {
        format!(
            "appdata0.rpf is nested at {}; VIctory needs it beside the executable.",
            path_text(&nested_archive)
        )
    } else {
        format!(
            "appdata0.rpf is missing beside {}.",
            path_text(&game_folder)
        )
    };
    items.push(ReadinessItem {
        requirement: "packages",
        ready: flat_archive.exists(),
        detail: packages_detail,
    });
    items.push(ReadinessItem {
        requirement: "prefix",
        ready: !has_prefix || prefix.join("drive_c").exists(),
        detail: if has_prefix {
            path_text(&prefix)
        } else {
            format!(
                "{} will be created on the first Wine run.",
                path_text(&prefix)
            )
        },
    });
    let source = request
        .source
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| original.clone());
    let cache_context: Option<CacheState> = match (&victory, &profile, metal_version.as_deref()) {
        (Some(victory), Some(profile), Some(version)) => cache::cache_state(
            request.title_id.as_deref(),
            request.build.as_deref(),
            &source,
            victory,
            runtime.verified_executable_sha256().as_deref(),
            &host,
            Some(version),
            profile,
            None,
            &home,
            request.driver_cache_url.as_deref(),
        )
        .ok(),
        _ => None,
    };
    let cache_url = cache_context
        .as_ref()
        .map(|state| PathBuf::from(&state.layout.cache_url))
        .unwrap_or_else(|| prefix.clone());
    let storage = storage_report(parent(&source), &cache_url);
    let cache_report = if let Some(state) = &cache_context {
        let driver = Some(PathBuf::from(&state.layout.driver_cache_url));
        Some(report::report_cache(
            Path::new(&state.layout.cache_url),
            driver.as_deref(),
            5_000,
            None,
            None,
            &|| false,
        ))
    } else if has_prefix {
        Some(report::report_prefix(&prefix, 5_000))
    } else {
        None
    };
    let mut storage_parts = vec![storage.summary()];
    if let Some(cache_report) = &cache_report {
        storage_parts.push(cache_report_summary(cache_report));
    }
    if !storage.is_ready() {
        storage_parts
            .push("the runtime's VICTORY_DSTORAGE_WORKERS is documented for a share".to_owned());
    }
    items.push(ReadinessItem {
        requirement: "storage",
        ready: storage.is_ready(),
        detail: storage_parts.join(" · "),
    });
    let warning = memory_warning(request.title_id.as_deref(), memory);
    let result = ReadinessResult {
        items,
        cache: cache_context,
        warning,
    };
    serde_json::to_value(result).unwrap_or(Value::Null)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WideListCountRequest {
    pub cache: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrateRequest {
    pub prefix: String,
    pub cache: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentValidateRequest {
    pub cache_windows_path: String,
    #[serde(rename = "cacheURL")]
    pub cache_url: String,
    #[serde(default)]
    pub environment: HashMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageReportRequest {
    pub dump: String,
    pub cache: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineAheadDecideRequest {
    #[serde(default)]
    pub requested: bool,
    #[serde(default)]
    pub cache_applied: bool,
    #[serde(default)]
    pub manifest: Option<Value>,
    #[serde(default)]
    pub warm: Option<Value>,
    #[serde(default)]
    pub cache_report: CacheReportFacts,
    pub mode: String,
    #[serde(default, rename = "cacheURL")]
    pub cache_url: Option<String>,
    #[serde(default)]
    pub library_mapped: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheReportFacts {
    #[serde(default)]
    pub prebuild_partial: bool,
    #[serde(default)]
    pub prebuilt: bool,
    #[serde(default)]
    pub library_bytes: i64,
    #[serde(default)]
    pub library_mapped: Option<bool>,
}

pub fn pipeline_ahead_decide(request: &PipelineAheadDecideRequest) -> Value {
    let manifest = request.manifest.as_ref().and_then(manifest_info_from_value);
    let warm = request.warm.as_ref().and_then(warm_info_from_value);
    let report = report::CacheReport {
        prebuild_partial: request.cache_report.prebuild_partial,
        prebuilt: request.cache_report.prebuilt,
        library_bytes: request.cache_report.library_bytes,
        library_mapped: request.cache_report.library_mapped,
        ..report::CacheReport::default()
    };
    let cache_url = request.cache_url.as_deref().map(Path::new);
    let decision = decide_pipeline_ahead(
        request.requested,
        request.cache_applied,
        manifest.as_ref(),
        warm.as_ref(),
        &report,
        &request.mode,
        cache_url,
        request.library_mapped,
    );
    serde_json::to_value(decision).unwrap_or(Value::Null)
}

// MARK: - Launch plan

#[derive(Debug, Clone)]
pub enum LaunchPlanError {
    Failure { title: String, message: String },
    CacheIdentity(CacheIdentityError),
}

impl LaunchPlanError {
    fn failure(title: &str, message: impl Into<String>) -> Self {
        Self::Failure {
            title: title.to_owned(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchPlanRequest {
    pub executable: String,
    #[serde(default)]
    pub environment: HashMap<String, String>,
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub log: Option<String>,
    #[serde(default)]
    pub lock: Option<String>,
    #[serde(default)]
    pub quit: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub console: Option<String>,
    #[serde(default)]
    pub physical_memory: Option<u64>,
    #[serde(default)]
    pub home: Option<String>,
    #[serde(default)]
    pub tuning: TuningStateRequest,
    #[serde(default, rename = "titleID")]
    pub title_id: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub build: Option<String>,
    #[serde(default)]
    pub cache_context: Option<CacheState>,
    #[serde(default)]
    pub record_pipelines: bool,
    #[serde(default)]
    pub account_keys: Option<String>,
    #[serde(default)]
    pub lever: Option<String>,
    #[serde(default)]
    pub require_prepared_pipeline_ahead: bool,
    #[serde(default)]
    pub manifest_store_root: Option<String>,
    #[serde(default)]
    pub warm_store_folder: Option<String>,
    #[serde(default)]
    pub external_checkout: Option<String>,
    #[serde(default, rename = "driverCacheURL")]
    pub driver_cache_url: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PlanResult {
    root: String,
    script: String,
    wine: String,
    game: String,
    arguments: Vec<String>,
    environment: HashMap<String, String>,
    working_directory: String,
    log: String,
    quit_file: String,
    lock_file: String,
    profile: String,
    console: String,
    performance: Performance,
    #[serde(rename = "titleID")]
    title_id: String,
    source: String,
    cache: CacheState,
    cache_applied: bool,
    record_pipelines: bool,
    account_keys: Option<String>,
    runtime_prebuilt: bool,
    runtime_detail: String,
    pipeline_ahead: PipelineAheadDecision,
}

fn resolve_root(
    environment: &HashMap<String, String>,
    explicit_script: Option<&str>,
    external_checkout: &Path,
) -> Result<PathBuf, LaunchPlanError> {
    if let Some(script) = explicit_script {
        let root = ancestor(Path::new(script), 3);
        if !root.exists() {
            return Err(LaunchPlanError::failure(
                "The VIctory runtime is not set up",
                format!("The checkout at {} does not exist.", path_text(&root)),
            ));
        }
        return Ok(root);
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(path) = environment
        .get("VICTORY_ROOT")
        .or_else(|| environment.get("ELVORA_VICTORY_ROOT"))
        .filter(|value| !value.is_empty())
    {
        roots.push(expand_tilde(path));
    }
    if let Some(path) = environment
        .get("ELVORA_VICTORY_SCRIPT")
        .filter(|value| !value.is_empty())
    {
        roots.push(ancestor(&expand_tilde(path), 3));
    }
    roots.push(external_checkout.to_path_buf());
    for root in &roots {
        if is_executable(&root.join("tools/macos/victory.sh")) {
            return Ok(root.clone());
        }
    }
    if let Some(first) = roots.first() {
        return Err(LaunchPlanError::failure(
            "The VIctory runtime is not set up",
            format!(
                "No tools/macos/victory.sh was found under {}. Run ./setup.sh there, or set VICTORY_ROOT.",
                path_text(first)
            ),
        ));
    }
    Err(LaunchPlanError::failure(
        "The VIctory runtime is not set up",
        "No VIctory checkout was found. Set VICTORY_ROOT.",
    ))
}

fn resolve_wine(
    root: &Path,
    environment: &HashMap<String, String>,
    home: &Path,
) -> Result<PathBuf, LaunchPlanError> {
    if let Some(explicit) = environment.get("WINE").filter(|value| !value.is_empty()) {
        let url = expand_tilde(explicit);
        if !is_executable(&url) {
            return Err(LaunchPlanError::failure(
                "The Wine executable was not found",
                format!(
                    "WINE names {}, but it is not executable. Clear WINE to use VIctory's own Wine.",
                    path_text(&url)
                ),
            ));
        }
        return Ok(url);
    }
    let candidates = [
        root.join("target/wine-cx/bin/wine"),
        home.join("Library/Caches/victory-macos/target/wine-cx/bin/wine"),
    ];
    candidates
        .into_iter()
        .find(|candidate| is_executable(candidate))
        .ok_or_else(|| {
            LaunchPlanError::failure(
                "The runtime's Wine is not built",
                format!("Run ./setup.sh in {}.", path_text(root)),
            )
        })
}

fn check_d3d_metal(wine: &Path, root: &Path) -> Result<(), LaunchPlanError> {
    let metal = metal_framework(wine);
    if !metal.exists() {
        return Err(LaunchPlanError::failure(
            "D3DMetal is missing",
            format!(
                "Install Apple's Game Porting Toolkit 4.0 beta 3 or newer and re-run ./setup.sh in {}. Expected {}.",
                path_text(root),
                path_text(&metal)
            ),
        ));
    }
    let supported = d3d_metal_version(&metal)
        .map(|version| supports_d3d_metal(&version))
        .unwrap_or(false);
    if !supported {
        return Err(LaunchPlanError::failure(
            "D3DMetal is incomplete",
            format!(
                "{} must contain D3DMetal 4.0 beta 3 or newer with its Info.plist and binary. Re-run ./setup.sh in {} after installing Apple's current Game Porting Toolkit.",
                path_text(&metal),
                path_text(root)
            ),
        ));
    }
    Ok(())
}

fn resolve_profile(
    requested: Option<&str>,
    root: &Path,
    memory: u64,
) -> Result<String, LaunchPlanError> {
    let profile = match requested.filter(|value| !value.is_empty()) {
        Some(value) => value.to_owned(),
        None => {
            let gb = memory / (1 << 30);
            if gb >= 32 {
                "m1max".to_owned()
            } else if gb >= 24 {
                "24gb".to_owned()
            } else {
                "16gb".to_owned()
            }
        }
    };
    let file = root.join(format!("tools/macos/sets/{profile}.txt"));
    if !file.exists() {
        return Err(LaunchPlanError::failure(
            "No such VORTEX profile",
            format!(
                "VICTORY_SET={profile} has no tools/macos/sets/{profile}.txt. The sets are: {}.",
                SUPPORTED_PROFILES.join(", ")
            ),
        ));
    }
    Ok(profile)
}

fn set_if_unset(environment: &mut HashMap<String, String>, key: &str, value: &str) {
    let missing = environment
        .get(key)
        .map(|current| trim_swift_whitespace(current).is_empty())
        .unwrap_or(true);
    if missing {
        environment.insert(key.to_owned(), value.to_owned());
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_performance(
    profile: &str,
    console: &str,
    memory: u64,
    wine: &Path,
    environment: &mut HashMap<String, String>,
    mode: &str,
    state: &TuningStateRequest,
    low_detail: bool,
    lever: Option<&str>,
) -> Result<Performance, LaunchPlanError> {
    let memory_gb = ((memory / (1 << 30)).max(1)) as i64;
    let host = match resolved_host(wine, environment) {
        Some(host) => host,
        None => {
            let requested = environment
                .get("VICTORY_HOST")
                .map(|value| trim_swift_whitespace(value).to_owned())
                .unwrap_or_default();
            return Err(LaunchPlanError::failure(
                "No such VORTEX GPU host",
                format!("VICTORY_HOST is metal or d3d12, not {requested}."),
            ));
        }
    };
    let automatic_budget = {
        let fraction = if memory_gb <= 16 {
            0.30
        } else if memory_gb <= 32 {
            0.35
        } else {
            0.40
        };
        let raw = (memory_gb as f64 * 1024.0 * fraction) as i64;
        let rounded = ((raw + 511) / 512) * 512;
        rounded.clamp(GPU_BUDGET_FLOOR, GPU_BUDGET_CEILING)
    };
    if mode == "checkout" {
        return Ok(Performance {
            memory_gb,
            profile: "checkout-default".to_owned(),
            console: console.to_owned(),
            host,
            gpu_budget_mb: 0,
            memory_saver: false,
            mode: mode.to_owned(),
            ceiling_probe: false,
            tuning: Tuning::default(),
        });
    }
    let requested_budget = environment
        .get("VICTORY_GPU_BUDGET_MB")
        .and_then(|value| value.parse::<i64>().ok());
    let gpu_budget = requested_budget
        .map(|value| value.clamp(GPU_BUDGET_FLOOR, GPU_BUDGET_CEILING))
        .or_else(|| {
            state
                .gpu_budget_mb
                .map(|value| value.clamp(GPU_BUDGET_FLOOR, GPU_BUDGET_CEILING))
        })
        .unwrap_or(automatic_budget);
    environment.insert("VICTORY_GPU_BUDGET_MB".to_owned(), gpu_budget.to_string());
    set_if_unset(environment, "VICTORY_HOST", &host);
    for (key, value) in [
        ("WINEMSYNC", "1"),
        ("VICTORY_ASYNC_SUBMIT", "1"),
        ("VICTORY_QUICK_SYNC", "1"),
        ("VICTORY_DISJOINT_SPANS", "1"),
        ("VICTORY_CENSUS_FAST", "1"),
    ] {
        set_if_unset(environment, key, value);
    }
    let memory_saver = memory_gb <= 24;
    if memory_saver {
        set_if_unset(environment, "VICTORY_STEP_OVER", "pool");
        if memory_gb <= 16 {
            set_if_unset(environment, "VICTORY_UPSCALER", "6");
        }
    }
    let tuning = automatic_tuning(memory_gb, state, low_detail, lever);
    for (key, value) in tuning.environment() {
        set_if_unset(environment, &key, &value);
    }
    if state.ceiling_probe {
        set_if_unset(environment, "VICTORY_NO_DRAWS", "1");
    }
    Ok(Performance {
        memory_gb,
        profile: profile.to_owned(),
        console: console.to_owned(),
        host,
        gpu_budget_mb: gpu_budget,
        memory_saver,
        mode: mode.to_owned(),
        ceiling_probe: state.ceiling_probe,
        tuning,
    })
}

pub fn launch_plan(request: &LaunchPlanRequest) -> Result<Value, LaunchPlanError> {
    let home = home_directory(request.home.as_deref());
    let external_checkout = user_checkout(request.external_checkout.as_deref());
    let root = resolve_root(
        &request.environment,
        request.script.as_deref(),
        &external_checkout,
    )?;
    let script = request
        .script
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("tools/macos/victory.sh"));
    if !is_executable(&script) {
        return Err(LaunchPlanError::failure(
            "The VIctory runtime is not set up",
            format!(
                "{} is missing or not executable. Run ./setup.sh in {}.",
                path_text(&script),
                path_text(&root)
            ),
        ));
    }
    let wine = resolve_wine(&root, &request.environment, &home)?;
    check_d3d_metal(&wine, &root)?;
    let host = resolved_host(&wine, &request.environment).unwrap_or_else(|| "d3d12".to_owned());
    let runtime = runtime::inspect(
        &root,
        Some(&host),
        request
            .environment
            .get("VICTORY_DIAGNOSTICS")
            .map(|value| value == "1")
            .unwrap_or(false),
    );
    let executable = PathBuf::from(&request.executable);
    if !is_readable_file(&executable) {
        return Err(LaunchPlanError::failure(
            "The Xbox title cannot be read",
            format!(
                "The executable at {} is missing or not readable.",
                path_text(&executable)
            ),
        ));
    }
    let game_folder = parent(&executable).to_path_buf();
    let executable_path = standardize_path(&executable);
    let root_path = standardize_path(&root);
    if path_text(&executable_path).starts_with(&format!("{}/", path_text(&root_path))) {
        return Err(LaunchPlanError::failure(
            "The game folder is inside the runtime checkout",
            format!(
                "Move the dump outside {}; the runtime refuses paths below its own repository.",
                path_text(&root)
            ),
        ));
    }
    let victory = root.join("target/x86_64-pc-windows-gnullvm/release/victory.exe");
    if !is_executable(&victory) {
        return Err(LaunchPlanError::failure(
            "The VIctory runtime is not built",
            format!(
                "victory.exe is missing at {}. Run ./setup.sh in {}.",
                path_text(&victory),
                path_text(&root)
            ),
        ));
    }
    let startup = game_folder.join("appdata0.rpf");
    if !startup.exists() {
        let nested = game_folder.join("Game/appdata0.rpf");
        let hint = if nested.exists() {
            format!(
                "appdata0.rpf is nested at {}. VIctory needs every package's files directly beside the executable; use a flat staging folder or move them up.",
                path_text(&nested)
            )
        } else {
            format!("appdata0.rpf is missing beside {}.", path_text(&executable))
        };
        return Err(LaunchPlanError::failure(
            "The game packages are not flat",
            hint,
        ));
    }

    let mut environment = request.environment.clone();
    environment.insert("WINE".to_owned(), path_text(&wine));
    environment.insert(
        "PATH".to_owned(),
        augmented_path(environment.get("PATH").map(String::as_str), &home),
    );
    if environment
        .get("WINEPREFIX")
        .map(|value| value.is_empty())
        .unwrap_or(true)
    {
        environment.insert(
            "WINEPREFIX".to_owned(),
            path_text(&root.join("target/wineprefix-play")),
        );
    }
    environment.insert("VICTORY_GAME_DIR".to_owned(), path_text(&game_folder));
    environment.insert(
        "VICTORY_RUNTIME_MANIFEST".to_owned(),
        path_text(&runtime::manifest_url(&root)),
    );
    let memory = request
        .physical_memory
        .unwrap_or_else(physical_memory_bytes);
    let profile_requested = request.profile.clone().or_else(|| {
        environment
            .get("VICTORY_SET")
            .filter(|value| !value.is_empty())
            .cloned()
    });
    let profile = resolve_profile(profile_requested.as_deref(), &root, memory)?;
    environment.insert("VICTORY_SET".to_owned(), profile.clone());
    // The bundled/installed VIctory runtime's Dathi profile owns its tuning; the old Mac-fork
    // "optimised" defaults would replace its VICTORY_LEAVE_OUT and other switches. Default such
    // a checkout to its profile unless the caller asks for another mode.
    let default_mode = if root.join("tools/macos/sets/dathi4gb.txt").is_file() {
        "checkout"
    } else {
        default_performance_mode(request.title_id.as_deref(), memory)
    };
    let console = request.console.clone().unwrap_or_else(|| {
        if memory < (32_u64 << 30) {
            "series-s"
        } else {
            "series-x"
        }
        .to_owned()
    });
    let mode = if request.lever.is_some() {
        "optimised".to_owned()
    } else if let Some(raw) = environment
        .get("VX_PERFORMANCE_MODE")
        .filter(|value| !value.is_empty())
    {
        match raw.as_str() {
            "optimised" | "checkout" => raw.clone(),
            _ => {
                return Err(LaunchPlanError::failure(
                    "No such VORTEX performance mode",
                    format!("VX_PERFORMANCE_MODE is optimised or checkout, not {raw}."),
                ));
            }
        }
    } else if let Some(stored) = request.tuning.mode.as_deref() {
        if stored == "optimised" || stored == "checkout" {
            stored.to_owned()
        } else {
            default_mode.to_owned()
        }
    } else {
        default_mode.to_owned()
    };
    let low_detail = if mode != "optimised" {
        false
    } else {
        let forced = selects_only_player(request.title_id.as_deref())
            && request.lever.is_none()
            && request.tuning.selected_lever.is_none();
        forced
            || request.tuning.low_detail
            || environment.get("VX_LOW_DETAIL").map(String::as_str) == Some("1")
    };
    let mut performance = apply_performance(
        &profile,
        &console,
        memory,
        &wine,
        &mut environment,
        &mode,
        &request.tuning,
        low_detail,
        request.lever.as_deref(),
    )?;
    environment.remove("VICTORY_SKIP_BUILD");
    environment.remove("VICTORY_RUNTIME_TARGET_DIR");
    for (key, value) in runtime.environment() {
        environment.insert(key, value);
    }
    let source = request
        .source
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| executable.clone());
    let cache = if let Some(context) = &request.cache_context {
        context.clone()
    } else {
        let metal = metal_framework(&wine);
        let metal_version = d3d_metal_version(&metal).unwrap_or_else(|| "unknown".to_owned());
        let profile_file = root.join(format!("tools/macos/sets/{profile}.txt"));
        cache::cache_state(
            request.title_id.as_deref(),
            request.build.as_deref(),
            &source,
            &victory,
            runtime.verified_executable_sha256().as_deref(),
            &performance.host,
            Some(&metal_version),
            &profile_file,
            None,
            &home,
            request.driver_cache_url.as_deref(),
        )
        .map_err(LaunchPlanError::CacheIdentity)?
    };
    let mut account_keys = request.account_keys.as_ref().map(PathBuf::from);
    if account_keys.is_some()
        && environment
            .get("VICTORY_KEYS_FILE")
            .map(|value| !value.is_empty())
            .unwrap_or(false)
    {
        account_keys = None;
    }
    if let Some(keys) = &account_keys {
        environment.insert("VICTORY_KEYS_FILE".to_owned(), windows_path(keys));
    }

    let profile_file = root.join(format!("tools/macos/sets/{profile}.txt"));
    let prefix_path = environment
        .get("WINEPREFIX")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/wineprefix-play"));
    let mut cache_applied = true;
    let cache_root = PathBuf::from(&cache.layout.cache_url);
    if fault_tracking_enabled(&profile_file, &environment) && wide_list_count(&cache_root) == 0 {
        migrate_wide_lists(&prefix_path, &cache_root);
        cache_applied = wide_list_count(&cache_root) > 0;
    }
    migrate_pipeline_history(&prefix_path, &cache_root);
    if cache_applied {
        environment.insert(
            "VICTORY_CACHE_DIR".to_owned(),
            cache.layout.windows_cache_path.clone(),
        );
    } else {
        environment.remove("VICTORY_CACHE_DIR");
    }
    validate_environment(&cache.layout.windows_cache_path, &cache_root, &environment).map_err(
        |error| {
            LaunchPlanError::failure(
                "VICTORY_DATA_DIR is inside the VORTEX cache",
                format!(
                    "VICTORY_DATA_DIR is inside the VORTEX cache ({}); saves must stay outside it.",
                    error.raw_path
                ),
            )
        },
    )?;

    let log = request
        .log
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            path_text(&home.join(format!(
                    "Library/Logs/Elvora/Victory/run-{}-{}.log",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|duration| duration.as_nanos())
                        .unwrap_or(0)
                )))
        });
    let lock = request
        .lock
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            path_text(&home.join("Library/Application Support/Elvora/victory-run.lock"))
        });
    let quit = request
        .quit
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            format!(
                "/tmp/victory-quit-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            )
        });

    let ahead_requested = environment
        .get("VICTORY_PIPELINE_AHEAD")
        .map(String::as_str)
        == Some("1");
    let mut pipeline_ahead = PipelineAheadDecision::not_requested();
    if ahead_requested && mode == "optimised" && request.require_prepared_pipeline_ahead {
        let mode_string = format!(
            "{}{}",
            mode,
            if performance.tuning.low_detail {
                "-lowdetail"
            } else {
                ""
            }
        );
        let manifest_root = request
            .manifest_store_root
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("Library/Application Support/Elvora/Victory"));
        let warm_folder = request
            .warm_store_folder
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("Library/Application Support/Elvora/Performance"));
        let manifest = load_manifest_info(
            &manifest_root,
            &cache.identity.title_id,
            &cache.identity.digest,
            &mode_string,
        );
        let warm = manifest
            .as_ref()
            .and_then(|manifest| load_warm_info(&warm_folder, manifest));
        let log_path = (!log.is_empty()).then_some(Path::new(&log));
        let mapped = report::library_mapped(log_path);
        let cache_report = report::report_cache(
            &cache_root,
            Some(Path::new(&cache.layout.driver_cache_url)),
            50_000,
            mapped,
            warm.as_ref()
                .and_then(|warm| warm.runtime_fingerprint.as_deref()),
            &|| false,
        );
        pipeline_ahead = decide_pipeline_ahead(
            true,
            cache_applied,
            manifest.as_ref(),
            warm.as_ref(),
            &cache_report,
            &mode_string,
            if cache_applied {
                Some(&cache_root)
            } else {
                None
            },
            cache_report.library_mapped,
        );
    } else if ahead_requested && mode == "checkout" {
        pipeline_ahead = PipelineAheadDecision::not_applicable(
            "the checkout side leaves the runtime profile untouched",
        );
    } else if environment
        .get("VICTORY_PIPELINE_AHEAD")
        .map(String::as_str)
        == Some("0")
    {
        pipeline_ahead =
            PipelineAheadDecision::disabled("explicitly disabled by VICTORY_PIPELINE_AHEAD=0");
    } else if ahead_requested {
        pipeline_ahead =
            PipelineAheadDecision::not_applicable("this plan did not require a prepared cache");
    }
    if pipeline_ahead.enabled() {
        for (key, value) in &pipeline_ahead.environment {
            environment.insert(key.clone(), value.clone());
        }
        performance = performance.with_pipeline_ahead(true);
    } else {
        if environment
            .get("VICTORY_PIPELINE_AHEAD")
            .map(String::as_str)
            == Some("0")
        {
            environment.insert("VICTORY_PIPELINE_AHEAD".to_owned(), "0".to_owned());
        } else {
            environment.remove("VICTORY_PIPELINE_AHEAD");
        }
        environment.remove("VICTORY_PIPELINE_AHEAD_MAX");
        environment.remove("VICTORY_PIPELINE_AHEAD_PAUSE_FILE");
        performance = performance.with_pipeline_ahead(false);
    }
    environment.insert("VICTORY_QUIT_FILE".to_owned(), quit.clone());
    if request.record_pipelines {
        environment.insert("VICTORY_PIPELINE_BOOK".to_owned(), "1".to_owned());
    } else {
        environment.remove("VICTORY_PIPELINE_BOOK");
    }
    let arguments = vec![
        "run".to_owned(),
        windows_path(&executable),
        "--console".to_owned(),
        console.clone(),
        "--execute".to_owned(),
    ];
    let result = PlanResult {
        root: path_text(&root),
        script: path_text(&script),
        wine: path_text(&wine),
        game: path_text(&executable),
        arguments,
        environment,
        working_directory: path_text(&root),
        log,
        quit_file: quit,
        lock_file: lock,
        profile,
        console,
        performance,
        title_id: request
            .title_id
            .clone()
            .unwrap_or_else(|| cache.identity.title_id.clone()),
        source: path_text(&source),
        cache,
        cache_applied,
        record_pipelines: request.record_pipelines,
        account_keys: account_keys.map(|path| path_text(&path)),
        runtime_prebuilt: runtime.is_ready(),
        runtime_detail: runtime.detail(),
        pipeline_ahead,
    };
    serde_json::to_value(result).map_err(|error| {
        LaunchPlanError::failure("The launch plan could not be encoded", error.to_string())
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceVersionsRequest {
    pub root: String,
    #[serde(default)]
    pub cache_identity: Option<Value>,
    #[serde(default)]
    pub status_build: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub app_build: Option<String>,
    #[serde(default)]
    pub game_build: Option<String>,
    #[serde(default)]
    pub os_version: Option<String>,
    #[serde(default)]
    pub machine: Option<String>,
}

pub fn evidence_versions(request: &EvidenceVersionsRequest) -> Value {
    let runtime_manifest = runtime::recorded_manifest(Path::new(&request.root));
    let identity = request.cache_identity.as_ref();
    let identity_text = |key: &str| {
        identity
            .and_then(|value| value.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let explicit_game_build = request
        .game_build
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let game_build = explicit_game_build.or_else(|| identity_text("build"));
    serde_json::json!({
        "elvoraVersion": request.app_version,
        "elvoraBuild": request.app_build,
        "osVersion": request.os_version,
        "machine": request.machine,
        "runtimeLogBuild": request.status_build,
        "gameBuild": game_build,
        "cacheIdentity": identity_text("digest"),
        "runtimeHash": identity_text("runtimeHash"),
        "runtimeCommit": runtime_manifest.as_ref().map(|manifest| manifest.source_head.clone()),
        "runtimeExecutableSHA256": runtime_manifest.as_ref().map(|manifest| manifest.executable_sha256.clone()),
        "runtimeBuiltAt": runtime_manifest.as_ref().map(|manifest| manifest.built_at.clone()),
        "host": identity_text("host"),
        "d3dMetalVersion": identity_text("d3dMetalVersion"),
        "profileHash": identity_text("profileHash"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "elvora-launch-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_checkout(root: &Path, built: bool) {
        let script = root.join("tools/macos/victory.sh");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, b"#!/bin/sh\n").unwrap();
        if built {
            let executable = root.join("target/x86_64-pc-windows-gnullvm/release/victory.exe");
            fs::create_dir_all(executable.parent().unwrap()).unwrap();
            fs::write(&executable, b"MZ\n").unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            if built {
                let executable = root.join("target/x86_64-pc-windows-gnullvm/release/victory.exe");
                fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }

    fn make_runtime_checkout(root: &Path) {
        make_checkout(root, true);
    }

    fn make_script_only_checkout(root: &Path) {
        make_checkout(root, false);
    }

    #[test]
    fn checkout_resolution_prefers_bundled_then_home_fallback() {
        let temp = TempDir::new("checkout-order");
        let home = temp.path().join("home");
        let bundled = temp.path().join("repo/elvora-launcher/rust/victory");
        let fork = home.join("Documents/victory-4gb");
        make_runtime_checkout(&bundled);
        make_runtime_checkout(&fork);
        assert_eq!(resolve_checkout(None, Some(&bundled), &home), bundled);
        assert_eq!(
            resolve_checkout(Some("/explicit/checkout"), Some(&bundled), &home),
            PathBuf::from("/explicit/checkout")
        );
        assert_eq!(resolve_checkout(None, None, &home), fork);
        let legacy_home = temp.path().join("legacy-home");
        assert_eq!(
            resolve_checkout(None, None, &legacy_home),
            legacy_home.join("Documents/VIctory-macOS")
        );
        #[cfg(unix)]
        {
            let broken = temp.path().join("broken/victory");
            fs::create_dir_all(broken.join("tools/macos")).unwrap();
            fs::write(broken.join("tools/macos/victory.sh"), b"#!/bin/sh\n").unwrap();
            assert_eq!(resolve_checkout(None, Some(&broken), &home), fork);
        }
    }

    #[test]
    fn built_bundled_checkout_shadows_script_only_and_home_checkout() {
        let temp = TempDir::new("checkout-runnable");
        let home = temp.path().join("home");
        let bundled = temp.path().join("repo/elvora-launcher/rust/victory");
        let fork = home.join("Documents/victory-4gb");
        make_script_only_checkout(&bundled);
        make_runtime_checkout(&fork);
        assert_eq!(
            resolve_checkout(None, Some(&bundled), &home),
            fork,
            "a source-only bundled tree must not shadow a built home checkout"
        );
        assert_eq!(
            resolve_checkout(None, Some(&bundled), &temp.path().join("empty-home")),
            bundled,
            "with no built checkout, readiness still sees the bundled tree"
        );
        make_runtime_checkout(&bundled);
        assert_eq!(resolve_checkout(None, Some(&bundled), &home), bundled);
    }

    #[test]
    fn bundled_checkout_discovery_walks_ancestors() {
        let temp = TempDir::new("bundled-discovery");
        let repo = temp.path().join("repo");
        let release = repo.join("elvora-launcher/rust/target/release");
        fs::create_dir_all(&release).unwrap();
        let bundled = repo.join("elvora-launcher/rust/victory");
        make_runtime_checkout(&bundled);
        assert_eq!(checkout_near(&release, 6), Some(bundled));
        assert_eq!(checkout_near(&temp.path().join("elsewhere"), 3), None);
        let resources = repo.join("Elvora.app/Contents/Resources");
        let app_bundled = resources.join("victory");
        make_runtime_checkout(&app_bundled);
        assert_eq!(checkout_near(&resources, 3), Some(app_bundled));
        let legacy_repo = temp.path().join("legacy-repo");
        let legacy_release = legacy_repo.join("elvora-launcher/rust/target/release");
        fs::create_dir_all(&legacy_release).unwrap();
        let legacy_bundled = legacy_repo.join("victory-4gb");
        make_runtime_checkout(&legacy_bundled);
        assert_eq!(checkout_near(&legacy_release, 6), Some(legacy_bundled));
        let legacy_resources = legacy_repo.join("Legacy.app/Contents/Resources");
        let legacy_app_bundled = legacy_resources.join("victory-4gb");
        make_runtime_checkout(&legacy_app_bundled);
        assert_eq!(checkout_near(&legacy_resources, 3), Some(legacy_app_bundled));
    }

    #[test]
    fn tuning_gpu_budget_matches_the_documented_ladder() {
        let state = TuningStateRequest::default();
        let eight = automatic_tuning(8, &state, false, None);
        assert_eq!(eight.texture_heap_mb, Some(16));
        assert_eq!(eight.texture_heap_spare, Some(0));
        assert_eq!(eight.idle_release_seconds, Some(30));
        assert!(eight.shader_arena420_mib);
        assert!(eight.written_cache);
        assert!(eight.swap_out, "the 8 GB ladder sends cold memory to swap");
        assert_eq!(
            eight.environment().get("VICTORY_TEXTURE_HEAP_MB").unwrap(),
            "16"
        );
        assert_eq!(eight.environment().get("VICTORY_SWAP_OUT").unwrap(), "1");
        assert!(!automatic_tuning(16, &state, false, None).swap_out);
        assert_eq!(scale_text(0.5), "0.5");
        assert_eq!(scale_text(0.75), "0.75");
        assert_eq!(scale_text(2.0 / 3.0), "0.667");
        assert_eq!(scale_text(1.0), "1.0");
        let mut env = HashMap::from([("VICTORY_GPU_BUDGET_MB".to_owned(), "512".to_owned())]);
        let performance = apply_performance(
            "16gb",
            "series-s",
            8 << 30,
            Path::new("/tmp/wine"),
            &mut env,
            "optimised",
            &state,
            false,
            None,
        )
        .unwrap();
        assert_eq!(performance.gpu_budget_mb, 2_560);
        assert_eq!(env.get("VICTORY_GPU_BUDGET_MB").unwrap(), "2560");
    }

    #[test]
    fn wide_lists_and_pipeline_history_migrate_without_changing_the_prefix() {
        let temp = TempDir::new("migrate");
        let prefix = temp.path().join("prefix");
        let cache = temp.path().join("cache");
        let wide = prefix.join("drive_c/users/test/AppData/Local/victory/cache/wide");
        let pipelines = prefix.join("drive_c/users/test/AppData/Local/victory/cache/pipelines");
        fs::create_dir_all(&wide).unwrap();
        fs::create_dir_all(&pipelines).unwrap();
        fs::write(wide.join("b99f876b74d4a77f.txt"), b"").unwrap();
        let key_a = "a".repeat(32);
        let key_b = "b".repeat(32);
        fs::write(
            pipelines.join("early-pipelines.txt"),
            format!("{key_a}\n{key_b}\n"),
        )
        .unwrap();
        assert_eq!(wide_list_count(&cache), 0);
        assert_eq!(migrate_wide_lists(&prefix, &cache), 1);
        assert_eq!(wide_list_count(&cache), 1);
        assert!(cache.join("wide/b99f876b74d4a77f.txt").exists());
        assert!(wide.join("b99f876b74d4a77f.txt").exists());
        assert_eq!(migrate_pipeline_history(&prefix, &cache), 2);
        assert_eq!(migrate_pipeline_history(&prefix, &cache), 0);
        let merged = fs::read_to_string(cache.join("pipelines/early-pipelines.txt")).unwrap();
        assert!(merged.contains(&key_a));
        assert!(merged.contains(&key_b));
        assert!(pipelines.join("early-pipelines.txt").exists());
    }

    #[test]
    fn data_directory_inside_cache_is_refused() {
        let temp = TempDir::new("validate");
        let cache = temp.path().join("cache");
        let windows = format!(
            "Z:{}",
            path_text(&temp.path().join("cache")).replace('/', "\\")
        );
        let environment = HashMap::from([("VICTORY_DATA_DIR".to_owned(), path_text(&cache))]);
        assert!(validate_environment(&windows, &cache, &environment).is_err());
        let windows_env =
            HashMap::from([("VICTORY_DATA_DIR".to_owned(), format!("{windows}\\saves"))]);
        assert!(validate_environment(&windows, &cache, &windows_env).is_err());
        let safe = HashMap::from([("VICTORY_DATA_DIR".to_owned(), "/saves".to_owned())]);
        assert!(validate_environment(&windows, &cache, &safe).is_ok());
    }

    #[test]
    fn pipeline_ahead_gate_requires_prepared_evidence() {
        let temp = TempDir::new("ahead");
        let cache = temp.path().join("cache");
        let pipelines = cache.join("pipelines");
        fs::create_dir_all(&pipelines).unwrap();
        fs::write(cache.join("lib"), b"x").unwrap();
        let manifest = ManifestInfo {
            version: 1,
            mode: "optimised".to_owned(),
            truncated: false,
            fingerprint: "fp".to_owned(),
        };
        let warm = WarmInfo {
            manifest_fingerprint: "fp".to_owned(),
            runtime_fingerprint: Some("runtime".to_owned()),
            completed: true,
            succeeded: true,
            ..WarmInfo::default()
        };
        let mut report = report::CacheReport::default();
        assert!(
            decide_pipeline_ahead(
                true,
                true,
                Some(&manifest),
                Some(&warm),
                &report,
                "optimised",
                Some(&cache),
                None
            )
            .status
                == "disabled"
        );
        report.prebuilt = true;
        report.library_bytes = 1;
        assert_eq!(
            decide_pipeline_ahead(
                true,
                true,
                Some(&manifest),
                Some(&warm),
                &report,
                "optimised",
                Some(&cache),
                None
            )
            .reason,
            "the host pipeline prebuild has no verified keys"
        );
    }

    #[test]
    fn readiness_reports_all_requirements_for_a_valid_fixture() {
        let temp = TempDir::new("readiness");
        let root = temp.path();
        let checkout = root.join("checkout");
        let tools = checkout.join("tools/macos/sets");
        let wine = checkout.join("target/wine-cx/bin/wine");
        let framework = checkout.join("target/wine-cx/lib/external/D3DMetal.framework");
        fs::create_dir_all(&tools).unwrap();
        fs::create_dir_all(wine.parent().unwrap()).unwrap();
        fs::create_dir_all(framework.join("Versions/A/Resources")).unwrap();
        fs::write(checkout.join("tools/macos/victory.sh"), b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                checkout.join("tools/macos/victory.sh"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            fs::write(&wine, b"wine\n").unwrap();
            fs::set_permissions(&wine, fs::Permissions::from_mode(0o755)).unwrap();
            let wineserver = wine.parent().unwrap().join("wineserver");
            fs::write(&wineserver, b"wineserver\n").unwrap();
            fs::set_permissions(&wineserver, fs::Permissions::from_mode(0o755)).unwrap();
            let binary = framework.join("Versions/A/D3DMetal");
            fs::write(&binary, b"metal").unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(tools.join("16gb.txt"), b"VICTORY_OUTPUT=1280x720\n").unwrap();
        fs::write(
            framework.join("Versions/A/Resources/Info.plist"),
            b"<?xml version=\"1.0\"?><plist><dict><key>CFBundleShortVersionString</key><string>4.0b3</string></dict></plist>",
        )
        .unwrap();
        let game_dir = root.join("game");
        fs::create_dir_all(&game_dir).unwrap();
        let game = game_dir.join("game.exe");
        fs::write(&game, b"MZ").unwrap();
        fs::write(game_dir.join("appdata0.rpf"), b"rpf").unwrap();
        let victory = checkout.join("target/x86_64-pc-windows-gnullvm/release/victory.exe");
        fs::create_dir_all(victory.parent().unwrap()).unwrap();
        fs::write(&victory, b"MZ").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&victory, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let result = readiness(&ReadinessRequest {
            executable: path_text(&game),
            environment: HashMap::new(),
            script: Some(path_text(&checkout.join("tools/macos/victory.sh"))),
            physical_memory: Some(8 << 30),
            home: Some(path_text(root)),
            ..ReadinessRequest::default()
        });
        assert_eq!(result["items"].as_array().unwrap().len(), 10);
        assert!(result["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["ready"].as_bool() == Some(true)));
    }
}
