//! The loader: maps an Xbox PE32+ image into the unified guest space, relocates it, binds its
//! imports and installs TLS — in the order the image format requires.
//!
//! The sequence is deliberate: every section is mapped writable, relocations rewrite addresses,
//! IAT slots are patched, the TLS index is written, and only then are the image's real section
//! protections applied. Applying protections first would make relocation and IAT writes fail on
//! read-only and executable sections.

use crate::exports::{self, ExportError, ExportIndex};
use crate::imports::{self, ImportError, ImportOptions, ImportReport};
use crate::pe_view::PeView;
use crate::relocations::{self, RelocationError, RelocationOptions, RelocationReport};
use crate::section_stream::{SectionStream, StreamError};
use crate::support::{self, SupportOptions, SupportReport, SupportWindow};
use crate::tls::{TlsError, TlsLayout, TlsRegistry};
use arcane_cpu::{CpuError, GuestState, Interpreter, Memory};
use arcane_mem::{GuestSpace, Protection, Region, RegionKind, SharedPage, SharedSpace, SpaceError};
use std::cell::RefCell;
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use xbox_detect::memory::{MemoryPlan, Protection as PlanProtection};
use xbox_detect::pe;

/// Bytes reserved beyond the image for TLS, thread stacks and the GDK heap.
const EXTRA_SPACE: u64 = 0x2_0000;

/// The GDK heap reserved inside the guest space when an image is loaded. Ordinary `XMemVirtualAlloc`
/// allocations live here, so the guest can dereference them directly. The range is lazily reserved
/// at 256 MiB, enough for a 185 MiB heap allocation without making the whole heap resident. The
/// title's observed 185 MiB request is a `MEM_RESERVE_PLACEHOLDER`, which takes the separate lazy
/// guest-space reservation path in `gdk`.
pub const DEFAULT_GDK_HEAP: u64 = 256 * 1024 * 1024;
/// Virtual address space kept free for the two GPU virtual-memory reservations the Xbox D3D12
/// startup contract requests (2 x 24 GiB). It is reserved, never committed in bulk; pages become
/// readable and writable when the guest actually allocates a GPU resource in the range.
const GPU_VIRTUAL_RESERVE: u64 = 48 * 1024 * 1024 * 1024;
/// Address space for the package's own DLLs, placed **after** the GPU reserve. A shipped DLL's
/// preferred base (`0x180000000` for every image in this package) would otherwise be mapped inside
/// that reserve and split it into two runs too small for the two 24 GiB reservations.
pub const SUPPORT_RESERVE: u64 = 256 * 1024 * 1024;

/// Optional `ARCANE_WATCH=0xADDRESS:LENGTH` write probe. It is parsed once and stays disabled
/// unless explicitly requested, so normal execution pays only a cached `Option` check per write.
static WATCH_RANGE: OnceLock<Option<(u64, u64)>> = OnceLock::new();
/// Optional `ARCANE_WATCH_MIN=0xLENGTH` probe for large guest writes. It is useful when an
/// allocation address is not known before a run but the size of the copy that must be inspected
/// is (for example, an archive-table read). Disabled unless explicitly requested.
static WATCH_MIN: OnceLock<Option<usize>> = OnceLock::new();

fn watch_range() -> Option<(u64, u64)> {
    *WATCH_RANGE.get_or_init(|| {
        let spec = std::env::var("ARCANE_WATCH").ok()?;
        let (address, length) = spec.split_once(':')?;
        let address = u64::from_str_radix(address.trim_start_matches("0x"), 16).ok()?;
        let length = usize::from_str_radix(length.trim_start_matches("0x"), 16)
            .ok()
            .filter(|length| *length > 0)?;
        address.checked_add(length as u64).map(|end| (address, end))
    })
}

fn watch_min() -> Option<usize> {
    *WATCH_MIN.get_or_init(|| {
        let spec = std::env::var("ARCANE_WATCH_MIN").ok()?;
        let length = match spec.strip_prefix("0x") {
            Some(hex) => usize::from_str_radix(hex, 16).ok()?,
            None => spec.parse().ok()?,
        };
        (length > 0).then_some(length)
    })
}

