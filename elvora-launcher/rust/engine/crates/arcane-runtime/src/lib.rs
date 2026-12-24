//! The Elvora runtime orchestration layer.
//!
//! The runtime owns an image, the native platform services, the HLE registry boundary and the
//! execution loop. It is deliberately independent of AnyPS5's relinker/toolkit: the launcher
//! supplies a game root and an image, and the engine either binds the exact imports it knows or
//! reports the unbound identities.

pub mod performance;

pub use performance::{
    BottleneckInputs, BottleneckKind, Diagnosis, FrameBasis, FrameSampleError, FrameStats,
    FrameTimeSeries, MAX_SAMPLES,
};

use arcane_cpu::{CpuBackend, CpuError, Interpreter, RunResult};
use arcane_elf::ElfInfo;
use arcane_hle::{AttachReport, Hle};
use arcane_loader::{load, LoadError, LoadedImage};
use arcane_mem::MemoryStats;
use arcane_platform::fs::{FsError, GameRoot};
use arcane_platform::gpu::{Framebuffer, GpuBackend, GpuError, Rgba8, SoftwareGpu, Vec2};
use sha2::{Digest, Sha256};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Instant;

const PF_W: u32 = 2;

type FrameSink<'a> = &'a mut dyn FnMut(&Framebuffer) -> Result<(), String>;

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub image: PathBuf,
    pub game_root: PathBuf,
    pub width: u32,
    pub height: u32,
    pub max_frames: u32,
    pub max_instructions: u64,
    /// Optional SHA-256 of the image bytes. The session path requires it; the developer CLI can
    /// omit it when inspecting a local fixture.
    pub image_sha256: Option<String>,
}

impl EngineConfig {
    pub fn new(image: impl Into<PathBuf>, game_root: impl Into<PathBuf>) -> Self {
        Self {
            image: image.into(),
            game_root: game_root.into(),
            width: 1280,
            height: 720,
            max_frames: 1,
            max_instructions: 1_000_000,
            image_sha256: None,
        }
    }
}