/// Report a guest write that hits the optional `ARCANE_WATCH` or `ARCANE_WATCH_MIN` probes.
/// Shared by the loader memory adapter and the worker-thread memory adapters.
pub(crate) fn watch_write(address: u64, bytes: &[u8]) {
    let length = bytes.len();
    if let Some((start, end)) = watch_range() {
        let write_end = address.saturating_add(length as u64);
        if address < end && write_end > start {
            eprintln!(
                "[WATCH] write 0x{address:x} len={length} bytes={:02x?}",
                &bytes[..bytes.len().min(32)]
            );
        }
    }
    if watch_min().is_some_and(|minimum| length >= minimum) {
        eprintln!(
            "[WATCH-LARGE] write 0x{address:x} len={length} bytes={:02x?}",
            &bytes[..bytes.len().min(64)]
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadOptions {
    /// Keep an image whose relocation table has a type the loader does not implement.
    pub allow_unsupported_relocations: bool,
    /// Map at this guest base instead of the image's preferred base. A non-zero delta exercises
    /// the relocation path and models a fallback allocation when the preferred range is taken.
    pub image_base: Option<u64>,
    /// Give unresolved imports diagnostic probe tokens. A probe stops with its import identity if
    /// the guest calls it; it is never reported as a working binding.
    pub probe_unresolved: bool,
    /// Directories searched for the title's shipped support DLLs. Empty disables the support
    /// loader, which keeps mapping-only and test loads inert.
    pub support_search: Vec<std::path::PathBuf>,
    /// Install shipped DLLs' TLS directories. Off by default: see `docs/xbox-support-dlls.md`
    /// for the measured title-initialisation stop when two support images install TLS.
    pub support_tls: bool,
}

#[derive(Debug)]
pub enum LoadError {
    Io(String),
    Space(SpaceError),
    Relocation(RelocationError),
    Import(ImportError),
    Export(ExportError),
    Tls(TlsError),
    Plan(String),
    Execution(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) | Self::Plan(message) | Self::Execution(message) => {
                f.write_str(message)
            }
            Self::Space(error) => write!(f, "memory: {error}"),
            Self::Relocation(error) => write!(f, "relocations: {error}"),
            Self::Import(error) => write!(f, "imports: {error}"),
            Self::Export(error) => write!(f, "exports: {error}"),
            Self::Tls(error) => write!(f, "tls: {error}"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<std::io::Error> for LoadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<SpaceError> for LoadError {
    fn from(error: SpaceError) -> Self {
        Self::Space(error)
    }
}

impl From<RelocationError> for LoadError {
    fn from(error: RelocationError) -> Self {
        Self::Relocation(error)
    }
}

impl From<ImportError> for LoadError {
    fn from(error: ImportError) -> Self {
        Self::Import(error)
    }
}

impl From<ExportError> for LoadError {
    fn from(error: ExportError) -> Self {
        Self::Export(error)
    }
}

impl From<TlsError> for LoadError {
    fn from(error: TlsError) -> Self {
        Self::Tls(error)
    }
}

/// `DLL_PROCESS_ATTACH`: the reason a thread's first TLS callback receives.
pub const DLL_PROCESS_ATTACH: u32 = 1;

/// What one TLS callback did when the loader ran it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsCallbackRun {
    pub address: u64,
    pub instructions: u64,
    /// The callback's return value, which Windows ignores.
    pub rax: u64,
}

/// Instruction bytes cached across adjacent fetches. Executable bytes are immutable between
/// guest writes; the executable epoch makes a write or protection change invalidate the window.
const FETCH_WINDOW: usize = 64;

struct FetchWindow {
    epoch: u64,
    start: u64,
    bytes: [u8; FETCH_WINDOW],
}

/// A loaded Xbox image, with every subsystem's report.
pub struct LoadedXbox {
    /// The one guest space, shared with every guest thread.
    pub space: Arc<SharedSpace>,
    /// The GDK heap region, lazily reserved read-write at load time.
    pub heap: Region,
    /// The guest TEB synthesised for this image. Windows x64 reads it through `gs:`.
    pub teb: u64,
    pub entry: u64,
    pub image_base: u64,
    pub preferred_base: u64,
    pub image_size: u64,
    pub imports: ImportReport,
    /// The shipped DLLs mapped beside the title, with their own import reports.
    pub support: SupportReport,
    /// Every loaded image's export table, including the title's. The dispatcher hands it to GDK so
    /// `GetProcAddress` can return a real guest address.
    pub exports: std::sync::Arc<ExportIndex>,
    /// Exports the title image itself publishes, for diagnostics.
    pub main_exports: usize,
    /// The guest window the shipped DLLs were allowed to occupy. It never intersects the GPU
    /// virtual reserve.
    pub support_window: SupportWindow,
    pub relocations: RelocationReport,
    pub tls: Option<TlsLayout>,
    /// Every loaded image's TLS layout, indexed by the module's process-wide TLS slot. The title
    /// is one entry, not a special case.
    pub tls_modules: TlsRegistry,
    /// The main thread's TLS block, referenced from the TEB TLS slot array.
    pub main_tls: Option<Region>,
    /// False when the host refused executable code pages or a page had to stay writable.
    pub execute_available: bool,
    pub conflicts: Vec<SharedPage>,
    pub sections: Vec<Region>,
    pub mapped_bytes: u64,
    /// Main-thread instruction window. `LoadedXbox` is deliberately main-thread-only: guest
    /// threads use `ThreadMemory`, so they never share this cache; the shared epoch still
    /// invalidates it if a worker writes code.
    fetch_cache: RefCell<Option<FetchWindow>>,
    /// The executable revision shared with every `ThreadMemory` over the same `GuestSpace`.
    executable_epoch: Arc<AtomicU64>,
}

impl fmt::Debug for LoadedXbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedXbox")
            .field("image_base", &format_args!("0x{:x}", self.image_base))
            .field("entry", &format_args!("0x{:x}", self.entry))
            .field("imports", &self.imports.symbols.len())
            .field("execute_available", &self.execute_available)
            .finish()
    }
}

impl LoadedXbox {
    /// Allocates a guest stack in the unified space and returns the value for `rsp`.
    ///
    /// The initial `RSP` is `top - 0x28`: one return slot plus the 32-byte shadow space that a
    /// Microsoft x64 callee may use, and `RSP % 16 == 8` as at a real function entry. There is
    /// no guard page yet; the region is exactly the pages asked for.
    pub fn allocate_stack(&mut self, pages: u64) -> Result<u64, LoadError> {
        let len = pages
            .max(1)
            .checked_mul(arcane_mem::GUEST_PAGE)
            .ok_or_else(|| LoadError::Plan("the requested stack size overflows".to_owned()))?;
        let region = self.with_space(|space| {
            space.allocate(
                len,
                arcane_mem::GUEST_PAGE,
                Protection::ReadWrite,
                RegionKind::Stack,
                "stack",
            )
        })?;
        let stack_base = region.start + region.len;
        self.with_space(|space| {
            space.write_u64(self.teb + 0x08, stack_base)?;
            space.write_u64(self.teb + 0x10, region.start)
        })?;
        Ok(stack_base - 0x28)
    }

    /// Runs `body` with the shared space locked, mapping a poisoned lock and a space error.
    fn with_space<T>(
        &self,
        body: impl FnOnce(&mut GuestSpace) -> Result<T, SpaceError>,
    ) -> Result<T, LoadError> {
        self.space
            .with(body)
            .map_err(|error| LoadError::Execution(error.to_string()))?
            .map_err(LoadError::Space)
    }

    /// Fetches instruction bytes with the normal checked path. Used for lengths outside the
    /// cache window and for the exact-width fallback at an executable boundary.
    fn fetch_uncached(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let length = out.len();
        let copied = self.space.with(|space| {
            let bytes = space.fetch(address, length)?;
            out.copy_from_slice(bytes);
            Ok::<(), SpaceError>(())
        });
        match copied {
            Ok(Ok(())) => Ok(()),
            _ => Err(CpuError::Memory {
                rip: address,
                length,
            }),
        }
    }

    /// Copies guest bytes out of the unified space. Used by tests and callers that must not keep
    /// a borrow across the space lock.
    pub fn read_guest(&self, address: u64, length: usize) -> Option<Vec<u8>> {
        self.space
            .with(|space| space.read(address, length).ok().map(<[u8]>::to_vec))
            .ok()
            .flatten()
    }

    pub fn read_guest_u32(&self, address: u64) -> Option<u32> {
        let bytes = self.read_guest(address, 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    }

    pub fn read_guest_u64(&self, address: u64) -> Option<u64> {
        let bytes = self.read_guest(address, 8)?;
        Some(u64::from_le_bytes(bytes.try_into().ok()?))
    }

    /// Writes guest bytes inside the unified space. Used for build-specific
    /// compatibility patches; the caller must verify the original bytes first.
    pub fn write_guest(&self, address: u64, bytes: &[u8]) -> Option<()> {
        self.space
            .with(|space| space.write(address, bytes).ok())
            .ok()
            .flatten()
    }

    /// Writes a code patch through a section's guest protection. A `.text`
    /// region is mapped read-execute, so a plain [`Self::write_guest`] is
    /// refused; this temporarily makes the containing section writable and
    /// restores its original protection, even when the write fails. Returns
    /// `None` if the write or the protection restore failed.
    pub fn patch_guest(&self, address: u64, bytes: &[u8]) -> Option<()> {
        let end = address.checked_add(u64::try_from(bytes.len()).ok()?)?;
        let region = self
            .sections
            .iter()
            .find(|region| region.start <= address && end <= region.end())?;
        let (start, len, protection) = (region.start, region.len, region.protection);
        if protection == Protection::ReadWrite {
            return self.write_guest(address, bytes);
        }
        self.space
            .with(|space| {
                space.protect(start, len, Protection::ReadWrite).ok()?;
                let write = space.write(address, bytes);
                let restore = space.protect(start, len, protection);
                (write.is_ok() && restore.is_ok()).then_some(())
            })
            .ok()
            .flatten()
    }

    /// Names the mapped section that contains a guest address. The loader maps only the title, so
    /// an address outside its sections is reported as such rather than attributed to a module.
    pub fn describe_guest_address(&self, address: u64) -> String {
        match self
            .sections
            .iter()
            .find(|section| section.contains(address))
        {
            // Sections of the title and of every loaded support image share this list, so the
            // label is the only honest source of which image an address belongs to.
            Some(section) => format!(
                "image section {} (0x{:x}-0x{:x}, {})",
                section.label,
                section.start,
                section.end(),
                section.protection.label()
            ),
            None => "outside every mapped image section".to_owned(),
        }
    }

    fn hex_bytes(&self, address: u64, length: usize) -> String {
        match self.read_guest(address, length) {
            Some(bytes) => bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(" "),
            None => "unreadable".to_owned(),
        }
    }

    /// Classifies the instruction that ends at `return_address` as a direct `E8` call or an
    /// `FF /2` indirect call, using only guest bytes. `None` means no call encoding ends exactly
    /// at that address, which is what a jump or an unusual entry sequence looks like.
    fn describe_call_site(&self, return_address: u64) -> Option<String> {
        // Longest encoding first: a shorter suffix of a real instruction can otherwise look like
        // a call by accident.
        for length in (2..=8_u64).rev() {
            let Some(start) = return_address.checked_sub(length) else {
                continue;
            };
            let Some(bytes) = self.read_guest(start, usize::try_from(length).ok()?) else {
                continue;
            };
            let mut index = 0_usize;
            while index < bytes.len() && matches!(bytes[index], 0x40..=0x4f) {
                index += 1;
            }
            if index >= bytes.len() {
                continue;
            }
            if bytes[index] == 0xe8 {
                if bytes.len() == index + 5 {
                    let displacement = i32::from_le_bytes([
                        bytes[index + 1],
                        bytes[index + 2],
                        bytes[index + 3],
                        bytes[index + 4],
                    ]);
                    let target = return_address.wrapping_add_signed(i64::from(displacement));
                    return Some(format!(
                        "direct call (E8 rel32) at 0x{start:x} targeting 0x{target:x}"
                    ));
                }
                continue;
            }
            if bytes[index] != 0xff || bytes.len() < index + 2 {
                continue;
            }
            let modrm = bytes[index + 1];
            if (modrm >> 3) & 7 != 2 {
                continue;
            }
            let mode = modrm >> 6;
            let rm = modrm & 7;
            let mut expected = index + 2;
            if mode == 3 {
                // `call r64`.
            } else {
                if rm == 4 {
                    if bytes.len() <= expected {
                        continue;
                    }
                    expected += 1; // SIB
                    if mode == 0 && bytes[expected - 1] & 7 == 5 {
                        expected += 4; // SIB base 5 means a 32-bit displacement.
                    }
                } else if mode == 0 && rm == 5 {
                    expected += 4; // RIP-relative displacement.
                }
                match mode {
                    0 => {}
                    1 => expected += 1,
                    2 => expected += 4,
                    _ => continue,
                }
            }
            if bytes.len() == expected {
                return Some(format!("indirect call (FF /2) at 0x{start:x}"));
            }
        }
        None
    }

    /// A structured report for a guest breakpoint. It reads guest memory only; it never changes
    /// register or memory state, and the CPU has already stopped at the `int3`.
    pub fn render_breakpoint(
        &self,
        rip: u64,
        registers: &GuestState,
        thread: &str,
        stage: &str,
    ) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let rsp = registers.rsp();
        let return_address = self.read_guest_u64(rsp);
        let _ = writeln!(out, "breakpoint: guest int3 (#BP) at 0x{rip:x}");
        let _ = writeln!(
            out,
            "  classification: guest breakpoint; x86 raises #BP and this runtime has no guest IDT or exception model, so execution stops without advancing RIP"
        );
        let _ = writeln!(out, "  thread: {thread}");
        let _ = writeln!(out, "  stage: {stage}");
        let _ = writeln!(out, "  address: {}", self.describe_guest_address(rip));
        let _ = writeln!(
            out,
            "  rip=0x{rip:x} rsp=0x{rsp:x} rflags=0x{:x}",
            registers.rflags
        );
        let names = [
            "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11",
            "r12", "r13", "r14", "r15",
        ];
        for (index, name) in names.iter().enumerate() {
            let _ = write!(out, "  {name}=0x{:x}", registers.registers[index]);
            if index % 4 == 3 {
                out.push('\n');
            }
        }
        if !out.ends_with('\n') {
            out.push('\n');
        }
        let _ = writeln!(
            out,
            "  gs_base=0x{:x} fs_base=0x{:x}",
            registers.gs_base, registers.fs_base
        );
        let _ = writeln!(
            out,
            "  xmm0=0x{:032x} xmm1=0x{:032x}",
            registers.xmm[0], registers.xmm[1]
        );
        for offset in [0_u64, 8, 0x10, 0x18] {
            let value = self.read_guest_u64(rsp.wrapping_add(offset));
            let _ = writeln!(
                out,
                "  stack[rsp+0x{offset:x}] = {}",
                value.map_or_else(|| "unreadable".to_owned(), |value| format!("0x{value:x}"))
            );
        }
        match return_address {
            Some(address) => {
                let _ = writeln!(
                    out,
                    "  caller: return address 0x{address:x} ({})",
                    self.describe_guest_address(address)
                );
                match self.describe_call_site(address) {
                    Some(description) => {
                        let _ = writeln!(out, "  call site: {description}");
                    }
                    None => {
                        let _ = writeln!(
                            out,
                            "  call site: no E8/FF /2 call encoding ends at the return address (entered by a jump or a non-standard call sequence)"
                        );
                    }
                }
            }
            None => {
                let _ = writeln!(out, "  caller: the return address at [rsp] is unreadable");
            }
        }
        let _ = writeln!(
            out,
            "  preceding bytes: {}",
            self.hex_bytes(rip.saturating_sub(16), 16)
        );
        let _ = writeln!(out, "  instruction bytes: {}", self.hex_bytes(rip, 16));
        if self.read_guest(rip, 2).as_deref() == Some(&[0xcc, 0xc3]) {
            let _ = writeln!(
                out,
                "  destination: a two-byte int3; ret leaf, which is a deliberately unreachable trap rather than a function that returns"
            );
        }
        out
    }

    /// A snapshot of the unified space's committed memory and allocator health. Returns `None`
    /// only if the shared-space lock is poisoned.
    pub fn diagnostics(&self) -> Option<arcane_mem::SpaceDiagnostics> {
        self.space.with(|space| space.diagnostics()).ok()
    }

    /// Formats one guest memory snapshot line for the CLI. Shared by `xbox-load` and
    /// `xbox-start` so both commands report the same fields and units.
    pub fn memory_line(&self) -> Option<String> {
        let diagnostics = self.diagnostics()?;
        Some(format!(
            "memory: reserved={} committed={} writable={} regions={} free={} largest_free={} fragmentation={}.{:02}%",
            diagnostics.memory.reserved_bytes,
            diagnostics.memory.committed_bytes,
            diagnostics.memory.writable_bytes,
            diagnostics.regions,
            diagnostics.free_bytes,
            diagnostics.largest_free,
            diagnostics.fragmentation_basis_points / 100,
            diagnostics.fragmentation_basis_points % 100
        ))
    }

    /// Runs every loaded module's TLS callbacks with `DLL_PROCESS_ATTACH`, in load order, before
    /// the title's entry point: support images first (dependencies before dependants), then the
    /// title.
    ///
    /// Each callback is entered as Microsoft x64 code with `RCX` its own module's image base,
    /// `RDX` the reason and `R8` zero, on a 16-byte aligned stack with the shadow space available.
    /// A one-instruction `hlt` page stands in for the return address, so a callback's `ret` ends
    /// it instead of running into whatever follows the stack. Host imports bound by
    /// [`Self::imports`] must already be registered with `interpreter` or a callback that calls
    /// one stops with the usual unbound-token fault.
    pub fn run_tls_callbacks(
        &mut self,
        interpreter: &mut Interpreter,
        stack_top: u64,
    ) -> Result<Vec<TlsCallbackRun>, LoadError> {
        let callbacks = self.tls_modules.callbacks();
        if callbacks.is_empty() {
            return Ok(Vec::new());
        }
        // `execute_state` derives the guest GS base from the interpreter, not from GuestState.
        // Set it here so the loader's callback contract (gs:[0x58] is the real TEB) holds for
        // every caller, not only the CLI that configured it separately.
        interpreter.set_gs_base(self.teb);
        let sentinel = self.with_space(|space| {
            space.allocate(
                arcane_mem::GUEST_PAGE,
                arcane_mem::GUEST_PAGE,
                Protection::ReadWrite,
                RegionKind::Stub,
                "tls callback return",
            )
        })?;
        self.with_space(|space| space.write(sentinel.start, &[0xf4]))?;
        let protected = self
            .space
            .with(|space| space.protect(sentinel.start, sentinel.len, Protection::ReadExecute))
            .map_err(|error| LoadError::Execution(error.to_string()))?;
        if let Err(error) = protected {
            self.unmap_quietly(sentinel.start);
            return Err(LoadError::Execution(format!(
                "the host refused an executable page for TLS callbacks: {error}"
            )));
        }
        let mut runs = Vec::with_capacity(callbacks.len());
        for (image_base, address) in callbacks {
            if !self.executable_at(address) {
                self.unmap_quietly(sentinel.start);
                return Err(LoadError::Execution(format!(
                    "TLS callback 0x{address:x} is not in an executable guest region"
                )));
            }
            let entry_rsp = match (stack_top & !0xf)
                .checked_sub(0x40)
                .and_then(|value| value.checked_sub(8))
            {
                Some(rsp) => rsp,
                None => {
                    self.unmap_quietly(sentinel.start);
                    return Err(LoadError::Execution(
                        "the TLS callback stack overflows".to_owned(),
                    ));
                }
            };
            if let Err(error) =
                self.with_space(|space| space.write(entry_rsp, &sentinel.start.to_le_bytes()))
            {
                self.unmap_quietly(sentinel.start);
                return Err(error);
            }
            let mut state = GuestState::at(address);
            state.registers[GuestState::RCX] = image_base;
            state.registers[GuestState::RDX] = u64::from(DLL_PROCESS_ATTACH);
            state.registers[GuestState::R8] = 0;
            state.registers[GuestState::RSP] = entry_rsp;
            state.gs_base = self.teb;
            match interpreter.execute_state(self, state) {
                Ok(run) => runs.push(TlsCallbackRun {
                    address,
                    instructions: run.instructions,
                    rax: run.state.rax(),
                }),
                Err(error) => {
                    self.unmap_quietly(sentinel.start);
                    return Err(LoadError::Execution(format!(
                        "TLS callback 0x{address:x} stopped: {error}"
                    )));
                }
            }
        }
        self.unmap_quietly(sentinel.start);
        Ok(runs)
    }

    fn unmap_quietly(&self, address: u64) {
        let _ = self.space.with(|space| space.unmap(address));
    }

    /// True when the title and every support image it loaded have every import bound. A support
    /// image with an unresolved import is a real blocker: its code would fault on that call even
    /// though the title's own table looks complete.
    pub fn all_imports_resolved(&self) -> bool {
        self.imports.all_resolved() && self.support.all_resolved()
    }

    /// Unresolved imports across the title and every loaded support image.
    pub fn unresolved_imports(&self) -> usize {
        self.imports.unresolved + self.support.unresolved()
    }

    /// Whether the interpreter can start: the entry lies in a guest-executable region and every
    /// import has a host implementation. This is distinct from `execute_available`, which says
    /// whether the *host* granted PROT_EXEC for a future JIT. The interpreter reads guest code
    /// through `Memory::fetch`, so it can run a code region whose host page had to stay writable
    /// for a data neighbour; a JIT cannot.
    pub fn startable(&self) -> bool {
        self.entry_executable() && self.all_imports_resolved()
    }

    /// Whether an address is inside a region the guest may fetch instructions from.
    pub fn executable_at(&self, address: u64) -> bool {
        self.sections
            .iter()
            .find(|region| region.contains(address))
            .is_some_and(|region| region.protection == Protection::ReadExecute)
    }

    /// Whether the entry address is inside a region the guest may fetch instructions from.
    pub fn entry_executable(&self) -> bool {
        self.executable_at(self.entry)
    }

    pub fn render(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "loaded image: base 0x{:x} (preferred 0x{:x}), entry 0x{:x}, image 0x{:x}",
            self.image_base, self.preferred_base, self.entry, self.image_size
        );
        if !self.support.images.is_empty() {
            let _ = writeln!(
                out,
                "support window: 0x{:x}-0x{:x} (after the GPU virtual reserve)",
                self.support_window.start, self.support_window.end
            );
        }
        let _ = writeln!(
            out,
            "mapped {} section byte(s) into a {} byte space",
            self.mapped_bytes,
            self.space.with(|space| space.len()).unwrap_or(0)
        );
        for section in &self.sections {
            let _ = writeln!(
                out,
                "  {} 0x{:x}-0x{:x} {}",
                section.label,
                section.start,
                section.end(),
                section.protection.label()
            );
        }
        out.push_str(&self.relocations.render());
        if self.main_exports > 0 {
            let _ = writeln!(out, "title exports: {}", self.main_exports);
        }
        out.push_str(&self.imports.render());
        out.push_str(&self.support.render());
        if let Some(tls) = &self.tls {
            let _ = writeln!(out, "{}", tls.render());
        } else {
            let _ = writeln!(out, "tls: none");
        }
        for conflict in &self.conflicts {
            let _ = writeln!(
                out,
                "  host page conflict at 0x{:x}: {}",
                conflict.host_page,
                conflict.regions.join(", ")
            );
        }
        let _ = writeln!(
            out,
            "host execution: {}",
            if self.execute_available {
                "granted"
            } else {
                "UNAVAILABLE (host refused PROT_EXEC or a page had to stay writable)"
            }
        );
        let _ = writeln!(
            out,
            "startable: {}",
            if self.startable() {
                "yes"
            } else {
                "no (unresolved imports in the title or a support image, or the entry is not in an RX guest region)"
            }
        );
        out
    }
}

impl Memory for LoadedXbox {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let length = out.len();
        let copied = self.space.with(|space| {
            let bytes = space.read(address, length)?;
            out.copy_from_slice(bytes);
            Ok::<(), SpaceError>(())
        });
        match copied {
            Ok(Ok(())) => Ok(()),
            other => {
                if std::env::var_os("ARCANE_TRACE").is_some() {
                    let region = self.space.with(|space| {
                        space.region_at(address).map(|region| {
                            format!("{} 0x{:x}+0x{:x}", region.label, region.start, region.len)
                        })
                    });
                    eprintln!(
                        "[MEMFAIL] read 0x{address:x} len={length} region={region:?} error={other:?}"
                    );
                }
                Err(CpuError::Memory {
                    rip: address,
                    length,
                })
            }
        }
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        let length = bytes.len();
        watch_write(address, bytes);
        let written = self.space.with(|space| space.write(address, bytes));
        match written {
            Ok(Ok(())) => Ok(()),
            _ => Err(CpuError::Memory {
                rip: address,
                length,
            }),
        }
    }

    fn fetch(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let length = out.len();
        // A zero-width fetch still validates its address; it must not become a free success just
        // because there are no bytes to cache.
        if length == 0 {
            return self.fetch_uncached(address, out);
        }
        if length <= FETCH_WINDOW {
            let epoch = self.executable_epoch.load(Ordering::Acquire);
            if let Some(window) = self.fetch_cache.borrow().as_ref() {
                if window.epoch == epoch {
                    if let Some(offset) = address
                        .checked_sub(window.start)
                        .and_then(|offset| usize::try_from(offset).ok())
                    {
                        if offset
                            .checked_add(length)
                            .is_some_and(|end| end <= FETCH_WINDOW)
                        {
                            out.copy_from_slice(&window.bytes[offset..offset + length]);
                            // A write can land between the epoch load and the copy. Re-read the
                            // epoch after copying so a completed write is never hidden by a
                            // stale hit; a write that lands after this check happens after this
                            // read and will invalidate the next one.
                            if self.executable_epoch.load(Ordering::Acquire) == epoch {
                                return Ok(());
                            }
                        }
                    }
                }
            }

            let mut window = [0_u8; FETCH_WINDOW];
            let fetched = self.space.with(|space| {
                if let Ok(bytes) = space.fetch(address, FETCH_WINDOW) {
                    window.copy_from_slice(bytes);
                    true
                } else {
                    // A 64-byte read can cross the end of an executable region even though the
                    // instruction itself fits. Preserve the exact-width fallback and don't cache
                    // the partial read.
                    false
                }
            });
            return match fetched {
                Ok(true) => {
                    out.copy_from_slice(&window[..length]);
                    *self.fetch_cache.borrow_mut() = Some(FetchWindow {
                        epoch,
                        start: address,
                        bytes: window,
                    });
                    Ok(())
                }
                Ok(false) => self.fetch_uncached(address, out),
                Err(_) => Err(CpuError::Memory {
                    rip: address,
                    length,
                }),
            };
        }
        self.fetch_uncached(address, out)
    }

    fn executable_epoch_handle(&self) -> Option<Arc<AtomicU64>> {
        Some(Arc::clone(&self.executable_epoch))
    }

    fn shared_space(&self) -> Option<Arc<SharedSpace>> {
        Some(Arc::clone(&self.space))
    }
}

/// Reads a PE from `path`, plans it and loads it.
pub fn load_path(path: &Path, options: LoadOptions) -> Result<LoadedXbox, LoadError> {
    let file = arcane_mem::MappedFile::open(path)
        .map_err(|error| LoadError::Io(format!("cannot read {}: {error}", path.display())))?;
    let bytes = file.as_slice();
    let image = xbox_detect::pe::read_bytes(bytes)
        .map_err(|error| LoadError::Io(error.to_string()))?
        .ok_or_else(|| LoadError::Plan(format!("{} is not a PE image", path.display())))?;
    let plan =
        xbox_detect::memory::plan(&image).map_err(|error| LoadError::Plan(error.to_string()))?;
    load_with_file(bytes, Some(&file), &image, &plan, options)
}

/// Maps, relocates, binds and protects an image whose plan has already been validated.
pub fn load(
    bytes: &[u8],
    image: &pe::Image,
    plan: &MemoryPlan,
    options: LoadOptions,
) -> Result<LoadedXbox, LoadError> {
    load_with_file(bytes, None, image, plan, options)
}

fn load_with_file(
    bytes: &[u8],
    file: Option<&arcane_mem::MappedFile>,
    image: &pe::Image,
    plan: &MemoryPlan,
    options: LoadOptions,
) -> Result<LoadedXbox, LoadError> {
    let view = PeView::new(bytes, image);
    let reserved = plan
        .reservation_size
        .checked_add(EXTRA_SPACE)
        .and_then(|size| size.checked_add(DEFAULT_GDK_HEAP))
        .and_then(|size| size.checked_add(GPU_VIRTUAL_RESERVE))
        .and_then(|size| size.checked_add(SUPPORT_RESERVE))
        .ok_or_else(|| LoadError::Plan("the reservation overflows".to_owned()))?;
    let requested_base = options.image_base.unwrap_or(plan.image_base);
    let mut space = GuestSpace::reserve(requested_base, reserved)?;
    let actual_base = space.base();
    // The support window starts where the GPU reserve ends, so loading a DLL can never fragment
    // the 48 GiB the D3D12 startup contract asks to keep free.
    let support_window = SupportWindow {
        start: actual_base
            .checked_add(plan.reservation_size)
            .and_then(|value| value.checked_add(EXTRA_SPACE))
            .and_then(|value| value.checked_add(DEFAULT_GDK_HEAP))
            .and_then(|value| value.checked_add(GPU_VIRTUAL_RESERVE))
            .ok_or_else(|| LoadError::Plan("the support window overflows".to_owned()))?,
        end: actual_base
            .checked_add(reserved)
            .ok_or_else(|| LoadError::Plan("the support window overflows".to_owned()))?,
    };

    // Every section is writable while the loader installs bytes and patches addresses.
    let mut mapped_sections = Vec::with_capacity(plan.regions.len());
    let mut mapped_bytes = 0_u64;
    let mut stream = SectionStream::new();
    for region in &plan.regions {
        let len = region.end - region.start;
        let file_range = match (region.file_offset, region.file_size) {
            (Some(offset), size) if size > 0 => {
                let start = usize::try_from(offset)
                    .map_err(|_| LoadError::Plan("a file offset is too large".to_owned()))?;
                let size = usize::try_from(size)
                    .map_err(|_| LoadError::Plan("a region file size is too large".to_owned()))?;
                if view.slice(start, size).is_none() {
                    return Err(LoadError::Plan(format!(
                        "region {} reads past the image file",
                        region.name
                    )));
                }
                Some((start, size))
            }
            _ => None,
        };
        let offset = region.start.checked_sub(plan.image_base).ok_or_else(|| {
            LoadError::Plan(format!(
                "region {} starts below the image base",
                region.name
            ))
        })?;
        let guest = actual_base.checked_add(offset).ok_or_else(|| {
            LoadError::Plan(format!(
                "region {} overflows the guest address",
                region.name
            ))
        })?;
        let mapped = space.map(
            guest,
            len,
            Protection::ReadWrite,
            RegionKind::Image,
            &region.name,
            None,
        )?;
        if let Some((file_offset, file_size)) = file_range {
            if let Some(file) = file {
                stream
                    .copy(file, file_offset, file_size, &mut space, guest)
                    .map_err(|error| match error {
                        StreamError::Io(error) => {
                            LoadError::Io(format!("cannot read region {}: {error}", region.name))
                        }
                        StreamError::Space(error) => LoadError::Space(error),
                    })?;
            } else {
                let content = view.slice(file_offset, file_size).ok_or_else(|| {
                    LoadError::Plan(format!("region {} reads past the image file", region.name))
                })?;
                space.write(guest, content)?;
            }
            mapped_bytes += file_size as u64;
        }
        mapped_sections.push(mapped);
    }

    let relocations = relocations::apply(
        &view,
        actual_base,
        plan.image_base,
        &mut space,
        RelocationOptions {
            allow_unsupported: options.allow_unsupported_relocations,
        },
    )?;

    // The title's own export table is indexed first: a shipped DLL may import back from the
    // image that loaded it. A directory that names no module is reported by count but cannot be
    // addressed by name.
    let mut exports = ExportIndex::default();
    let export_table = exports::parse(&view)?;
    let main_exports = export_table.entries.len();
    if let Some(module) = export_table.module_name.clone() {
        exports.insert(&module, "title image", actual_base, export_table);
    }

    // TLS is process-wide: the title takes the first index, and every support image with a TLS
    // directory takes the next one. Callback order is not index order: `TlsRegistry::callbacks`
    // runs every shipped DLL before the title, as Windows does.
    let mut tls_modules = TlsRegistry::new();
    let title_tls =
        tls_modules.install_title(&view, plan.image_base, actual_base, &mut space, "title")?;

    // Map the DLLs that ship beside the title into this same space. They must be present before
    // the title's IAT is written, because a shipped export is what an import binds to.
    let support = support::load_with_stream(
        &mut space,
        &mut exports,
        &image.imports,
        &SupportOptions {
            search: options.support_search.clone(),
            max_images: 0,
            window: Some(support_window),
            install_tls: options.support_tls,
        },
        options.probe_unresolved,
        &mut tls_modules,
        &mut stream,
    );

    // Count every import before mapping the stub page. The title can declare hundreds of imports;
    // a fixed page would fail after 256 tokens once providers cover more of the table.
    let stub_bytes = imports::stub_bytes(&view)?.max(0x1000);
    let stubs = space.allocate(
        stub_bytes,
        0x1000,
        Protection::Read,
        RegionKind::Stub,
        "import stubs",
    )?;
    let imports = imports::bind(
        &view,
        actual_base,
        stubs.start,
        stubs.len,
        &mut space,
        ImportOptions {
            probe_unresolved: options.probe_unresolved,
        },
        Some(&exports),
    )?;

    let tls = title_tls.and_then(|index| tls_modules.layout(index).cloned());

    // The GDK heap is part of this space from the start: a pointer XMemVirtualAlloc returns is
    // an address the CPU and every guest thread can read and write like any other guest page.
    // XMemVirtualAlloc exposes 64 KiB allocation granularity. Reserve the heap on that boundary
    // so every returned pointer, not just every offset, meets the contract. The reservation is
    // lazy: host pages are committed only when the guest first touches them, so a large heap
    // bound costs address space, not resident memory, until it is used.
    let heap = space.allocate_lazy(
        DEFAULT_GDK_HEAP,
        crate::gdk::ALLOCATION_GRANULARITY,
        Protection::ReadWrite,
        RegionKind::Heap,
        "gdk heap",
    )?;

    // Windows x64 code uses GS for its TEB. The TEB starts with NT_TIB: self at 0x30,
    // stack base at 0x08 and stack limit at 0x10. The stack fields are filled when the runtime
    // allocates the entry stack, so a callback that reads them sees the real stack.
    let teb = space.allocate(
        0x1000,
        0x1000,
        Protection::ReadWrite,
        RegionKind::Custom,
        "teb",
    )?;
    space.write_u64(teb.start + 0x30, teb.start)?;

    // NT_TIB's ThreadLocalStoragePointer is at TEB+0x58 on x64. It points at an array indexed by
    // the process TLS index. Allocate the array and a block for every installed module here;
    // otherwise a static initializer reading gs:[0x58] dereferences NULL or reads another
    // module's block. The array is 0x800 bytes; the TLS registry caps installed modules at 64
    // (512 bytes of slots), so the array has headroom for the cap.
    let main_tls_blocks = if tls_modules.is_empty() {
        Vec::new()
    } else {
        let blocks = tls_modules.new_thread_blocks(&mut space, "main tls block")?;
        let slots = space.allocate(
            0x800,
            8,
            Protection::ReadWrite,
            RegionKind::Tls,
            "teb tls slots",
        )?;
        space.write_u64(teb.start + 0x58, slots.start)?;
        tls_modules.write_slots(&mut space, &slots, &blocks)?;
        blocks
    };
    let main_tls = title_tls.and_then(|index| main_tls_blocks.get(index).cloned());

    // The image's own protections are applied last, now that nothing else writes to it.
    let mut execute_available = true;
    for (region, planned) in mapped_sections.iter().zip(plan.regions.iter()) {
        let protection = match planned.protection {
            PlanProtection::ReadOnly => Protection::Read,
            PlanProtection::ReadWrite => Protection::ReadWrite,
            PlanProtection::ReadExecute => Protection::ReadExecute,
        };
        match space.protect(region.start, region.len, protection) {
            Ok(()) => {}
            // macOS can refuse PROT_EXEC on an anonymous mapping. The image stays loadable and
            // the report says execution is unavailable; it never claims otherwise.
            Err(SpaceError::Host(_)) if protection == Protection::ReadExecute => {
                space.protect(region.start, region.len, Protection::Read)?;
                execute_available = false;
            }
            Err(error) => return Err(LoadError::Space(error)),
        }
    }

    let conflicts = space.conflicts().to_vec();
    if !conflicts.is_empty() {
        execute_available = false;
    }
    // The list now reports the protections actually applied, not the temporary RW mapping.
    let sections: Vec<Region> = space
        .regions()
        .iter()
        .filter(|region| region.kind == RegionKind::Image)
        .cloned()
        .collect();

    Ok(LoadedXbox {
        entry: actual_base
            .checked_add(plan.entry.checked_sub(plan.image_base).ok_or_else(|| {
                LoadError::Plan("the entry point is below the image base".to_owned())
            })?)
            .ok_or_else(|| LoadError::Plan("the entry point overflows".to_owned()))?,
        image_base: actual_base,
        preferred_base: plan.image_base,
        image_size: plan.image_size,
        imports,
        support,
        exports: std::sync::Arc::new(exports),
        main_exports,
        support_window,
        relocations,
        tls,
        tls_modules,
        main_tls,
        execute_available,
        conflicts,
        sections,
        mapped_bytes,
        fetch_cache: RefCell::new(None),
        executable_epoch: space.epoch_handle(),
        space: Arc::new(SharedSpace::new(space)),
        heap,
        teb: teb.start,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use arcane_cpu::Interpreter;
    use std::sync::{Mutex, MutexGuard};

    /// Tests map images at the same fixed guest base; two at once would race for the address
    /// range, so they take this lock. A panicking test must not poison it for the others.
    pub(crate) static SPACE_LOCK: Mutex<()> = Mutex::new(());

    fn space_guard() -> MutexGuard<'static, ()> {
        SPACE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    const BASE: u64 = 0x1_4000_0000;

    /// The fixture's preferred image base, for tests in sibling modules that patch fixture bytes.
    pub(crate) fn fixture_base() -> u64 {
        BASE
    }

    fn put16(bytes: &mut [u8], at: usize, value: u16) {
        bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    /// A complete PE32+ fixture: `.text`, `.data` with an IAT, imports, a DIR64 relocation and a
    /// TLS directory, laid out the way a real image lays them out.
    pub(crate) fn fixture() -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x1600];
        put(&mut bytes, 0, b"MZ");
        put32(&mut bytes, 0x3C, 0x80);
        put(&mut bytes, 0x80, b"PE\0\0");
        put16(&mut bytes, 0x84, 0x8664);
        put16(&mut bytes, 0x86, 3);
        put16(&mut bytes, 0x94, 0xF0);
        let optional = 0x98;
        put16(&mut bytes, optional, 0x20B);
        put32(&mut bytes, optional + 16, 0x1000);
        put64(&mut bytes, optional + 24, BASE);
        put32(&mut bytes, optional + 56, 0x4000);
        put32(&mut bytes, optional + 60, 0x200);
        put16(&mut bytes, optional + 68, 3);
        put32(&mut bytes, optional + 108, 16);
        // Directories: import (1), base relocations (5), TLS (9).
        put32(&mut bytes, optional + 112 + 8, 0x2200);
        put32(&mut bytes, optional + 112 + 12, 80);
        put32(&mut bytes, optional + 112 + 40, 0x3000);
        put32(&mut bytes, optional + 112 + 44, 12);
        put32(&mut bytes, optional + 112 + 72, 0x2300);
        put32(&mut bytes, optional + 112 + 76, 40);

        let table = optional + 0xF0;
        let section = |bytes: &mut [u8],
                       at: usize,
                       name: &[u8],
                       size: u32,
                       rva: u32,
                       raw: u32,
                       characteristics: u32| {
            put(bytes, at, name);
            put32(bytes, at + 8, size);
            put32(bytes, at + 12, rva);
            put32(bytes, at + 16, size);
            put32(bytes, at + 20, raw);
            put32(bytes, at + 36, characteristics);
        };
        section(
            &mut bytes,
            table,
            b".text",
            0x100,
            0x1000,
            0x200,
            0x6000_0020,
        );
        section(
            &mut bytes,
            table + 40,
            b".data",
            0x1000,
            0x2000,
            0x400,
            0xC000_0040,
        );
        section(
            &mut bytes,
            table + 80,
            b".reloc",
            0x200,
            0x3000,
            0x1400,
            0x4200_0040,
        );

        // .text: mov eax, 9; hlt
        put(&mut bytes, 0x200, &[0xb8, 9, 0, 0, 0, 0xf4]);

        // .data: IAT at RVA 0x2000 (three slots), relocation target at 0x2108, TLS index at 0x2100.
        // Import descriptors at 0x2200, lookup tables at 0x2240, names at 0x2400.
        let desc = 0x600; // raw offset of RVA 0x2200
        for (index, (module, lookup, name, thunk)) in [
            (0x2380_u32, 0x2240_u32, 0x2400_u32, 0x2000_u32),
            (0x23A0, 0x2260, 0x2440, 0x2008),
            (0x23C0, 0x2280, 0x2460, 0x2010),
        ]
        .iter()
        .enumerate()
        {
            let at = desc + index * 20;
            put32(&mut bytes, at, *lookup);
            put32(&mut bytes, at + 12, *module);
            put32(&mut bytes, at + 16, *thunk);
            put32(&mut bytes, 0x640 + index * 0x20, *name);
        }
        put(&mut bytes, 0x780, b"xgameruntime.dll\0");
        put(&mut bytes, 0x7A0, b"xmem.dll\0");
        put(&mut bytes, 0x7C0, b"kernel32.dll\0");
        put(&mut bytes, 0x800, b"\0\0XGameRuntimeInitialize\0");
        put(&mut bytes, 0x840, b"\0\0XMemVirtualAlloc\0");
        put(&mut bytes, 0x860, b"\0\0Sleep\0");
        // The DIR64 target, pointing at .text.
        put64(&mut bytes, 0x508, BASE + 0x1000);
        // TLS directory at RVA 0x2300 (raw 0x700): template at RVA 0x2500 (raw 0x900).
        put64(&mut bytes, 0x700, BASE + 0x2500);
        put64(&mut bytes, 0x708, BASE + 0x2508);
        put64(&mut bytes, 0x710, BASE + 0x2100);
        put64(&mut bytes, 0x718, 0);
        put32(&mut bytes, 0x720, 4);
        put(&mut bytes, 0x900, b"TLSDATA!");
        // .reloc at RVA 0x3000 (raw 0x1400): one DIR64 at page offset 0x108, then padding.
        put32(&mut bytes, 0x1400, 0x2000);
        put32(&mut bytes, 0x1404, 12);
        put16(&mut bytes, 0x1408, (10 << 12) | 0x108);
        put16(&mut bytes, 0x140A, 0);
        bytes
    }

    pub(crate) fn write_fixture() -> (std::path::PathBuf, Vec<u8>) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!("arcane-loader-{stamp}"));
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join("game_scarlett_master.exe");
        let bytes = fixture();
        std::fs::write(&path, &bytes).expect("write");
        (path, bytes)
    }

    #[test]
    fn support_images_live_outside_the_gpu_virtual_reserve() {
        let _guard = space_guard();
        let (path, _bytes) = write_fixture();
        let loaded = load_path(&path, LoadOptions::default()).expect("load");
        let window = loaded.support_window;
        let reserve_end = window.start;
        let reserve_start = reserve_end - GPU_VIRTUAL_RESERVE;
        assert_eq!(
            window.end - window.start,
            SUPPORT_RESERVE,
            "the support window is exactly its own reservation"
        );
        assert!(
            window.start > loaded.image_base + loaded.image_size,
            "the window is beyond the title image"
        );
        // Nothing at all may be mapped inside the 48 GiB the two 24 GiB D3D12 reservations need.
        let inside: Vec<String> = loaded
            .space
            .with(|space| {
                space
                    .regions()
                    .iter()
                    .filter(|region| region.start < reserve_end && region.end() > reserve_start)
                    .map(|region| region.label.clone())
                    .collect()
            })
            .expect("space");
        assert!(
            inside.is_empty(),
            "regions fragment the GPU reserve: {inside:?}"
        );
        for image in &loaded.support.images {
            assert!(
                window.contains(image.guest_base, image.image_size),
                "{} at 0x{:x} is outside the support window",
                image.module,
                image.guest_base
            );
        }
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn partial_import_writes_a_token_but_does_not_resolve_the_image() {
        let _guard = space_guard();
        let (path, mut bytes) = write_fixture();
        // Replace the fixture's complete `XMemVirtualAlloc` import name with a partial
        // `XMemAlloc` name. The loader must install its host token but keep the image unresolved.
        bytes[0x842..0x84c].copy_from_slice(b"XMemAlloc\0");
        std::fs::write(&path, &bytes).expect("rewrite fixture");
        let loaded = load_path(&path, LoadOptions::default()).expect("load");
        assert_eq!(loaded.imports.bound, 2, "{}", loaded.imports.render());
        assert_eq!(loaded.imports.partial, 1, "{}", loaded.imports.render());
        assert_eq!(loaded.imports.unresolved, 0);
        assert!(!loaded.imports.all_resolved());
        assert!(!loaded.startable());
        assert_ne!(
            loaded.read_guest_u64(BASE + 0x2008).expect("partial iat"),
            0,
            "a partial handler still needs a guest-call token"
        );
        assert!(loaded
            .imports
            .render()
            .contains("xmem.dll!XMemAlloc -> slot"));
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn loads_relocates_binds_and_installs_tls() {
        let _guard = space_guard();
        let (path, _bytes) = write_fixture();
        let loaded = load_path(&path, LoadOptions::default()).expect("load");
        assert_eq!(loaded.image_base, BASE);
        assert_eq!(loaded.entry, BASE + 0x1000);
        assert_eq!(loaded.relocations.dir64, 1);
        assert_eq!(loaded.imports.bound, 3, "{}", loaded.imports.render());
        assert_eq!(loaded.imports.unresolved, 0);
        assert!(loaded
            .imports
            .render()
            .contains("kernel32.dll!Sleep -> slot 0x"));
        let text = loaded
            .sections
            .iter()
            .find(|section| section.label == ".text")
            .expect("text section");
        assert_eq!(text.protection, Protection::ReadExecute);
        let tls = loaded.tls.as_ref().expect("tls");
        assert_eq!(tls.template_len, 8);
        assert_eq!(
            loaded
                .read_guest(tls.template.start, 8)
                .expect("template")
                .as_slice(),
            b"TLSDATA!"
        );
        assert_eq!(loaded.read_guest_u32(BASE + 0x2100).expect("index"), 0);
        let slots = loaded
            .read_guest_u64(loaded.teb + 0x58)
            .expect("teb tls array");
        assert_ne!(slots, 0, "the TEB must point at a TLS slot array");
        assert_eq!(
            loaded
                .read_guest_u64(slots + u64::from(tls.index) * 8)
                .expect("main tls block"),
            loaded.main_tls.as_ref().expect("main tls").start
        );
        // The relocated pointer still points at .text and the IAT slot is a token, not zero.
        assert_eq!(
            loaded.read_guest_u64(BASE + 0x2108).expect("relocated"),
            BASE + 0x1000
        );
        assert_ne!(loaded.read_guest_u64(BASE + 0x2000).expect("iat"), 0);
        // kernel32!Sleep is a supported thread export, so its slot is now a token too.
        assert_ne!(
            loaded.read_guest_u64(BASE + 0x2010).expect("kernel32 iat"),
            0
        );
        assert!(loaded.imports.all_resolved(), "every import is bound");
        // On a host whose pages are larger than guest pages, .text and .data can share a page and
        // host execution can be unavailable; the interpreter can still start because the guest
        // entry is in an RX region and every import is bound.
        assert!(loaded.entry_executable());
        assert!(loaded.startable());
        assert!(loaded
            .render()
            .contains("imports: 3 bound (0 to support-image exports), 0 partial, 0 unresolved"));
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn read_and_fetch_copy_into_the_callers_slice() {
        let _guard = space_guard();
        let (path, _bytes) = write_fixture();
        let loaded = load_path(&path, LoadOptions::default()).expect("load");

        let mut code = [0_u8; 6];
        loaded.fetch(BASE + 0x1000, &mut code).expect("fetch text");
        assert_eq!(code, [0xb8, 9, 0, 0, 0, 0xf4]);

        let mut data = [0_u8; 4];
        loaded.read(BASE + 0x2000, &mut data).expect("read data");
        assert_ne!(data, [0, 0, 0, 0], "the bound IAT token is visible");
        assert!(
            loaded.fetch(BASE + 0x2000, &mut data).is_err(),
            "data is readable but not executable"
        );

        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn sequential_fetches_use_the_cached_window_and_match_direct_reads() {
        let _guard = space_guard();
        let (path, _bytes) = write_fixture();
        let loaded = load_path(&path, LoadOptions::default()).expect("load");

        let mut first = [0_u8; 6];
        loaded
            .fetch(BASE + 0x1000, &mut first)
            .expect("first fetch");
        assert!(
            loaded.fetch_cache.borrow().is_some(),
            "a full window is cached"
        );
        let mut second = [0_u8; 6];
        loaded
            .fetch(BASE + 0x1002, &mut second)
            .expect("cached fetch");
        let direct = loaded.read_guest(BASE + 0x1002, 6).expect("direct read");
        assert_eq!(second.as_slice(), direct.as_slice());
        assert_eq!(&first[2..], &second[..4]);

        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn a_zero_width_fetch_still_validates_its_address() {
        let _guard = space_guard();
        let (path, _bytes) = write_fixture();
        let loaded = load_path(&path, LoadOptions::default()).expect("load");

        let mut empty = [];
        loaded
            .fetch(BASE + 0x1000, &mut empty)
            .expect("in-range zero-width fetch");
        assert!(
            loaded.fetch(0, &mut empty).is_err(),
            "an out-of-range zero-width fetch must still fail"
        );

        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn a_guest_thread_code_write_invalidates_the_cached_instruction_window() {
        use crate::threads::ThreadMemory;

        let _guard = space_guard();
        let (path, _bytes) = write_fixture();
        let loaded = load_path(&path, LoadOptions::default()).expect("load");
        let text = loaded
            .sections
            .iter()
            .find(|section| section.label == ".text")
            .expect("text section");
        let address = text.start;

        let mut before = [0_u8; 4];
        loaded.fetch(address, &mut before).expect("warm cache");
        let loaded_epoch = loaded
            .executable_epoch_handle()
            .expect("loaded memory exposes an epoch");
        let loaded_epoch_before = loaded_epoch.load(Ordering::Acquire);
        loaded
            .space
            .with(|space| space.protect(address, text.len, Protection::ReadWrite))
            .expect("space")
            .expect("make code writable");
        let mut memory = ThreadMemory(Arc::clone(&loaded.space));
        let thread_epoch = memory
            .executable_epoch_handle()
            .expect("thread memory exposes an epoch");
        assert!(Arc::ptr_eq(&loaded_epoch, &thread_epoch));
        memory.write(address, &[0x90]).expect("thread code write");
        assert!(loaded_epoch.load(Ordering::Acquire) > loaded_epoch_before);
        assert_eq!(
            loaded_epoch.load(Ordering::Acquire),
            thread_epoch.load(Ordering::Acquire)
        );
        loaded
            .space
            .with(|space| space.protect(address, text.len, Protection::ReadExecute))
            .expect("space")
            .expect("restore execute");

        let mut after = [0_u8; 4];
        loaded.fetch(address, &mut after).expect("refetch");
        assert_eq!(
            after[0], 0x90,
            "the main-thread cache sees a guest-thread code write"
        );
        assert_eq!(&after[1..], &before[1..]);

        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn a_code_patch_invalidates_the_cached_instruction_window() {
        let _guard = space_guard();
        let (path, _bytes) = write_fixture();
        let loaded = load_path(&path, LoadOptions::default()).expect("load");

        let mut before = [0_u8; 4];
        loaded.fetch(BASE + 0x1000, &mut before).expect("fetch");
        loaded
            .patch_guest(BASE + 0x1000, &[0x90])
            .expect("patch text");
        let mut after = [0_u8; 4];
        loaded.fetch(BASE + 0x1000, &mut after).expect("refetch");
        assert_eq!(after[0], 0x90, "the next fetch sees the patched byte");
        assert_eq!(&after[1..], &before[1..]);

        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn a_fetch_at_the_executable_boundary_falls_back_to_the_exact_width() {
        let _guard = space_guard();
        let (path, _bytes) = write_fixture();
        let loaded = load_path(&path, LoadOptions::default()).expect("load");
        let text = loaded
            .sections
            .iter()
            .find(|section| section.label == ".text")
            .expect("text section");
        let address = text.end() - 2;

        let mut bytes = [0_u8; 2];
        loaded.fetch(address, &mut bytes).expect("boundary fetch");
        let direct = loaded.read_guest(address, 2).expect("direct read");
        assert_eq!(bytes.as_slice(), direct.as_slice());

        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn the_loaded_entry_runs_in_the_unified_space() {
        let _guard = space_guard();
        let (path, bytes) = write_fixture();
        let image = xbox_detect::pe::read_path(&path)
            .expect("pe")
            .expect("image");
        let plan = xbox_detect::memory::plan(&image).expect("plan");
        let mut loaded = load(&bytes, &image, &plan, LoadOptions::default()).expect("load");
        let entry = loaded.entry;
        let run = Interpreter::new().execute(&mut loaded, entry).expect("run");
        assert_eq!(run.state.rax(), 9);
        assert_eq!(run.instructions, 2);
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn loads_at_an_alternate_base_and_relocates_every_address() {
        let _guard = space_guard();
        let (path, bytes) = write_fixture();
        let image = xbox_detect::pe::read_path(&path)
            .expect("pe")
            .expect("image");
        let plan = xbox_detect::memory::plan(&image).expect("plan");
        let alternate = BASE + 0x1_0000;
        let loaded = load(
            &bytes,
            &image,
            &plan,
            LoadOptions {
                image_base: Some(alternate),
                ..LoadOptions::default()
            },
        )
        .expect("alternate load");
        assert_eq!(loaded.image_base, alternate);
        assert_eq!(loaded.entry, alternate + 0x1000);
        assert_eq!(
            loaded
                .read_guest_u64(alternate + 0x2108)
                .expect("relocated"),
            alternate + 0x1000
        );
        assert_eq!(
            loaded.tls.as_ref().expect("tls").index_slot,
            alternate + 0x2100
        );
        assert_ne!(loaded.read_guest_u64(alternate + 0x2000).expect("iat"), 0);
        assert!(loaded.startable(), "{}", loaded.render());
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn a_breakpoint_report_names_the_section_caller_and_state() {
        let _guard = space_guard();
        let (path, bytes) = write_fixture();
        let image = xbox_detect::pe::read_path(&path)
            .expect("pe")
            .expect("image");
        let plan = xbox_detect::memory::plan(&image).expect("plan");
        let mut loaded = load(&bytes, &image, &plan, LoadOptions::default()).expect("load");
        let entry = loaded.entry;
        let stack = loaded.allocate_stack(1).expect("stack");
        // A direct E8 call in writable data: its return address is the byte after the encoding.
        let call_site = loaded.image_base + 0x2010;
        loaded
            .with_space(|space| space.write(call_site, &[0xe8, 0, 0, 0, 0]))
            .expect("call site");
        let return_address = call_site + 5;
        loaded
            .with_space(|space| space.write(stack - 8, &return_address.to_le_bytes()))
            .expect("return address");
        let mut registers = GuestState::at(entry);
        registers.registers[GuestState::RSP] = stack - 8;
        registers.registers[GuestState::RCX] = 0x2800;
        let report = loaded.render_breakpoint(entry, &registers, "main", "unit test");
        assert!(report.contains("guest int3"), "{report}");
        // The section list covers the title and any loaded support image, so the report names the
        // section without claiming which image owns it.
        assert!(report.contains("image section .text"), "{report}");
        assert!(report.contains("return address 0x"), "{report}");
        assert!(report.contains("direct call (E8 rel32)"), "{report}");
        assert!(report.contains("rcx=0x2800"), "{report}");
        assert!(report.contains("thread: main"), "{report}");
        assert!(report.contains("stage: unit test"), "{report}");
        // Rendering is read-only: the image byte the report described is unchanged.
        assert_eq!(loaded.read_guest(entry, 1), Some(vec![0xb8]));
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn a_short_import_directory_is_malformed_not_empty() {
        let _guard = space_guard();
        let mut bytes = fixture();
        // The import directory exists but is shorter than one descriptor.
        put32(&mut bytes, 0x98 + 112 + 12, 10);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!("arcane-short-import-{stamp}"));
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join("game_scarlett_master.exe");
        std::fs::write(&path, &bytes).expect("write");
        let error = load_path(&path, LoadOptions::default()).expect_err("must reject");
        assert!(matches!(error, LoadError::Import(_)), "{error}");
        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    #[test]
    fn an_iat_inside_executable_code_is_rejected() {
        let _guard = space_guard();
        let mut bytes = fixture();
        // First descriptor: make both the lookup table and the IAT point at .text.
        put32(&mut bytes, 0x600, 0x1000);
        put32(&mut bytes, 0x610, 0x1000);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!("arcane-bad-iat-{stamp}"));
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join("game_scarlett_master.exe");
        std::fs::write(&path, &bytes).expect("write");
        let error = load_path(&path, LoadOptions::default()).expect_err("IAT must be rejected");
        assert!(matches!(error, LoadError::Import(_)), "{error}");
        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    #[test]
    fn a_tls_index_inside_read_only_code_is_rejected() {
        let _guard = space_guard();
        let mut bytes = fixture();
        put64(&mut bytes, 0x710, BASE + 0x1000);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!("arcane-bad-tls-{stamp}"));
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join("game_scarlett_master.exe");
        std::fs::write(&path, &bytes).expect("write");
        let error =
            load_path(&path, LoadOptions::default()).expect_err("TLS index must be rejected");
        assert!(matches!(error, LoadError::Tls(_)), "{error}");
        std::fs::remove_dir_all(&folder).expect("cleanup");
    }

    #[test]
    fn images_with_imports_only_still_load() {
        let _guard = space_guard();
        let (path, bytes) = write_fixture();
        let image = xbox_detect::pe::read_path(&path)
            .expect("pe")
            .expect("image");
        let plan = xbox_detect::memory::plan(&image).expect("plan");
        let loaded = load(
            &bytes,
            &image,
            &plan,
            LoadOptions {
                allow_unsupported_relocations: true,
                ..LoadOptions::default()
            },
        )
        .expect("load");
        // Token addresses are unique and inside the stub page.
        let tokens: Vec<u64> = loaded
            .imports
            .symbols
            .iter()
            .filter_map(|symbol| symbol.token)
            .collect();
        assert_eq!(tokens.len(), 3);
        assert_ne!(tokens[0], tokens[1]);
        assert_ne!(tokens[1], tokens[2]);
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn tls_callbacks_run_before_entry_with_the_image_base_and_attach_reason() {
        let _guard = space_guard();
        let mut bytes = fixture();
        // One callback: at RVA 0x1010, `mov rax, rcx; add rax, rdx; hlt`, so the result proves
        // both the image base argument and DLL_PROCESS_ATTACH.
        put(
            &mut bytes,
            0x210,
            &[0x48, 0x89, 0xc8, 0x48, 0x01, 0xd0, 0xf4],
        );
        // A second callback reads NT_TIB's TLS pointer: `mov rax, gs:[0x58]; hlt`.
        put(
            &mut bytes,
            0x230,
            &[0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0, 0, 0, 0xf4],
        );
        // The callback table at RVA 0x2520 (raw 0x920) holds that callback, then its terminator.
        put64(&mut bytes, 0x718, BASE + 0x2520);
        put64(&mut bytes, 0x920, BASE + 0x1010);
        put64(&mut bytes, 0x928, BASE + 0x1030);
        put64(&mut bytes, 0x930, 0);

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!("arcane-tls-callback-{stamp}"));
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join("game_scarlett_master.exe");
        std::fs::write(&path, &bytes).expect("write");
        let mut loaded = load_path(&path, LoadOptions::default()).expect("load");
        let tls = loaded.tls.as_ref().expect("tls");
        assert_eq!(tls.callbacks, vec![BASE + 0x1010, BASE + 0x1030]);

        let stack = loaded.allocate_stack(16).expect("stack");
        let mut interpreter = Interpreter::new();
        let runs = loaded
            .run_tls_callbacks(&mut interpreter, stack)
            .expect("callbacks");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].address, BASE + 0x1010);
        assert_eq!(runs[0].rax, BASE + u64::from(DLL_PROCESS_ATTACH));
        assert_eq!(runs[0].instructions, 3);
        assert_eq!(runs[1].address, BASE + 0x1030);
        assert_eq!(
            runs[1].rax,
            loaded.read_guest_u64(loaded.teb + 0x58).expect("tls slots")
        );

        // The title's own entry still runs afterwards.
        let entry = loaded.entry;
        let run = Interpreter::new()
            .with_stack_top(stack)
            .execute(&mut loaded, entry)
            .expect("entry");
        assert_eq!(run.state.rax(), 9);
        std::fs::remove_dir_all(&folder).expect("cleanup");
    }
}