#[derive(Debug)]
pub enum EngineError {
    Io(String),
    Filesystem(String),
    Load(String),
    Hle(String),
    Gpu(String),
    Cpu(String),
    Hash(String),
    Container(String),
    Profile(String),
    FrameSink(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message)
            | Self::Filesystem(message)
            | Self::Load(message)
            | Self::Hle(message)
            | Self::Gpu(message)
            | Self::Cpu(message)
            | Self::Hash(message)
            | Self::Container(message)
            | Self::Profile(message)
            | Self::FrameSink(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<FsError> for EngineError {
    fn from(error: FsError) -> Self {
        Self::Filesystem(error.to_string())
    }
}

impl From<GpuError> for EngineError {
    fn from(error: GpuError) -> Self {
        Self::Gpu(error.to_string())
    }
}

impl From<LoadError> for EngineError {
    fn from(error: LoadError) -> Self {
        Self::Load(error.to_string())
    }
}

impl From<CpuError> for EngineError {
    fn from(error: CpuError) -> Self {
        Self::Cpu(error.to_string())
    }
}

/// A loaded engine session. It owns the guest arena and the native frame until the session ends.
pub struct Engine {
    config: EngineConfig,
    root: GameRoot,
    elf_info: ElfInfo,
    image: LoadedImage,
    gpu: SoftwareGpu,
    frames: u64,
}

impl Engine {
    pub fn open(config: EngineConfig) -> Result<Self, EngineError> {
        let root = GameRoot::new(&config.game_root)?;
        let image_path = root.resolve_image(&config.image)?;
        let bytes = std::fs::read(&image_path)
            .map_err(|error| EngineError::Io(format!("{}: {error}", image_path.display())))?;
        if let Some(expected) = &config.image_sha256 {
            let actual = sha256_hex(&bytes);
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(EngineError::Hash(format!(
                    "image hash mismatch: expected {expected}, got {actual}"
                )));
            }
        }
        // A retail dump is normally a SELF container around the ELF. Unwrap before parsing so
        // the session accepts the same image the launcher hashes and hands over.
        let bytes = if elvora_self::is_container(&bytes) {
            elvora_self::unwrap(&bytes)
                .map_err(|error| EngineError::Container(error.to_string()))?
        } else {
            bytes
        };
        let elf_info =
            ElfInfo::parse(&bytes).map_err(|error| EngineError::Load(error.to_string()))?;
        let image = load(&bytes)?;
        let gpu = SoftwareGpu::new(config.width, config.height)?;
        Ok(Self {
            config,
            root,
            elf_info,
            image,
            gpu,
            frames: 0,
        })
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub fn game_root(&self) -> &Path {
        self.root.path()
    }

    pub fn image(&self) -> &LoadedImage {
        &self.image
    }

    /// Maps a dedicated read-only guest object holding the PS5 stack canary value and returns
    /// its guest address. The object lives on its own page after the image and never aliases
    /// image entry bytes.
    pub fn map_stack_chk_guard(&mut self, value: u64) -> Result<u64, EngineError> {
        self.image
            .map_read_only_object(&value.to_le_bytes())
            .map_err(EngineError::from)
    }

    pub fn framebuffer(&self) -> &Framebuffer {
        self.gpu.framebuffer()
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Guest memory accounting for diagnostics and the launcher status panel.
    pub fn memory_stats(&self) -> MemoryStats {
        self.image.arena.stats()
    }

    /// The parsed facts for the exact image that was hash-checked and loaded. This never
    /// re-opens a path, so a relative path or a SELF container cannot bypass validation.
    pub fn elf_info(&self) -> &ElfInfo {
        &self.elf_info
    }

    /// Binds every relocation import through the HLE registry, then executes the guest.
    ///
    /// An image with an import the registry does not implement fails before execution, with the
    /// exact NID/library identity. The bring-up guest is one-shot, so the runtime then renders
    /// `max_frames` deterministic software bring-up frames (clear plus a moving triangle); a real
    /// CPU/render loop will replace that pairing.
    ///
    /// This default path does not start a timer or allocate a per-frame sample buffer.
    pub fn run(&mut self, hle: &mut Hle) -> Result<EngineRun, EngineError> {
        Ok(self.run_internal(hle, false, false, None)?.0)
    }

    /// Runs the guest with real handlers where present and explicit diagnostic trap tokens for
    /// every other import. A trap stops only if the guest calls that import, with its exact
    /// identity and arguments; traps are never counted as bound providers.
    pub fn run_with_unresolved_traps(&mut self, hle: &mut Hle) -> Result<TrapRun, EngineError> {
        let (run, _, attach) = self.run_internal(hle, false, true, None)?;
        Ok(TrapRun {
            run,
            bound_imports: attach.bound,
            trap_imports: attach.traps,
        })
    }

    /// The trap-enabled equivalent of [`Self::run_with_frame_sink`]. Software bring-up frames
    /// are still delivered to the sink only after the guest exits; they are not game frames.
    pub fn run_with_unresolved_traps_and_frame_sink<F>(
        &mut self,
        hle: &mut Hle,
        mut sink: F,
    ) -> Result<TrapRun, EngineError>
    where
        F: FnMut(&Framebuffer) -> Result<(), String>,
    {
        let (run, _, attach) = self.run_internal(hle, false, true, Some(&mut sink))?;
        Ok(TrapRun {
            run,
            bound_imports: attach.bound,
            trap_imports: attach.traps,
        })
    }

    /// The same execution as [`Self::run`], with per-software-frame timing enabled. These frames
    /// are deterministic bring-up frames, not presented game frames; the returned basis is
    /// [`FrameBasis::SoftwareFrame`].
    pub fn run_with_profile(&mut self, hle: &mut Hle) -> Result<ProfiledEngineRun, EngineError> {
        let (run, stats, _) = self.run_internal(hle, true, false, None)?;
        Ok(ProfiledEngineRun {
            run,
            stats: stats.expect("profiled runs always produce a non-empty frame series"),
        })
    }

    /// Runs the same bring-up path and hands every software frame to `sink` before the next
    /// frame. A window presenter uses this boundary to display runtime frames. These remain
    /// deterministic software bring-up frames, not guest-rendered game frames.
    pub fn run_with_frame_sink<F>(
        &mut self,
        hle: &mut Hle,
        mut sink: F,
    ) -> Result<EngineRun, EngineError>
    where
        F: FnMut(&Framebuffer) -> Result<(), String>,
    {
        Ok(self.run_internal(hle, false, false, Some(&mut sink))?.0)
    }

    fn run_internal(
        &mut self,
        hle: &mut Hle,
        profile: bool,
        allow_traps: bool,
        mut frame_sink: Option<FrameSink<'_>>,
    ) -> Result<(EngineRun, Option<FrameStats>, AttachReport), EngineError> {
        let stack_top = stack_top(&self.image).unwrap_or(self.image.entry);
        let mut interpreter =
            Interpreter::new().with_instruction_limit(self.config.max_instructions);
        if stack_top != 0 {
            interpreter = interpreter.with_stack_top(stack_top);
        }
        let attach = if allow_traps {
            hle.attach_with_traps(&mut self.image, &mut interpreter)
                .map_err(|error| EngineError::Hle(error.to_string()))?
        } else {
            AttachReport {
                bound: hle
                    .attach(&mut self.image, &mut interpreter)
                    .map_err(|error| EngineError::Hle(error.to_string()))?,
                traps: 0,
            }
        };
        let result = interpreter.run(&mut self.image)?;

        let mut frame_times = if profile {
            Some(FrameTimeSeries::new(FrameBasis::SoftwareFrame))
        } else {
            None
        };

        // The bring-up program is a one-shot guest, but the runtime still owns the frame
        // count. A future CPU/render loop will replace this with guest-driven frames.
        for frame_index in 0..self.config.max_frames.max(1) {
            let started = frame_times.as_ref().map(|_| Instant::now());
            self.gpu.clear(Rgba8::BLACK);
            draw_bring_up_frame(&mut self.gpu, frame_index);
            self.gpu.present()?;
            self.frames += 1;
            if let Some(sink) = frame_sink.as_deref_mut() {
                sink(self.gpu.framebuffer()).map_err(EngineError::FrameSink)?;
            }
            if let (Some(series), Some(started)) = (frame_times.as_mut(), started) {
                let frame_ms = started.elapsed().as_secs_f64() * 1_000.0;
                series
                    .push(frame_ms)
                    .map_err(|error| EngineError::Profile(error.to_string()))?;
            }
        }
        let stats = frame_times.and_then(|series| series.summarize());
        Ok((
            EngineRun {
                result,
                bound_imports: attach.bound,
                memory: self.image.arena.stats(),
                frame: self.gpu.framebuffer().clone(),
            },
            stats,
            attach,
        ))
    }
}

/// The result of a profiled execution. `run` is the normal result; `stats` describes the
/// software bring-up frames only.
pub struct ProfiledEngineRun {
    pub run: EngineRun,
    pub stats: FrameStats,
}

/// The observable result of one engine run.
pub struct EngineRun {
    pub result: RunResult,
    pub bound_imports: usize,
    pub memory: MemoryStats,
    pub frame: Framebuffer,
}

/// A trap-enabled run plus its exact import accounting. `bound_imports` are real providers;
/// `trap_imports` are diagnostic tokens that are not providers.
pub struct TrapRun {
    pub run: EngineRun,
    pub bound_imports: usize,
    pub trap_imports: usize,
}

/// Draw the deterministic software bring-up triangle, shifting it across the frame as the
/// runtime advances. This is not a guest-rendered frame; it gives the software and presenter
/// paths a visible, testable frame until guest command lists exist.
fn draw_bring_up_frame(gpu: &mut SoftwareGpu, frame_index: u32) {
    let width = gpu.framebuffer().width() as f32;
    let height = gpu.framebuffer().height() as f32;
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let phase = (frame_index % 60) as f32 / 60.0;
    let center_x = width * (0.3 + 0.4 * phase);
    let half = (height * 0.22).max(1.0);
    gpu.draw_triangle(
        [
            Vec2::new(center_x, height * 0.22),
            Vec2::new(center_x - half, height * 0.75),
            Vec2::new(center_x + half, height * 0.75),
        ],
        Rgba8::rgb(58, 196, 255),
    );
}

/// The highest writable segment is a conservative initial stack. The real loader will allocate
/// a dedicated stack and TLS block; keeping this separate makes that future change explicit.
fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

fn stack_top(image: &LoadedImage) -> Option<u64> {
    image
        .segments
        .iter()
        .filter(|segment| segment.flags & PF_W != 0)
        .filter_map(|segment| segment.vaddr.checked_add(segment.memsz))
        .max()
        .or_else(|| {
            image
                .segments
                .iter()
                .filter_map(|segment| segment.vaddr.checked_add(segment.memsz))
                .max()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_hle::{ImportName, ReturnValue};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    fn synthetic() -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x200];
        put(&mut bytes, 0, b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        put(&mut bytes, 16, &0xfe10_u16.to_le_bytes());
        put(&mut bytes, 18, &0x3e_u16.to_le_bytes());
        put(&mut bytes, 20, &1_u32.to_le_bytes());
        put(&mut bytes, 24, &0x1000_u64.to_le_bytes());
        put(&mut bytes, 32, &0x40_u64.to_le_bytes());
        put(&mut bytes, 52, &64_u16.to_le_bytes());
        put(&mut bytes, 54, &56_u16.to_le_bytes());
        put(&mut bytes, 56, &1_u16.to_le_bytes());
        let header = 0x40;
        put(&mut bytes, header, &1_u32.to_le_bytes());
        put(&mut bytes, header + 4, &7_u32.to_le_bytes());
        put(&mut bytes, header + 8, &0x100_u64.to_le_bytes());
        put(&mut bytes, header + 16, &0x1000_u64.to_le_bytes());
        put(&mut bytes, header + 32, &0x100_u64.to_le_bytes());
        put(&mut bytes, header + 40, &0x100_u64.to_le_bytes());
        put(&mut bytes, 0x100, &[0xb8, 42, 0, 0, 0, 0xf4]);
        bytes
    }

    /// A synthetic image with a dynamic table, one undefined NID symbol, one JUMP_SLOT
    /// relocation and a guest `call` through that GOT slot. This exercises the whole spine:
    /// ELF -> relocation extraction -> HLE attach -> GOT patch -> host dispatch -> guest return.
    fn import_fixture() -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x600];
        put(&mut bytes, 0, b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        put(&mut bytes, 16, &0xfe10_u16.to_le_bytes());
        put(&mut bytes, 18, &0x3e_u16.to_le_bytes());
        put(&mut bytes, 20, &1_u32.to_le_bytes());
        put(&mut bytes, 24, &0x1000_u64.to_le_bytes());
        put(&mut bytes, 32, &0x40_u64.to_le_bytes());
        put(&mut bytes, 52, &64_u16.to_le_bytes());
        put(&mut bytes, 54, &56_u16.to_le_bytes());
        put(&mut bytes, 56, &2_u16.to_le_bytes());

        // PT_LOAD: file 0x100..0x500, guest 0x1000..0x1400.
        let load = 0x40;
        put(&mut bytes, load, &1_u32.to_le_bytes());
        put(&mut bytes, load + 4, &7_u32.to_le_bytes());
        put(&mut bytes, load + 8, &0x100_u64.to_le_bytes());
        put(&mut bytes, load + 16, &0x1000_u64.to_le_bytes());
        put(&mut bytes, load + 32, &0x400_u64.to_le_bytes());
        put(&mut bytes, load + 40, &0x400_u64.to_le_bytes());
        put(&mut bytes, load + 48, &0x1000_u64.to_le_bytes());

        // PT_DYNAMIC: file 0x300..0x3a0, guest 0x1200..0x12a0.
        let dynamic = 0x78;
        put(&mut bytes, dynamic, &2_u32.to_le_bytes());
        put(&mut bytes, dynamic + 4, &4_u32.to_le_bytes());
        put(&mut bytes, dynamic + 8, &0x300_u64.to_le_bytes());
        put(&mut bytes, dynamic + 16, &0x1200_u64.to_le_bytes());
        put(&mut bytes, dynamic + 32, &0xa0_u64.to_le_bytes());
        put(&mut bytes, dynamic + 40, &0xa0_u64.to_le_bytes());
        put(&mut bytes, dynamic + 48, &8_u64.to_le_bytes());

        // mov rsp, 0x13f0; call qword ptr [rip+0x70]; hlt
        let mut code = vec![0x48, 0xbc];
        code.extend_from_slice(&0x13f0_u64.to_le_bytes());
        code.extend_from_slice(&[0xff, 0x15, 0x70, 0x00, 0x00, 0x00, 0xf4]);
        put(&mut bytes, 0x100, &code);

        put(&mut bytes, 0x1a0, b"libkernel\0");
        put(&mut bytes, 0x1aa, b"GtuZGmN-tKw#A#B\0");
        put(&mut bytes, 0x1d0, &1_u32.to_le_bytes());
        put(&mut bytes, 0x1d4, &2_u32.to_le_bytes());
        // Symbol 1: st_name = 10, st_info = 0x12, undefined.
        put(&mut bytes, 0x1f8, &10_u32.to_le_bytes());
        bytes[0x1fc] = 0x12;
        // Relocation at 0x12c0: GOT 0x1080, symbol 1, JUMP_SLOT.
        put(&mut bytes, 0x3c0, &0x1080_u64.to_le_bytes());
        put(&mut bytes, 0x3c8, &(1_u64 << 32 | 7).to_le_bytes());

        let entries = 0x300;
        let mut entry = |index: usize, tag: u64, value: u64| {
            put(&mut bytes, entries + index * 16, &tag.to_le_bytes());
            put(&mut bytes, entries + index * 16 + 8, &value.to_le_bytes());
        };
        entry(0, 5, 0x10a0); // DT_STRTAB
        entry(1, 1, 0); // DT_NEEDED
        entry(2, 0x6100_0049, 10); // DT_SCE_IMPORT_LIB_NAME
        entry(3, 4, 0x10d0); // DT_HASH
        entry(4, 6, 0x10e0); // DT_SYMTAB
        entry(5, 11, 24); // DT_SYMENT
        entry(6, 23, 0x12c0); // DT_JMPREL
        entry(7, 2, 24); // DT_PLTRELSZ
        entry(8, 20, 7); // DT_PLTREL = DT_RELA
        entry(9, 0, 0); // DT_NULL
        bytes
    }

    /// The import fixture, changed to import `__stack_chk_guard` as a `GLOB_DAT` data symbol.
    /// The guest loads the bound address, reads the canary value from it, and stops with that
    /// value in RAX.
    fn canary_fixture() -> Vec<u8> {
        let mut bytes = import_fixture();
        put(&mut bytes, 0x1aa, b"f7uOxY9mM1U#A#B\0");
        // mov rax, [rip+0x79] (GOT 0x1080); mov rax, [rax]; hlt.
        let code = [0x48, 0x8b, 0x05, 0x79, 0, 0, 0, 0x48, 0x8b, 0x00, 0xf4];
        put(&mut bytes, 0x100, &code);
        // Relocation at 0x12c0: GOT 0x1080, symbol 1, GLOB_DAT.
        put(&mut bytes, 0x3c8, &(1_u64 << 32 | 6).to_le_bytes());
        bytes
    }

    fn fixture() -> (EngineConfig, PathBuf) {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!(
            "arcane-runtime-{}-{stamp}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(folder.join("game")).expect("game root");
        std::fs::write(folder.join("game/eboot.elf"), synthetic()).expect("image");
        (
            EngineConfig::new(folder.join("game/eboot.elf"), folder.join("game")),
            folder,
        )
    }

    #[test]
    fn loads_and_runs_a_fixture_through_the_runtime() {
        let (mut config, folder) = fixture();
        config.max_frames = 3;
        let mut engine = Engine::open(config).expect("open");
        assert_eq!(engine.image().entry, 0x1000);
        assert_eq!(engine.elf_info().entry, 0x1000);
        let run = engine.run(&mut Hle::new()).expect("run");
        assert_eq!(run.result.state.rax(), 42);
        assert_eq!(run.bound_imports, 0);
        assert_eq!(run.frame.width(), 1280);
        assert_eq!(engine.frames(), 3);
        assert!(run
            .frame
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| *pixel != [0, 0, 0, 255]));
        assert_eq!(run.memory.reserved_bytes, engine.image().arena.len());
        assert!(run.memory.committed_bytes > 0);
        assert!(run.memory.writable_bytes > 0);
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn guest_reads_stack_chk_guard_from_a_separate_read_only_page() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "arcane-runtime-canary-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(folder.join("game")).expect("game root");
        let image = folder.join("game/eboot.elf");
        std::fs::write(&image, canary_fixture()).expect("image");
        let mut engine = Engine::open(EngineConfig {
            max_frames: 1,
            ..EngineConfig::new(&image, folder.join("game"))
        })
        .expect("open");

        let value = arcane_hle::ps5::STACK_CHK_GUARD_VALUE;
        let before = engine.memory_stats();
        let address = engine.map_stack_chk_guard(value).expect("map canary");
        let after = engine.memory_stats();
        let page = engine.image().arena.page_size();
        let offset = usize::try_from(address).expect("canary offset");
        assert_ne!(address, engine.image().entry);
        assert_eq!(offset % page, 0);
        assert_eq!(after.committed_bytes, before.committed_bytes + page);
        assert_eq!(
            after.writable_bytes, before.writable_bytes,
            "the canary page is committed read-only"
        );
        assert_eq!(
            engine.image().arena.read(offset, 8).expect("canary"),
            value.to_le_bytes().as_slice()
        );

        let mut hle = Hle::new();
        assert_eq!(
            arcane_hle::ps5::register_data_builtins(&mut hle, address),
            1
        );
        let run = engine.run(&mut hle).expect("run");
        assert_eq!(run.bound_imports, 1);
        assert_eq!(
            run.result.state.rax(),
            value,
            "guest code loads the canary value through the bound GOT slot, not the entry bytes"
        );
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn profiled_and_unprofiled_runs_have_the_same_frames() {
        let (config, folder) = fixture();
        let mut unprofiled = Engine::open(config.clone()).expect("open unprofiled");
        let mut profiled = Engine::open(config).expect("open profiled");
        let plain = unprofiled.run(&mut Hle::new()).expect("plain run");
        let measured = profiled
            .run_with_profile(&mut Hle::new())
            .expect("profiled run");
        assert_eq!(plain.frame.width(), measured.run.frame.width());
        assert_eq!(plain.frame.height(), measured.run.frame.height());
        assert_eq!(plain.frame.pixels(), measured.run.frame.pixels());
        assert_eq!(profiled.frames(), 1);
        assert_eq!(measured.stats.sample_count, 1);
        assert_eq!(measured.stats.basis, FrameBasis::SoftwareFrame);
        assert!(measured
            .stats
            .reliability_notes
            .iter()
            .any(|note| note.contains("software")));
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn frame_sink_receives_each_software_frame() {
        let (mut config, folder) = fixture();
        config.max_frames = 3;
        config.width = 64;
        config.height = 36;
        let mut engine = Engine::open(config).expect("open");
        let mut frames: Vec<Vec<u8>> = Vec::new();
        let run = engine
            .run_with_frame_sink(&mut Hle::new(), |frame| {
                frames.push(frame.pixels().to_vec());
                Ok(())
            })
            .expect("presenting run");
        assert_eq!(frames.len(), 3);
        assert_eq!(engine.frames(), 3);
        assert_eq!(frames[0].len(), 64 * 36 * 4);
        assert!(frames.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(frames.last().expect("last frame"), run.frame.pixels());
        let mut failing = Engine::open(EngineConfig {
            width: 64,
            height: 36,
            max_frames: 2,
            ..EngineConfig::new(folder.join("game/eboot.elf"), folder.join("game"))
        })
        .expect("open failing sink");
        let mut seen = 0_u32;
        let error = failing
            .run_with_frame_sink(&mut Hle::new(), |_| {
                seen += 1;
                Err("window closed".to_owned())
            })
            .err()
            .expect("sink error");
        assert_eq!(seen, 1);
        assert!(matches!(error, EngineError::FrameSink(_)));
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn binds_a_real_relocation_and_calls_the_host_from_guest_code() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "arcane-runtime-import-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(folder.join("game")).expect("game root");
        let image = folder.join("game/eboot.elf");
        std::fs::write(&image, import_fixture()).expect("image");
        let mut engine = Engine::open(EngineConfig {
            max_frames: 2,
            width: 16,
            height: 16,
            ..EngineConfig::new(&image, folder.join("game"))
        })
        .expect("open");
        let mut hle = Hle::new();
        hle.register(
            ImportName::new("GtuZGmN-tKw".parse().expect("NID"), "A", "B"),
            Box::new(ReturnValue(42)),
        );
        let run = engine.run(&mut hle).expect("run");
        assert_eq!(run.bound_imports, 1);
        assert_eq!(run.result.state.rax(), 42);
        assert_eq!(run.result.state.rip, 0x1010);
        assert_eq!(engine.frames(), 2);
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn an_unresolved_import_trap_stops_the_guest_with_its_exact_identity() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "arcane-runtime-trap-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(folder.join("game")).expect("game root");
        let image = folder.join("game/eboot.elf");
        std::fs::write(&image, import_fixture()).expect("image");
        let mut engine = Engine::open(EngineConfig {
            max_frames: 1,
            width: 16,
            height: 16,
            ..EngineConfig::new(&image, folder.join("game"))
        })
        .expect("open");
        let error = match engine.run_with_unresolved_traps(&mut Hle::new()) {
            Ok(_) => panic!("the missing import must trap when called"),
            Err(error) => error,
        };
        assert!(matches!(error, EngineError::Cpu(_)));
        let message = error.to_string();
        assert!(
            message.contains("unresolved import trap: GtuZGmN-tKw#A#B"),
            "{message}"
        );
        assert!(message.contains("guest return 0x1010"), "{message}");
        assert!(message.contains("args=["), "{message}");
        assert_eq!(
            engine.frames(),
            0,
            "no software frame is produced after a trap stop"
        );
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn rejects_an_image_outside_the_game_root_and_a_wrong_hash() {
        let (config, folder) = fixture();
        let outside = EngineConfig::new("/etc/passwd", &config.game_root);
        assert!(Engine::open(outside).is_err());
        let wrong = EngineConfig {
            image_sha256: Some("0".repeat(64)),
            ..config
        };
        assert!(matches!(Engine::open(wrong), Err(EngineError::Hash(_))));
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn reports_missing_game_root() {
        let missing =
            std::env::temp_dir().join(format!("arcane-runtime-missing-{}", std::process::id()));
        let config = EngineConfig::new(missing.join("image"), missing.join("root"));
        assert!(Engine::open(config).is_err());
    }
}
