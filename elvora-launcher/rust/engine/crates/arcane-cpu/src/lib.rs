//! The CPU backend boundary and a correctness-first x86-64 interpreter.
//!
//! The interpreter executes a documented subset of 64-bit x86: general-purpose ALU operations,
//! moves, LEA, comparisons, conditional branches, push/pop, call/return, shifts, multiply/divide,
//! a verified SSE/SSE2 subset (16-byte moves, xor/add, scalar compare), the x86 string operations
//! with REP/REPE/REPNE and DF, CPUID and RDTSC, and the importing-call convention that reaches a
//! native host function through a patched GOT or IAT slot. Anything outside that subset is a hard
//! [`CpuError::Unsupported`] naming the exact instruction address and opcode; a guessed
//! instruction is a debugging trap, not compatibility.
//!
//! Memory access goes through [`Memory`], so the same interpreter runs a mapped ELF image and a
//! mapped Xbox PE image. Guest-visible protections are enforced by the arena behind that trait.
//!
//! Part 4 adds the opt-in [`jit`] module. It keeps cold blocks in this interpreter, translates hot
//! blocks with [`arm64`], publishes one RX page per block, and dispatches the documented
//! Next/Jump/Call/Return exits. Part 5 adds an optional persistent layer in [`jit::cache`] that
//! restores verified translations after a source/version/configuration check; it still publishes
//! through the RX page path. [`jit::JitEngine`] is not wired into the default execution path.

pub mod arm64;
pub mod jit;
pub mod x86;

use arcane_loader::LoadedImage;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{fence, Ordering};
pub mod coverage;

use std::sync::{Mutex, OnceLock};

/// The guest register file. x86-64 code uses 16 general-purpose registers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestState {
    pub registers: [u64; 16],
    /// The sixteen 128-bit SSE registers, low 128 bits of each YMM register.
    pub xmm: [u128; 16],
    /// The upper 128 bits of each YMM register. VEX.128 writes clear these halves, as AVX
    /// requires; legacy SSE writes leave them unchanged.
    pub ymm_high: [u128; 16],
    pub rip: u64,
    /// Arithmetic flags. See [`flags`].
    pub rflags: u64,
    /// The 64-bit GS base used by `gs:` memory operands (the Windows TEB on x86-64).
    pub gs_base: u64,
    /// The 64-bit FS base. x64 Windows keeps this at zero for normal code, but RDFSBASE and
    /// WRFSBASE must still round-trip whatever the guest programs.
    pub fs_base: u64,
    /// The segment override active for the instruction being decoded. This is a decoder detail,
    /// reset at the start of every step; it is not architectural CPU state.
    pub active_segment: Option<u8>,
    /// The instruction carried a `lock` prefix. Reset at the start of every step.
    pub lock_prefix: bool,
    /// MXCSR control/status register. The interpreter does not apply rounding or flush-to-zero
    /// modes to host floating point, but save/restore instructions round-trip the architectural
    /// value so guest startup code that adjusts MXCSR can continue.
    pub mxcsr: u32,
}

/// Named bits of [`GuestState::rflags`]. Only the flags the interpreter maintains are listed.
pub mod flags {
    pub const CF: u64 = 1 << 0;
    pub const PF: u64 = 1 << 2;
    pub const AF: u64 = 1 << 4;
    pub const ZF: u64 = 1 << 6;
    pub const SF: u64 = 1 << 7;
    pub const OF: u64 = 1 << 11;
    /// Direction flag for the string operations.
    pub const DF: u64 = 1 << 10;
    /// Bit 1 is architecturally always one.
    pub const RESERVED: u64 = 1 << 1;
    /// The arithmetic flags this interpreter computes.
    pub const ARITHMETIC: u64 = CF | PF | AF | ZF | SF | OF;
}

impl GuestState {
    pub const RSP: usize = 4;
    pub const RAX: usize = 0;
    pub const RCX: usize = 1;
    pub const RDX: usize = 2;
    pub const RBX: usize = 3;
    pub const RBP: usize = 5;
    pub const R8: usize = 8;
    pub const R9: usize = 9;
    pub const R10: usize = 10;
    pub const R11: usize = 11;
    pub const R12: usize = 12;
    pub const R13: usize = 13;
    pub const R14: usize = 14;
    pub const R15: usize = 15;
    pub const RSI: usize = 6;
    pub const RDI: usize = 7;

    pub fn at(rip: u64) -> Self {
        Self {
            registers: [0; 16],
            xmm: [0; 16],
            ymm_high: [0; 16],
            rip,
            rflags: flags::RESERVED,
            gs_base: 0,
            fs_base: 0,
            active_segment: None,
            lock_prefix: false,
            mxcsr: 0x1f80,
        }
    }

    pub fn rax(&self) -> u64 {
        self.registers[Self::RAX]
    }

    pub fn rsp(&self) -> u64 {
        self.registers[Self::RSP]
    }

    pub fn flag(&self, flag: u64) -> bool {
        self.rflags & flag != 0
    }
}

/// What a completed run produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub state: GuestState,
    pub instructions: u64,
}

/// Guest memory seen by the CPU. Implementations apply their own protection checks; the
/// interpreter never dereferences a host pointer itself.
pub trait Memory {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError>;
    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError>;

    /// Reads instruction bytes. Implementations with an execute permission override this; the
    /// default keeps data-only test memories usable as instruction sources.
    fn fetch(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        self.read(address, out)
    }

    /// A shared monotonic revision for executable-memory writes, when the implementation can
    /// report one. The interpreter keeps an instruction window across steps only for memories
    /// that provide this handle, and refetches as soon as the revision changes. The default
    /// returns `None`, which keeps the one-instruction-at-a-time fetch path for other memories.
    fn executable_epoch_handle(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicU64>> {
        None
    }

    /// The shared guest space behind this memory, when there is one. A host call that creates a
    /// guest thread uses it to allocate the thread's stack and to share the same mapping with the
    /// new thread instead of opening a second address model.
    fn shared_space(&self) -> Option<std::sync::Arc<arcane_mem::SharedSpace>> {
        None
    }
}

/// A CPU backend boundary.
pub trait CpuBackend {
    fn run(&mut self, image: &mut LoadedImage) -> Result<RunResult, CpuError>;
}

/// A native host function reached through a bound guest import slot.
///
/// The host sees the guest register file, not a raw pointer into the arena. A missing or
/// malformed import is a controlled error, never a jump into host code.
pub trait HostCall: Send {
    fn call(&mut self, token: u64, state: &mut GuestState) -> Result<(), CpuError>;

    /// The call with the guest memory the instruction is running against.
    ///
    /// Handlers that read or write guest buffers override this. The default keeps handlers that
    /// only touch registers working unchanged, and never sees a host pointer.
    fn call_with_memory(
        &mut self,
        token: u64,
        state: &mut GuestState,
        _memory: &mut dyn Memory,
    ) -> Result<(), CpuError> {
        self.call(token, state)
    }
}

/// Adapts the ELF loader's arena to [`Memory`]; guest addresses are arena offsets.
pub struct ImageMemory<'a>(pub &'a mut LoadedImage);

impl Memory for ImageMemory<'_> {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let length = out.len();
        let offset = usize::try_from(address).map_err(|_| CpuError::Memory {
            rip: address,
            length,
        })?;
        let bytes = self
            .0
            .arena
            .read(offset, length)
            .map_err(|_| CpuError::Memory {
                rip: address,
                length,
            })?;
        out.copy_from_slice(bytes);
        Ok(())
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        let length = bytes.len();
        let offset = usize::try_from(address).map_err(|_| CpuError::Memory {
            rip: address,
            length,
        })?;
        self.0
            .arena
            .write(offset, length)
            .map_err(|_| CpuError::Memory {
                rip: address,
                length,
            })?
            .copy_from_slice(bytes);
        Ok(())
    }
}

/// The PlayStation runtime's instruction window. It wraps the public [`ImageMemory`] so the
/// loader-facing API stays a transparent tuple while sequential instruction fetches avoid a
/// committed-range check and a copy from the arena on every instruction. `CpuBackend::run`
/// creates exactly one wrapper per run, and the interpreter is single-threaded: the host reaches
/// guest memory through this wrapper, whose writes invalidate the window. This is why the cache
/// needs no shared epoch; a caller that mutates `LoadedImage` directly must not do so while the
/// interpreter is running.
struct CachedImageMemory<'a> {
    inner: ImageMemory<'a>,
    window: std::cell::RefCell<Option<FetchWindow>>,
}

const FETCH_WINDOW: usize = 64;

#[derive(Clone, Copy)]
struct FetchWindow {
    start: u64,
    bytes: [u8; FETCH_WINDOW],
}

impl FetchWindow {
    fn contains(&self, address: u64, length: usize) -> bool {
        let end = address.checked_add(length as u64);
        let window_end = self.start.checked_add(FETCH_WINDOW as u64);
        address >= self.start && end.is_some_and(|end| window_end.is_some_and(|limit| end <= limit))
    }
}

impl<'a> CachedImageMemory<'a> {
    fn new(image: &'a mut LoadedImage) -> Self {
        Self {
            inner: ImageMemory(image),
            window: std::cell::RefCell::new(None),
        }
    }
}

impl Memory for CachedImageMemory<'_> {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        self.inner.read(address, out)
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        self.inner.write(address, bytes)?;
        // ImageMemory writes are all-or-nothing. Clearing only after success keeps a failed
        // write from discarding a window that still matches memory.
        *self.window.borrow_mut() = None;
        Ok(())
    }

    fn fetch(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        if out.len() <= FETCH_WINDOW {
            let mut window = self.window.borrow_mut();
            if let Some(cached) = window.as_ref() {
                if cached.contains(address, out.len()) {
                    let offset = (address - cached.start) as usize;
                    out.copy_from_slice(&cached.bytes[offset..offset + out.len()]);
                    return Ok(());
                }
            }
            let mut candidate = [0_u8; FETCH_WINDOW];
            if self.inner.read(address, &mut candidate).is_ok() {
                *window = Some(FetchWindow {
                    start: address,
                    bytes: candidate,
                });
                out.copy_from_slice(&candidate[..out.len()]);
                return Ok(());
            }
            *window = None;
        }
        // A wide fetch can fail at the end of a committed segment even when the requested bytes
        // fit. Preserve the exact-width checked fallback instead of turning that boundary into a
        // spurious memory fault.
        self.inner.read(address, out)
    }
}

/// The correctness-first interpreter.
#[derive(Default)]
pub struct Interpreter {
    max_instructions: Option<u64>,
    stack_top: Option<u64>,
    hosts: HashMap<u64, Box<dyn HostCall>>,
    /// Inclusive range of registered host-token addresses. Normal guest code is outside it, so
    /// the hot path can avoid a hash lookup for every instruction without changing dispatch.
    /// Registration is deliberately append-only; if a removal API is ever added it must also
    /// shrink or rebuild this range.
    host_range: Option<(u64, u64)>,
    tsc: VirtualTsc,
    /// instruction window reused across steps when the memory reports an executable
    /// epoch. It is invalidated at every `execute_state` entry and whenever the epoch changes.
    fetch_cache: InstructionCache,
    /// Shared revision handle read once at `execute_state` entry, so the per-step fetch path avoids
    /// a virtual call just to discover that guest code did not change.
    executable_epoch: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    gs_base: u64,
    fs_base: u64,
    /// A diagnostic window: when `rip` is inside it, the interpreter logs one line per
    /// instruction. Disabled by default, so the hot path only pays an `Option` check.
    trace_range: Option<(u64, u64)>,
    trace_budget: u32,
    /// Instructions retired in the most recent execution. The count stops before the instruction
    /// or host call that faulted, so it is the number of completed steps, not a count that
    /// includes the failing step. This is diagnostic state only; it never changes guest execution.
    last_instructions: u64,
    /// The guest state at the last successful return or at the instruction/host failure. It is
    /// captured only at those boundaries, never once per instruction, and is reset for each run.
    last_state: Option<GuestState>,
    /// Exact context for the most recent unsupported decoder stop. It is captured only on that
    /// error path, so the normal execution path does not copy registers or fetch bytes.
    last_unsupported: Option<UnsupportedDiagnostic>,
}

/// Exact context for an unsupported instruction stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedDiagnostic {
    /// Address of the first byte of the failing instruction.
    pub rip: u64,
    /// The opcode byte selected by the decoder.
    pub opcode: u8,
    /// Readable prefix at `rip`, up to 15 bytes. An unsupported encoding has no trustworthy
    /// decoded length, so this window can include bytes after the failing instruction. `rip` and
    /// `opcode` identify the instruction; the bytes are context, not a length claim.
    pub bytes: Vec<u8>,
    /// Guest state at the failing instruction, with `rip` reset to the instruction start. The
    /// interpreter's unsupported paths fail while decoding, before writing the destination, so
    /// registers and flags are the instruction-start values.
    pub state: GuestState,
    /// Instructions retired before this failure.
    pub instructions: u64,
}

/// A monotonic virtual timestamp counter shared by every interpreter in the process, so guest
/// threads and nested interpreters observe one timeline. It starts on the first RDTSC and never
/// steps backwards, even if the host clock is adjusted.
#[derive(Default)]
struct VirtualTsc;

struct TscState {
    epoch: std::time::Instant,
    last: u64,
}

static VIRTUAL_TSC: OnceLock<Mutex<TscState>> = OnceLock::new();

/// Serialises locked guest read-modify-write operations across every interpreter in the process.
/// A single interpreter is already serial, but guest threads have their own interpreters over the
/// same shared guest space. Non-locked accesses are not made atomic by this guard; x86 only
/// promises atomicity for the locked operations themselves.
static ATOMIC_GUEST_LOCK: Mutex<()> = Mutex::new(());

impl VirtualTsc {
    fn next(&mut self) -> u64 {
        let clock = VIRTUAL_TSC.get_or_init(|| {
            Mutex::new(TscState {
                epoch: std::time::Instant::now(),
                last: 0,
            })
        });
        let mut clock = clock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let elapsed = clock.epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        clock.last = elapsed.max(clock.last.saturating_add(1));
        clock.last
    }
}

/// Diagnostic trace window inherited by interpreters created later on any thread.
static DEFAULT_TRACE: std::sync::Mutex<Option<(u64, u64, u32)>> = std::sync::Mutex::new(None);

/// Sets the diagnostic trace window for every interpreter constructed afterwards.
/// It only writes log lines; it never changes guest state.
pub fn set_trace_range(start: u64, end: u64, budget: u32) {
    *DEFAULT_TRACE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((start, end, budget));
}

impl Interpreter {
    pub fn new() -> Self {
        let default_trace = *DEFAULT_TRACE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self {
            max_instructions: Some(1_000_000),
            stack_top: None,
            hosts: HashMap::new(),
            host_range: None,
            tsc: VirtualTsc,
            fetch_cache: InstructionCache::new(),
            executable_epoch: None,
            gs_base: 0,
            fs_base: 0,
            trace_range: default_trace.map(|(start, end, _)| (start, end)),
            trace_budget: default_trace.map_or(0, |(_, _, budget)| budget),
            last_instructions: 0,
            last_state: None,
            last_unsupported: None,
        }
    }

    /// Overrides the instruction budget, for tests or a deliberate long-running fixture.
    pub fn with_instruction_limit(mut self, limit: u64) -> Self {
        self.max_instructions = Some(limit);
        self
    }

    /// Changes the instruction budget for the next execution call. This lets a windowed run
    /// execute in bounded slices while still stopping at the exact caller budget.
    pub fn set_instruction_limit(&mut self, limit: Option<u64>) {
        self.max_instructions = limit;
    }

    /// Sets the initial guest stack pointer. The stack pages must already be writable in the
    /// mapped image; every push and pop is checked instead of assuming the mapping.
    pub fn with_stack_top(mut self, stack_top: u64) -> Self {
        self.stack_top = Some(stack_top);
        self
    }

    /// Sets the guest GS base for every run. Windows x64 code reads its TEB through `gs:`; a
    /// base of zero is the default for tests and non-Windows guests.
    pub fn with_gs_base(mut self, gs_base: u64) -> Self {
        self.gs_base = gs_base;
        self
    }

    /// Sets the guest FS base for every run. Windows x64 exposes TLS through `fs:` on some
    /// runtimes; the default is zero.
    pub fn with_fs_base(mut self, fs_base: u64) -> Self {
        self.fs_base = fs_base;
        self
    }

    /// Logs each instruction whose `rip` is in `[start, end)` until `budget` lines have been
    /// written. The trace is read-only, and a budget keeps a long run from flooding the log.
    pub fn with_trace_range(mut self, start: u64, end: u64, budget: u32) -> Self {
        self.trace_range = Some((start, end));
        self.trace_budget = budget;
        self
    }

    /// Sets the guest GS base for a caller that reuses one interpreter across callbacks.
    pub fn set_gs_base(&mut self, gs_base: u64) {
        self.gs_base = gs_base;
    }

    /// Sets the guest FS base for a caller that reuses one interpreter across callbacks.
    pub fn set_fs_base(&mut self, fs_base: u64) {
        self.fs_base = fs_base;
    }

    /// Whether a host handler is registered at `token`. A guest export of a loaded support image
    /// is real code and must never appear here.
    pub fn has_host(&self, token: u64) -> bool {
        self.hosts.contains_key(&token)
    }

    /// Makes a guest call to `token` dispatch to `host`.
    pub fn register_host(&mut self, token: u64, host: Box<dyn HostCall>) {
        self.hosts.insert(token, host);
        self.host_range = Some(match self.host_range {
            Some((low, high)) => (low.min(token), high.max(token)),
            None => (token, token),
        });
    }

    /// Executes from `entry` until `hlt`, a dispatch to a bound host token that returns to an
    /// uncommitted address, or the instruction budget runs out.
    pub fn execute(&mut self, memory: &mut dyn Memory, entry: u64) -> Result<RunResult, CpuError> {
        let mut state = GuestState::at(entry);
        state.gs_base = self.gs_base;
        state.fs_base = self.fs_base;
        if let Some(stack_top) = self.stack_top {
            state.registers[GuestState::RSP] = stack_top;
        }
        self.execute_state(memory, state)
    }

    /// Executes from a caller-supplied guest state, for an entry that carries arguments in
    /// registers (a TLS callback) or resumes after a host call.
    pub fn execute_state(
        &mut self,
        memory: &mut dyn Memory,
        mut state: GuestState,
    ) -> Result<RunResult, CpuError> {
        static RIP_TRACE_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let rip_trace =
            *RIP_TRACE_ENABLED.get_or_init(|| std::env::var_os("ARCANE_TRACE_RIP").is_some());
        let mut next_rip_report = 25_000_000_u64;
        let mut executed = 0_u64;
        self.last_instructions = 0;
        self.last_state = None;
        self.last_unsupported = None;
        // A host call can change guest code between runs through the shared space directly, so
        // never carry an instruction window across a run boundary.
        self.fetch_cache.invalidate();
        self.executable_epoch = memory.executable_epoch_handle();
        state.gs_base = self.gs_base;
        state.fs_base = self.fs_base;
        loop {
            if let Some(limit) = self.max_instructions {
                if executed >= limit {
                    // A resumed call must keep bases written by WRFSBASE/WRGSBASE in this slice.
                    self.gs_base = state.gs_base;
                    self.fs_base = state.fs_base;
                    self.last_instructions = executed;
                    self.last_state = Some(state.clone());
                    return Err(CpuError::InstructionLimit(limit));
                }
            }

            if rip_trace && executed >= next_rip_report {
                next_rip_report = next_rip_report.saturating_add(25_000_000);
                eprintln!(
                    "[RIP] thread={} rip=0x{:x} executed={} rax=0x{:x} rcx=0x{:x} rdx=0x{:x} rsp=0x{:x}",
                    std::thread::current().name().unwrap_or("?"),
                    state.rip,
                    executed,
                    state.registers[GuestState::RAX],
                    state.registers[GuestState::RCX],
                    state.registers[GuestState::RDX],
                    state.registers[GuestState::RSP],
                );
            }

            if let Some((start, end)) = self.trace_range {
                if state.rip >= start && state.rip < end && self.trace_budget > 0 {
                    self.trace_budget -= 1;
                    let r = &state.registers;
                    eprintln!(
                        "[TRACE] rip=0x{:x} rax=0x{:x} rbx=0x{:x} rcx=0x{:x} rdx=0x{:x} rsi=0x{:x} rdi=0x{:x} r8=0x{:x} r9=0x{:x} r10=0x{:x} r11=0x{:x} r12=0x{:x} r13=0x{:x} r14=0x{:x} r15=0x{:x} rsp=0x{:x} rflags=0x{:x}",
                        state.rip,
                        r[GuestState::RAX],
                        r[GuestState::RBX],
                        r[GuestState::RCX],
                        r[GuestState::RDX],
                        r[GuestState::RSI],
                        r[GuestState::RDI],
                        r[GuestState::R8],
                        r[GuestState::R9],
                        r[GuestState::R10],
                        r[GuestState::R11],
                        r[GuestState::R12],
                        r[GuestState::R13],
                        r[GuestState::R14],
                        r[GuestState::R15],
                        r[GuestState::RSP],
                        state.rflags,
                    );
                    if self.trace_budget == 0 {
                        eprintln!("[TRACE] instruction budget exhausted");
                    }
                }
            }

            // A call through a bound GOT/IAT slot lands on a host token instead of guest code.
            // Tokens are sparse and normally live above the mapped image, so skip the hash lookup
            // for ordinary guest instructions outside the registered token range.
            let may_be_host = self
                .host_range
                .is_none_or(|(low, high)| (low..=high).contains(&state.rip));
            let host_result = if may_be_host {
                match self.hosts.get_mut(&state.rip) {
                    Some(host) => {
                        let token = state.rip;
                        Some(match pop_u64(memory, &mut state) {
                            Ok(return_address) => {
                                state.rip = return_address;
                                host.call_with_memory(token, &mut state, memory)
                            }
                            Err(error) => Err(error),
                        })
                    }
                    None => None,
                }
            } else {
                None
            };
            if let Some(host_result) = host_result {
                if let Err(error) = host_result {
                    self.last_instructions = executed;
                    self.last_state = Some(state.clone());
                    return Err(error);
                }
                executed += 1;
                continue;
            }

            let previous_rip = state.rip;
            let step = match self.step(memory, &mut state) {
                Ok(step) => step,
                Err(error) => {
                    if let CpuError::Unsupported { rip, opcode } = &error {
                        self.last_unsupported = Some(UnsupportedDiagnostic::capture(
                            memory, *rip, *opcode, &state, executed,
                        ));
                    }
                    if std::env::var_os("ARCANE_TRACE").is_some() {
                        eprintln!(
                            "[CPU] rip=0x{:x} previous=0x{:x} last=0x{:x} rax=0x{:x} rbx=0x{:x} rcx=0x{:x} rdx=0x{:x} rsi=0x{:x} rdi=0x{:x} rbp=0x{:x} rsp=0x{:x} r8=0x{:x} r9=0x{:x} r10=0x{:x} r11=0x{:x} r12=0x{:x} r13=0x{:x} r14=0x{:x} r15=0x{:x} error={error}",
                            state.rip,
                            previous_rip,
                            executed,
                            state.registers[GuestState::RAX],
                            state.registers[GuestState::RBX],
                            state.registers[GuestState::RCX],
                            state.registers[GuestState::RDX],
                            state.registers[GuestState::RSI],
                            state.registers[GuestState::RDI],
                            state.registers[GuestState::RBP],
                            state.registers[GuestState::RSP],
                            state.registers[GuestState::R8],
                            state.registers[GuestState::R9],
                            state.registers[GuestState::R10],
                            state.registers[GuestState::R11],
                            state.registers[GuestState::R12],
                            state.registers[GuestState::R13],
                            state.registers[GuestState::R14],
                            state.registers[GuestState::R15],
                        );
                        let stack_pointer = state.rsp();
                        // 1 KiB reaches past the saved registers and locals of deep engine
                        // frames so the failing call's guest return address is captured.
                        let mut stack = [0_u8; 1024];
                        if stack_pointer != 0 && memory.read(stack_pointer, &mut stack).is_ok() {
                            let words: Vec<String> = stack
                                .as_chunks::<8>()
                                .0
                                .iter()
                                .map(|chunk| format!("0x{:x}", u64::from_le_bytes(*chunk)))
                                .collect();
                            eprintln!("[CPU-STACK] rsp=0x{:x} {}", stack_pointer, words.join(" "));
                        }
                    }
                    self.last_instructions = executed;
                    self.last_state = Some(state.clone());
                    return Err(error);
                }
            };
            match step {
                Step::Next => {
                    executed += 1;
                }
                Step::Halt => {
                    executed += 1;
                    // Keep bases written by WRFSBASE/WRGSBASE across a resumed run.
                    self.gs_base = state.gs_base;
                    self.fs_base = state.fs_base;
                    self.last_instructions = executed;
                    self.last_state = Some(state.clone());
                    return Ok(RunResult {
                        state,
                        instructions: executed,
                    });
                }
            }
        }
    }

    /// Instructions retired in the most recent execution, before the failing step or host call.
    /// This is how the driver reports an exact completed-step count instead of only a RIP.
    pub fn last_instructions(&self) -> u64 {
        self.last_instructions
    }

    /// The guest state at the last completed return or at the failing instruction/host call.
    /// A fresh `execute_state` clears it before running.
    pub fn last_state(&self) -> Option<&GuestState> {
        self.last_state.as_ref()
    }

    /// Exact bytes and register context for the most recent unsupported-instruction stop.
    pub fn last_unsupported(&self) -> Option<&UnsupportedDiagnostic> {
        self.last_unsupported.as_ref()
    }

    fn step(&mut self, memory: &mut dyn Memory, state: &mut GuestState) -> Result<Step, CpuError> {
        let start = state.rip;
        state.active_segment = None;
        state.lock_prefix = false;
        let epoch = self
            .executable_epoch
            .as_ref()
            .map(|handle| handle.load(std::sync::atomic::Ordering::Acquire));
        let mut cursor = Cursor::new(&mut self.fetch_cache, start, epoch);
        let mut rex = 0_u8;
        let mut rex_present = false;
        let mut operand_override = false;
        let mut repeat = None;
        let mut segment_override = false;
        let mut address_override = false;
        let mut override_prefix = None;
        let mut lock_prefix = false;
        let opcode = loop {
            let byte = cursor.u8(memory)?;
            match byte {
                0x40..=0x4f => {
                    rex = byte;
                    rex_present = true;
                }
                0x66 => operand_override = true,
                // Repeat prefixes select the string operations; segment and address overrides
                // are rejected by the string path instead of being silently ignored.
                0xf2 | 0xf3 => repeat = Some(byte),
                0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 => {
                    segment_override = true;
                    override_prefix.get_or_insert(byte);
                }
                0x67 => {
                    address_override = true;
                }
                0xf0 => lock_prefix = true,
                _ => break byte,
            }
            if cursor.address.wrapping_sub(start) > 12 {
                return Err(CpuError::Unsupported {
                    rip: start,
                    opcode: byte,
                });
            }
        };

        let special_prefix = operand_override
            || repeat.is_some()
            || segment_override
            || address_override
            || lock_prefix;
        // The fetch-window profile leaves decode and flag work as the remaining cost. Handle the
        // common no-prefix register/update and short-branch forms before the general prefix and
        // permission validation ladder; any prefix falls through to the existing decoder.
        if !rex_present && !special_prefix {
            match opcode {
                0x70..=0x7f => {
                    let displacement = cursor.u8(memory)? as i8;
                    state.rip = if condition(opcode & 0x0f, state) {
                        cursor.address.wrapping_add(displacement as i64 as u64)
                    } else {
                        cursor.address
                    };
                    return Ok(Step::Next);
                }
                0xfe | 0xff => {
                    let modrm = cursor.peek_u8(memory)?;
                    if modrm >> 6 == 3 {
                        let group = (modrm >> 3) & 7;
                        if group <= 1 {
                            // Consume the ModR/M byte only after proving this is a register
                            // INC/DEC. A memory operand must retain it for the general path.
                            cursor.u8(memory)?;
                            let size = if opcode == 0xfe { 1 } else { 4 };
                            let register = modrm & 7;
                            let value = read_register(state, register, size, false);
                            let result = inc_dec(value, size, state, group == 0);
                            write_register(state, register, size, result, false);
                            state.rip = cursor.address;
                            return Ok(Step::Next);
                        }
                    }
                }
                _ => {}
            }
        }

        // Plain register and memory forms cover most guest instructions. Decode their ModR/M and
        // execute directly here; any other opcode falls through to the full decoder below without
        // consuming bytes beyond the opcode and its prefixes.
        if !special_prefix {
            let fast_size = if rex & 0x08 != 0 { 8 } else { 4 };
            if let Some(step) = fast_step(
                opcode,
                rex,
                rex_present,
                fast_size,
                &mut cursor,
                memory,
                state,
                start,
            )? {
                return Ok(step);
            }
        }

        // Most instructions carry no operand, repeat, segment, address or lock prefix. Only that
        // smaller set needs the validation and segment setup below.
        if special_prefix {
            let string_opcode = matches!(opcode, 0xa4..=0xa7 | 0xaa..=0xaf);
            // A 16-bit operand size changes register semantics the interpreter does not model,
            // except for the string operations where it selects the element width. 0F
            // instructions decide for themselves whether 66 names a real SSE2 form.
            // The 16-bit MOV forms carry a real word operand; other 66-prefixed integer forms
            // are rejected until their immediate and flag widths are modelled as 16-bit too.
            if operand_override
                && opcode != 0x90
                && opcode != 0x0f
                && opcode != 0xc7
                && !string_opcode
            {
                let word_mov = matches!(
                    opcode,
                    0x01 | 0x03 | 0x05 | 0x09 | 0x0b | 0x0d | 0x11 | 0x13 | 0x15 | 0x19 | 0x1b
                        | 0x1d | 0x21 | 0x23 | 0x25 | 0x29 | 0x2b | 0x2d | 0x31 | 0x33 | 0x35
                        | 0x39 | 0x3b | 0x3d | 0x81 | 0x83 | 0x85 | 0x89 | 0x8b | 0xb8..=0xbf
                        | 0x87 | 0xc0 | 0xc1 | 0xd0..=0xd3 | 0xf7 | 0xff
                );
                if !word_mov {
                    return Err(CpuError::Unsupported { rip: start, opcode });
                }
            }
            if repeat.is_some() && !string_opcode && opcode != 0x0f {
                let pause = matches!(repeat, Some(0xf3))
                    && opcode == 0x90
                    && !operand_override
                    && !address_override
                    && !segment_override
                    && !lock_prefix;
                if !pause {
                    return Err(CpuError::Unsupported { rip: start, opcode });
                }
            }
            // Only the instructions with a verified atomic form accept `lock`. Everything else is
            // a hard error, not a silently non-atomic update.
            if lock_prefix {
                state.lock_prefix = true;
                let lockable_rmw = opcode == 0x0f
                    || matches!(
                        opcode,
                        0x00..=0x03
                            | 0x08..=0x0b
                            | 0x10..=0x13
                            | 0x18..=0x1b
                            | 0x20..=0x23
                            | 0x28..=0x2b
                            | 0x30..=0x33
                            | 0x38..=0x3b
                            | 0x80
                            | 0x81
                            | 0x83
                            | 0x86
                            | 0x87
                            | 0xff
                    );
                if !lockable_rmw {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: 0xf0,
                    });
                }
            }
            if !string_opcode && (address_override || override_prefix.is_some()) {
                if address_override {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: 0x67,
                    });
                }
                if let Some(prefix) = override_prefix {
                    if matches!(prefix, 0x64 | 0x65) {
                        state.active_segment = Some(prefix);
                    } else if !matches!(prefix, 0x26 | 0x2e | 0x36 | 0x3e) {
                        // CS/DS/ES/SS overrides have no effect on flat 64-bit addresses.
                        return Err(CpuError::Unsupported {
                            rip: start,
                            opcode: prefix,
                        });
                    }
                }
            }
        }

        let size = if operand_override {
            2
        } else if rex & 0x08 != 0 {
            8
        } else {
            4
        };

        match opcode {
            0x90 => state.rip = cursor.address,
            0xc4 | 0xc5 => {
                execute_vex(
                    memory,
                    &mut cursor,
                    state,
                    opcode,
                    start,
                    rex_present,
                    operand_override,
                    repeat,
                    lock_prefix,
                )?;
                state.rip = cursor.address;
            }
            0xfc => {
                state.rflags &= !flags::DF;
                state.rip = cursor.address;
            }
            0xfd => {
                state.rflags |= flags::DF;
                state.rip = cursor.address;
            }
            0xa4..=0xa7 | 0xaa..=0xaf => {
                execute_string(
                    memory,
                    &mut cursor,
                    state,
                    opcode,
                    rex,
                    operand_override,
                    repeat,
                    segment_override,
                    address_override,
                    start,
                )?;
            }
            0xf4 => return Ok(Step::Halt),
            0xc3 => state.rip = pop_u64(memory, state)?,
            0xc2 => {
                let extra = u64::from(cursor.u16(memory)?);
                state.rip = pop_u64(memory, state)?;
                state.registers[GuestState::RSP] = state.registers[GuestState::RSP]
                    .checked_add(extra)
                    .ok_or_else(|| {
                        CpuError::Host("ret imm16 stack adjustment overflows".to_owned())
                    })?;
            }
            0x50..=0x57 => {
                let index = (opcode & 7) | rex_extension(rex, 0x01);
                push_u64(memory, state, state.registers[usize::from(index & 15)])?;
                state.rip = cursor.address;
            }
            0x58..=0x5f => {
                let index = usize::from((opcode & 7) | rex_extension(rex, 0x01));
                state.registers[index] = pop_u64(memory, state)?;
                state.rip = cursor.address;
            }
            0x68 => {
                // PUSH imm32 sign-extends to the 64-bit stack width.
                let value = cursor.u32(memory)? as i32 as i64 as u64;
                push_u64(memory, state, value)?;
                state.rip = cursor.address;
            }
            0x6a => {
                let value = cursor.u8(memory)? as i8 as i64 as u64;
                push_u64(memory, state, value)?;
                state.rip = cursor.address;
            }
            0xb0..=0xb7 => {
                let index = (opcode & 7) | rex_extension(rex, 0x01);
                let value = u64::from(cursor.u8(memory)?);
                write_register(state, index, 1, value, rex_present);
                state.rip = cursor.address;
            }
            0xb8..=0xbf => {
                let index = (opcode & 7) | rex_extension(rex, 0x01);
                let value = if size == 8 {
                    cursor.u64(memory)?
                } else if size == 2 {
                    u64::from(cursor.u16(memory)?)
                } else {
                    u64::from(cursor.u32(memory)?)
                };
                write_register(state, index, size, value, rex_present);
                state.rip = cursor.address;
            }
            0x63 if rex & 0x08 != 0 => {
                // movsxd r64, r/m32
                let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                let value = read_operand(memory, decoded.operand, 4, state, rex_present)? as u32;
                write_operand(
                    memory,
                    Operand::Register(decoded.reg),
                    8,
                    value as i32 as i64 as u64,
                    state,
                    rex_present,
                )?;
                state.rip = cursor.address;
            }
            0xe8 => {
                let displacement = cursor.i32(memory)?;
                let return_address = cursor.address;
                let target = return_address.wrapping_add(displacement as i64 as u64);
                push_u64(memory, state, return_address)?;
                state.rip = target;
            }
            0xe9 => {
                let displacement = cursor.i32(memory)?;
                state.rip = cursor.address.wrapping_add(displacement as i64 as u64);
            }
            0xeb => {
                let displacement = cursor.u8(memory)? as i8;
                state.rip = cursor.address.wrapping_add(displacement as i64 as u64);
            }
            0x70..=0x7f => {
                let displacement = cursor.u8(memory)? as i8;
                state.rip = if condition(opcode & 0x0f, state) {
                    cursor.address.wrapping_add(displacement as i64 as u64)
                } else {
                    cursor.address
                };
            }
            0x98 => {
                // cbw/cwde/cdqe
                if size == 8 {
                    state.registers[GuestState::RAX] =
                        (state.registers[GuestState::RAX] as u32 as i32) as i64 as u64;
                } else {
                    let low = state.registers[GuestState::RAX] as u16;
                    state.registers[GuestState::RAX] = u64::from(low as i16 as i32 as u32);
                }
                state.rip = cursor.address;
            }
            0x99 => {
                // cwd/cdq/cqo
                if size == 8 {
                    let value = state.registers[GuestState::RAX] as i64;
                    state.registers[GuestState::RDX] = if value < 0 { u64::MAX } else { 0 };
                } else {
                    let value = state.registers[GuestState::RAX] as u32 as i32;
                    state.registers[GuestState::RDX] =
                        u64::from(if value < 0 { u32::MAX } else { 0 });
                }
                state.rip = cursor.address;
            }
            0x88..=0x8b => {
                let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                let width = if opcode & 1 == 0 { 1 } else { size };
                let from_register = opcode & 2 == 0;
                let (destination, source) = if from_register {
                    // 0x88 / 0x89: r/m <- reg
                    (decoded.operand, Operand::Register(decoded.reg))
                } else {
                    // 0x8a / 0x8b: reg <- r/m
                    (Operand::Register(decoded.reg), decoded.operand)
                };
                let value = read_operand(memory, source, width, state, rex_present)?;
                write_operand(memory, destination, width, value, state, rex_present)?;
                state.rip = cursor.address;
            }
            0x8d => {
                let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                let Operand::Memory(mut address) = decoded.operand else {
                    return Err(CpuError::Unsupported { rip: start, opcode });
                };
                // LEA computes the effective address itself; a segment override does not add
                // the segment base to the result.
                if let Some(segment) = state.active_segment {
                    let base = if segment == 0x65 {
                        state.gs_base
                    } else {
                        state.fs_base
                    };
                    address = address.wrapping_sub(base);
                }
                write_operand(
                    memory,
                    Operand::Register(decoded.reg),
                    size,
                    address,
                    state,
                    rex_present,
                )?;
                state.rip = cursor.address;
            }
            0xc6 | 0xc7 => {
                // C7 has a sign-extended imm32 in 32/64-bit form and a real imm16 when the
                // operand-size prefix selects 16 bits. The RIP-relative base depends on the
                // encoded immediate width, not always four bytes.
                let immediate_len = if opcode == 0xc6 {
                    1
                } else if size == 2 {
                    2
                } else {
                    4
                };
                let decoded =
                    decode_modrm_with_immediate(memory, &mut cursor, rex, state, immediate_len)?;
                if decoded.reg != 0 {
                    return Err(CpuError::Unsupported { rip: start, opcode });
                }
                let width = if opcode == 0xc6 { 1 } else { size };
                let value = match width {
                    1 => u64::from(cursor.u8(memory)?),
                    2 => u64::from(cursor.u16(memory)?),
                    4 => u64::from(cursor.u32(memory)?),
                    _ => cursor.u32(memory)? as i32 as i64 as u64,
                };
                write_operand(memory, decoded.operand, width, value, state, rex_present)?;
                state.rip = cursor.address;
            }
            0x00..=0x03
            | 0x08..=0x0b
            | 0x10..=0x13
            | 0x18..=0x1b
            | 0x20..=0x23
            | 0x28..=0x2b
            | 0x30..=0x33
            | 0x38..=0x3b => {
                let _atomic = state.lock_prefix.then(|| {
                    ATOMIC_GUEST_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                });
                let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                if state.lock_prefix && matches!(decoded.operand, Operand::Register(_)) {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: 0xf0,
                    });
                }
                let operation = opcode >> 3;
                let width = if opcode & 1 == 0 { 1 } else { size };
                let (destination, source) = if opcode & 2 == 0 {
                    (decoded.operand, Operand::Register(decoded.reg))
                } else {
                    (Operand::Register(decoded.reg), decoded.operand)
                };
                let left = read_operand(memory, destination, width, state, rex_present)?;
                let right = read_operand(memory, source, width, state, rex_present)?;
                let result = alu(operation, left, right, width, state);
                if operation != 7 {
                    write_operand(memory, destination, width, result, state, rex_present)?;
                }
                state.rip = cursor.address;
            }
            0x84 | 0x85 => {
                let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                let width = if opcode == 0x84 { 1 } else { size };
                let left = read_operand(memory, decoded.operand, width, state, rex_present)?;
                let right = read_operand(
                    memory,
                    Operand::Register(decoded.reg),
                    width,
                    state,
                    rex_present,
                )?;
                logical_flags(left & right, width, state);
                state.rip = cursor.address;
            }
            0x86 | 0x87 => {
                let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                // XCHG with memory is lockable; with a register destination the
                // prefix is invalid, as it is for every other register form.
                if state.lock_prefix && matches!(decoded.operand, Operand::Register(_)) {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: 0xf0,
                    });
                }
                let _atomic = matches!(decoded.operand, Operand::Memory(_)).then(|| {
                    ATOMIC_GUEST_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                });
                let width = if opcode == 0x86 { 1 } else { size };
                let left = read_operand(memory, decoded.operand, width, state, rex_present)?;
                let right = read_operand(
                    memory,
                    Operand::Register(decoded.reg),
                    width,
                    state,
                    rex_present,
                )?;
                write_operand(memory, decoded.operand, width, right, state, rex_present)?;
                write_register(state, decoded.reg, width, left, rex_present);
                state.rip = cursor.address;
            }
            0x80 | 0x81 | 0x83 => {
                let _atomic = state.lock_prefix.then(|| {
                    ATOMIC_GUEST_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                });
                let immediate_length = if opcode == 0x81 && size == 2 {
                    2
                } else if opcode == 0x81 {
                    4
                } else {
                    1
                };
                let decoded =
                    decode_modrm_with_immediate(memory, &mut cursor, rex, state, immediate_length)?;
                if state.lock_prefix && matches!(decoded.operand, Operand::Register(_)) {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: 0xf0,
                    });
                }
                let width = if opcode == 0x80 { 1 } else { size };
                let left = read_operand(memory, decoded.operand, width, state, rex_present)?;
                let right = match opcode {
                    0x80 => u64::from(cursor.u8(memory)?),
                    0x83 => cursor.u8(memory)? as i8 as i64 as u64,
                    _ if width == 2 => u64::from(cursor.u16(memory)?),
                    _ => {
                        let raw = cursor.u32(memory)?;
                        if width == 8 {
                            raw as i32 as i64 as u64
                        } else {
                            u64::from(raw)
                        }
                    }
                };
                let result = alu(decoded.reg, left, right, width, state);
                if decoded.reg != 7 {
                    write_operand(memory, decoded.operand, width, result, state, rex_present)?;
                }
                state.rip = cursor.address;
            }
            0x04 | 0x0c | 0x14 | 0x1c | 0x24 | 0x2c | 0x34 | 0x3c => {
                let operation = opcode >> 3;
                let left = state.registers[GuestState::RAX] & 0xff;
                let right = u64::from(cursor.u8(memory)?);
                let result = alu(operation, left, right, 1, state);
                if operation != 7 {
                    write_register(state, 0, 1, result, rex_present);
                }
                state.rip = cursor.address;
            }
            0x05 | 0x0d | 0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d => {
                let operation = opcode >> 3;
                let left = read_operand(memory, Operand::Register(0), size, state, rex_present)?;
                let right = if size == 2 {
                    u64::from(cursor.u16(memory)?)
                } else {
                    let raw = cursor.u32(memory)?;
                    if size == 8 {
                        raw as i32 as i64 as u64
                    } else {
                        u64::from(raw)
                    }
                };
                let result = alu(operation, left, right, size, state);
                if operation != 7 {
                    write_operand(
                        memory,
                        Operand::Register(0),
                        size,
                        result,
                        state,
                        rex_present,
                    )?;
                }
                state.rip = cursor.address;
            }
            0xa8 | 0xa9 => {
                let width = if opcode == 0xa8 { 1 } else { size };
                let left = read_operand(memory, Operand::Register(0), width, state, rex_present)?;
                let right = if width == 1 {
                    u64::from(cursor.u8(memory)?)
                } else {
                    let raw = cursor.u32(memory)?;
                    if width == 8 {
                        raw as i32 as i64 as u64
                    } else {
                        u64::from(raw)
                    }
                };
                logical_flags(left & right, width, state);
                state.rip = cursor.address;
            }
            0xc0 | 0xc1 | 0xd0 | 0xd1 | 0xd2 | 0xd3 => {
                let decoded = decode_modrm_with_immediate(
                    memory,
                    &mut cursor,
                    rex,
                    state,
                    if matches!(opcode, 0xc0 | 0xc1) { 1 } else { 0 },
                )?;
                let width = if opcode & 1 == 0 { 1 } else { size };
                let count = match opcode {
                    0xc0 | 0xc1 => u64::from(cursor.u8(memory)?),
                    0xd0 | 0xd1 => 1,
                    _ => state.registers[1] & 0x3f,
                };
                let value = read_operand(memory, decoded.operand, width, state, rex_present)?;
                let result = shift(decoded.reg, value, count, width, state);
                write_operand(memory, decoded.operand, width, result, state, rex_present)?;
                state.rip = cursor.address;
            }
            0xf6 | 0xf7 => {
                let mut decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                let width = if opcode == 0xf6 { 1 } else { size };
                let value = read_operand(memory, decoded.operand, width, state, rex_present)?;
                match decoded.reg {
                    0 => {
                        decoded.adjust_for_immediate(if width == 1 {
                            1
                        } else if width == 2 {
                            2
                        } else {
                            4
                        });
                        let immediate = if width == 1 {
                            u64::from(cursor.u8(memory)?)
                        } else if width == 2 {
                            u64::from(cursor.u16(memory)?)
                        } else {
                            let raw = cursor.u32(memory)?;
                            if width == 8 {
                                raw as i32 as i64 as u64
                            } else {
                                u64::from(raw)
                            }
                        };
                        logical_flags(value & immediate, width, state);
                    }
                    2 => {
                        let result = !value & mask(width);
                        write_operand(memory, decoded.operand, width, result, state, rex_present)?;
                    }
                    3 => {
                        let result = alu(5, 0, value, width, state);
                        write_operand(memory, decoded.operand, width, result, state, rex_present)?;
                    }
                    4 => multiply(value, width, false, state)?,
                    5 => multiply(value, width, true, state)?,
                    6 => divide(value, width, false, state)?,
                    7 => divide(value, width, true, state)?,
                    _ => return Err(CpuError::Unsupported { rip: start, opcode }),
                }
                state.rip = cursor.address;
            }
            0x69 | 0x6b => {
                let immediate_len = if opcode == 0x6b {
                    1
                } else if size == 2 {
                    2
                } else {
                    4
                };
                let decoded =
                    decode_modrm_with_immediate(memory, &mut cursor, rex, state, immediate_len)?;
                let source = read_operand(memory, decoded.operand, size, state, rex_present)?;
                let immediate = if opcode == 0x6b {
                    cursor.u8(memory)? as i8 as i64 as u64
                } else if size == 2 {
                    cursor.u16(memory)? as i16 as i64 as u64
                } else {
                    let raw = cursor.u32(memory)?;
                    if size == 8 {
                        raw as i32 as i64 as u64
                    } else {
                        u64::from(raw)
                    }
                };
                let (left, right) = if size == 8 {
                    (source as i64, immediate as i64)
                } else if size == 2 {
                    (source as u16 as i16 as i64, immediate as u16 as i16 as i64)
                } else {
                    (source as u32 as i32 as i64, immediate as u32 as i32 as i64)
                };
                let product = left.wrapping_mul(right) as u64;
                write_operand(
                    memory,
                    Operand::Register(decoded.reg),
                    size,
                    product,
                    state,
                    rex_present,
                )?;
                set_imul_flags(state, size, left as u64, right as u64);
                state.rip = cursor.address;
            }
            0xfe => {
                let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                let value = read_operand(memory, decoded.operand, 1, state, rex_present)?;
                let result = match decoded.reg {
                    0 => inc_dec(value, 1, state, true),
                    1 => inc_dec(value, 1, state, false),
                    _ => return Err(CpuError::Unsupported { rip: start, opcode }),
                };
                write_operand(memory, decoded.operand, 1, result, state, rex_present)?;
                state.rip = cursor.address;
            }
            0xff => {
                let _atomic = state.lock_prefix.then(|| {
                    ATOMIC_GUEST_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                });
                let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                // Only INC/DEC have an atomic memory form here; CALL/JMP/PUSH do not.
                if state.lock_prefix && !matches!(decoded.reg, 0 | 1) {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: 0xf0,
                    });
                }
                if state.lock_prefix && matches!(decoded.operand, Operand::Register(_)) {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: 0xf0,
                    });
                }
                // In long mode a near call/jmp/push has a 64-bit default operand size, so the
                // IAT/GOT slot is read as a full 64-bit token even without REX.W.
                let branch_size = 8;
                match decoded.reg {
                    0 | 1 => {
                        let value =
                            read_operand(memory, decoded.operand, size, state, rex_present)?;
                        let result = inc_dec(value, size, state, decoded.reg == 0);
                        write_operand(memory, decoded.operand, size, result, state, rex_present)?;
                        state.rip = cursor.address;
                    }
                    2 => {
                        let target =
                            read_operand(memory, decoded.operand, branch_size, state, rex_present)?;
                        push_u64(memory, state, cursor.address)?;
                        state.rip = target;
                    }
                    4 => {
                        state.rip =
                            read_operand(memory, decoded.operand, branch_size, state, rex_present)?;
                    }
                    6 => {
                        let value =
                            read_operand(memory, decoded.operand, branch_size, state, rex_present)?;
                        push_u64(memory, state, value)?;
                        state.rip = cursor.address;
                    }
                    _ => return Err(CpuError::Unsupported { rip: start, opcode }),
                }
            }
            0x0f => {
                let second = cursor.u8(memory)?;
                // MOVBE is the only three-byte 0F 38 form modelled here. Both directions
                // require a memory operand; the register/register encoding is invalid and must
                // not be accepted as an ordinary move.
                if second == 0x38 {
                    if lock_prefix || repeat.is_some() {
                        return Err(CpuError::Unsupported {
                            rip: start,
                            opcode: second,
                        });
                    }
                    let third = cursor.u8(memory)?;
                    let width = if operand_override {
                        2
                    } else if rex & 0x08 != 0 {
                        8
                    } else {
                        4
                    };
                    let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                    let Operand::Memory(address) = decoded.operand else {
                        return Err(CpuError::Unsupported {
                            rip: start,
                            opcode: third,
                        });
                    };
                    match third {
                        0xf0 => {
                            let value = byte_swap(read_value(memory, address, width)?, width);
                            write_register(state, decoded.reg, width, value, rex_present);
                        }
                        0xf1 => {
                            let value = byte_swap(
                                read_register(state, decoded.reg, width, rex_present),
                                width,
                            );
                            write_value(memory, address, width, value)?;
                        }
                        _ => {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: third,
                            })
                        }
                    }
                    state.rip = cursor.address;
                    return Ok(Step::Next);
                }
                if lock_prefix && !matches!(second, 0xb0 | 0xb1 | 0xc0 | 0xc1 | 0xc7) {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: 0xf0,
                    });
                }
                // 66 and REP/F2/F3 change the meaning of most 0F forms. Only the verified SSE
                // encodings (which inspect the exact combination themselves) and the 66-prefixed
                // multi-byte NOP may carry them; every other form is rejected, not mis-decoded by
                // ignoring the prefix.
                let sse = matches!(
                    second,
                    0x10 | 0x11
                        | 0x28
                        | 0x29
                        | 0x57
                        | 0x58
                        | 0x2e
                        | 0x2f
                        | 0x60
                        | 0x6e
                        | 0x7e
                        | 0x6f
                        | 0x70
                        | 0x74
                        | 0x7f
                        | 0xd7
                        | 0xeb
                        | 0xef
                );
                let has_bit_count_prefix = repeat == Some(0xf3)
                    && !operand_override
                    && matches!(second, 0xb8 | 0xbc | 0xbd);
                let fsgsbase = repeat == Some(0xf3) && !operand_override && second == 0xae;
                // 66 0F AE /6 (memory) is CLWB, a cache-maintenance hint the interpreter
                // models as a no-op because guest memory is coherent host memory.
                let cacheline_writeback = operand_override && repeat.is_none() && second == 0xae;
                // A 66 prefix selects the real 16-bit form of CMOVcc, which this interpreter
                // models. SETcc, SHLD/SHRD and the rest still reject it.
                let word_conditional_move =
                    operand_override && repeat.is_none() && (0x40..=0x4f).contains(&second);
                // 66 names the real word forms of the locked exchange/add atomics.
                let word_atomic =
                    operand_override && repeat.is_none() && matches!(second, 0xb1 | 0xc1);
                if (repeat.is_some() || (operand_override && second != 0x1f))
                    && !sse
                    && !has_bit_count_prefix
                    && !fsgsbase
                    && !cacheline_writeback
                    && !word_conditional_move
                    && !word_atomic
                {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: second,
                    });
                }
                match second {
                    // CLZERO (AMD Zen): zero the 64-byte cache line that contains RAX. The
                    // low six address bits are ignored, RAX and RFLAGS stay unchanged.
                    0x01 => {
                        let modrm = cursor.u8(memory)?;
                        if modrm != 0xfc {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        }
                        let line = state.rax() & !0x3f;
                        memory.write(line, &[0_u8; 64])?;
                        state.rip = cursor.address;
                    }
                    // PREFETCHNTA/PREFETCHT0/PREFETCHT1/PREFETCHT2 are architectural hints.
                    // They consume ModR/M, SIB and displacement bytes but have no register or
                    // memory side effect, and a prefetch of an unmapped address must not fault.
                    0x18 => {
                        let _ = decode_modrm(memory, &mut cursor, rex, state)?;
                        state.rip = cursor.address;
                    }
                    // The register forms of the fence group have no ModR/M operand. LFENCE is
                    // /5, MFENCE /6 and SFENCE /7 with rm=0; other /0-/4 register forms are not
                    // valid memory fences and must not be silently treated as one.
                    0xae if !fsgsbase => {
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        if operand_override {
                            // CLWB only orders a write back to persistent memory. Guest memory is
                            // already coherent host RAM, so the hint has no work and must not
                            // touch or fault on the effective address.
                            if decoded.reg != 6 || matches!(decoded.operand, Operand::Register(_)) {
                                return Err(CpuError::Unsupported {
                                    rip: start,
                                    opcode: second,
                                });
                            }
                        } else {
                            let Operand::Register(index) = decoded.operand else {
                                return Err(CpuError::Unsupported {
                                    rip: start,
                                    opcode: second,
                                });
                            };
                            if index != 0 {
                                return Err(CpuError::Unsupported {
                                    rip: start,
                                    opcode: second,
                                });
                            }
                            match decoded.reg {
                                5 => fence(Ordering::Acquire),
                                6 => fence(Ordering::SeqCst),
                                7 => fence(Ordering::Release),
                                _ => {
                                    return Err(CpuError::Unsupported {
                                        rip: start,
                                        opcode: second,
                                    })
                                }
                            }
                        }
                        state.rip = cursor.address;
                    }
                    0xae if fsgsbase => {
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let Operand::Register(register) = decoded.operand else {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        };
                        let width = if rex & 0x08 != 0 { 8 } else { 4 };
                        match decoded.reg & 3 {
                            0 => write_register(state, register, width, state.fs_base, rex_present),
                            1 => write_register(state, register, width, state.gs_base, rex_present),
                            2 => {
                                state.fs_base = read_register(state, register, width, rex_present);
                            }
                            _ => {
                                state.gs_base = read_register(state, register, width, rex_present);
                            }
                        }
                        state.rip = cursor.address;
                    }
                    // XADD r/m, r: exchange, then add the original destination into it. The
                    // locked memory form is the guest reference-count increment/decrement.
                    0xc0 | 0xc1 => {
                        let _atomic = state.lock_prefix.then(|| {
                            ATOMIC_GUEST_LOCK
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                        });
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        if state.lock_prefix && matches!(decoded.operand, Operand::Register(_)) {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: 0xf0,
                            });
                        }
                        let width = if second == 0xc0 { 1 } else { size };
                        let original =
                            read_operand(memory, decoded.operand, width, state, rex_present)?;
                        let source = read_operand(
                            memory,
                            Operand::Register(decoded.reg),
                            width,
                            state,
                            rex_present,
                        )?;
                        let result = alu(0, original, source, width, state);
                        write_operand(memory, decoded.operand, width, result, state, rex_present)?;
                        write_register(state, decoded.reg, width, original, rex_present);
                        state.rip = cursor.address;
                    }
                    // POPCNT/LZCNT/TZCNT, selected by the mandatory F3 prefix.
                    0xb8 | 0xbc | 0xbd if has_bit_count_prefix => {
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let value =
                            read_operand(memory, decoded.operand, size, state, rex_present)?;
                        let result = match second {
                            0xb8 => value.count_ones() as u64,
                            0xbc => {
                                if size == 8 {
                                    value.trailing_zeros() as u64
                                } else {
                                    (value as u32).trailing_zeros() as u64
                                }
                            }
                            _ => {
                                if size == 8 {
                                    value.leading_zeros() as u64
                                } else {
                                    (value as u32).leading_zeros() as u64
                                }
                            }
                        };
                        write_register(state, decoded.reg, size, result, rex_present);
                        state.rflags &= !(flags::CF
                            | flags::PF
                            | flags::ZF
                            | flags::OF
                            | flags::SF
                            | flags::AF);
                        if result == 0 {
                            state.rflags |= flags::ZF;
                        }
                        if second != 0xb8 && value == 0 {
                            state.rflags |= flags::CF;
                        }
                        state.rip = cursor.address;
                    }
                    // BSF/BSR, the unprefixed forms. The CRT's byte-scan loops use BSF after
                    // PMOVMSKB to find the first matching byte.
                    0xbc | 0xbd => {
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let value =
                            read_operand(memory, decoded.operand, size, state, rex_present)?;
                        state.rflags &= !(flags::CF
                            | flags::PF
                            | flags::ZF
                            | flags::OF
                            | flags::SF
                            | flags::AF);
                        if value == 0 {
                            // Intel leaves the destination undefined on a zero source. This
                            // runtime keeps it unchanged and reports ZF, rather than inventing
                            // a bit index that does not exist.
                            state.rflags |= flags::ZF;
                        } else {
                            let index = match size {
                                // BSR publishes the index of the highest set bit, which is
                                // the width in bits minus one, minus the leading zero count.
                                8 => {
                                    if second == 0xbc {
                                        value.trailing_zeros()
                                    } else {
                                        63 - value.leading_zeros()
                                    }
                                }
                                4 => {
                                    let value = value as u32;
                                    if second == 0xbc {
                                        value.trailing_zeros()
                                    } else {
                                        31 - value.leading_zeros()
                                    }
                                }
                                _ => {
                                    let value = value as u16;
                                    if second == 0xbc {
                                        value.trailing_zeros()
                                    } else {
                                        15 - value.leading_zeros()
                                    }
                                }
                            };
                            write_register(state, decoded.reg, size, u64::from(index), rex_present);
                        }
                        state.rip = cursor.address;
                    }
                    // CMPXCHG r/m8, r8 and CMPXCHG r/m32/64, r32/64. The lock form is the
                    // common spinlock/refcount primitive; the guard makes the read/compare/write
                    // one atomic step for guest threads.
                    0xb0 | 0xb1 => {
                        let _atomic = state.lock_prefix.then(|| {
                            ATOMIC_GUEST_LOCK
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                        });
                        let width = if second == 0xb0 { 1 } else { size };
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        if state.lock_prefix && matches!(decoded.operand, Operand::Register(_)) {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        }
                        let value =
                            read_operand(memory, decoded.operand, width, state, rex_present)?;
                        let accumulator = read_register(state, 0, width, rex_present);
                        // Compare flags, then write only on equality. Do not write RAX when the
                        // comparison succeeds: the source operand is independent of the accumulator.
                        let _ = alu(5, accumulator, value, width, state);
                        if accumulator == value {
                            let source = read_operand(
                                memory,
                                Operand::Register(decoded.reg),
                                width,
                                state,
                                rex_present,
                            )?;
                            write_operand(
                                memory,
                                decoded.operand,
                                width,
                                source,
                                state,
                                rex_present,
                            )?;
                        } else {
                            write_register(state, 0, width, value, rex_present);
                        }
                        state.rip = cursor.address;
                    }
                    // SSE/SSE2 forms verified against the Intel encoding tables. The prefix
                    // combinations that would name a packed-double or scalar-single form this
                    // subset does not implement are rejected, not executed as their packed
                    // single-precision lookalike.
                    0x10 | 0x11 | 0x28 | 0x29 | 0x57 | 0x58 | 0x2e | 0x2f | 0x60 | 0x6e | 0x7e
                    | 0x6f | 0x70 | 0x74 | 0x7f | 0xd7 | 0xeb | 0xef => {
                        execute_sse(
                            memory,
                            &mut cursor,
                            rex,
                            state,
                            second,
                            operand_override,
                            repeat,
                            start,
                        )?;
                    }
                    // CPUID leaf in EAX, subleaf in ECX.
                    0xa2 => {
                        if repeat.is_some() {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        }
                        execute_cpuid(state);
                        state.rip = cursor.address;
                    }
                    // RDTSC: EDX:EAX from the virtual, monotonic timestamp counter.
                    0x31 => {
                        if repeat.is_some() {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        }
                        let value = self.tsc.next();
                        state.registers[GuestState::RAX] = value & 0xffff_ffff;
                        state.registers[GuestState::RDX] = value >> 32;
                        state.rip = cursor.address;
                    }
                    // Long NOPs: decode the operand and continue.
                    0x1f => {
                        let _ = decode_modrm(memory, &mut cursor, rex, state)?;
                        state.rip = cursor.address;
                    }
                    0x80..=0x8f => {
                        let displacement = cursor.i32(memory)?;
                        state.rip = if condition(second & 0x0f, state) {
                            cursor.address.wrapping_add(displacement as i64 as u64)
                        } else {
                            cursor.address
                        };
                    }
                    0xb6 | 0xb7 | 0xbe | 0xbf => {
                        let source_width = if second & 1 == 0 { 1 } else { 2 };
                        let signed = second >= 0xbe;
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let raw = read_operand(
                            memory,
                            decoded.operand,
                            source_width,
                            state,
                            rex_present,
                        )?;
                        let value = match (signed, source_width) {
                            (false, _) => raw,
                            (true, 1) => raw as u8 as i8 as i64 as u64,
                            (true, _) => raw as u16 as i16 as i64 as u64,
                        };
                        write_operand(
                            memory,
                            Operand::Register(decoded.reg),
                            size,
                            value,
                            state,
                            rex_present,
                        )?;
                        state.rip = cursor.address;
                    }
                    0xaf => {
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let left = read_operand(
                            memory,
                            Operand::Register(decoded.reg),
                            size,
                            state,
                            rex_present,
                        )?;
                        let right =
                            read_operand(memory, decoded.operand, size, state, rex_present)?;
                        let product = if size == 8 {
                            (left as i64).wrapping_mul(right as i64) as u64
                        } else if size == 2 {
                            (left as u16 as i16).wrapping_mul(right as u16 as i16) as u16 as u64
                        } else {
                            (left as u32 as i32).wrapping_mul(right as u32 as i32) as u32 as u64
                        };
                        write_operand(
                            memory,
                            Operand::Register(decoded.reg),
                            size,
                            product,
                            state,
                            rex_present,
                        )?;
                        set_imul_flags(state, size, left, right);
                        state.rip = cursor.address;
                    }
                    // BT/BTS/BTR/BTC r/m32/64, imm8. Group 8 sub-opcodes 4..7. The immediate
                    // can address beyond one operand for a memory destination; that is part of
                    // the instruction, not a decoder error.
                    0xba => {
                        let decoded =
                            decode_modrm_with_immediate(memory, &mut cursor, rex, state, 1)?;
                        let operation = decoded.reg & 7;
                        if !(4..=7).contains(&operation) {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        }
                        let immediate = u64::from(cursor.u8(memory)?);
                        let bits = u64::from(bit_count(size));
                        let (operand, bit) = match decoded.operand {
                            Operand::Memory(address) => {
                                let word = immediate / bits;
                                let offset =
                                    word.checked_mul(u64::from(size)).ok_or_else(|| {
                                        CpuError::Host(format!(
                                            "bit test address overflows at 0x{address:x}"
                                        ))
                                    })?;
                                let address = address.checked_add(offset).ok_or_else(|| {
                                    CpuError::Host(format!(
                                        "bit test address overflows at 0x{address:x}"
                                    ))
                                })?;
                                (Operand::Memory(address), immediate % bits)
                            }
                            operand => (operand, immediate & (bits - 1)),
                        };
                        let value = read_operand(memory, operand, size, state, rex_present)?;
                        let mask = 1_u64 << bit;
                        state.rflags = (state.rflags & !flags::CF)
                            | if value & mask != 0 { flags::CF } else { 0 };
                        let updated = match operation {
                            5 => Some(value | mask),
                            6 => Some(value & !mask),
                            7 => Some(value ^ mask),
                            _ => None,
                        };
                        if let Some(updated) = updated {
                            write_operand(memory, operand, size, updated, state, rex_present)?;
                        }
                        state.rip = cursor.address;
                    }
                    // BT/BTS/BTR/BTC r/m32/64, r32/64. The index is in ModR/M.reg; the base is
                    // the r/m operand. A memory base is a bit string, so the index selects both a
                    // word and a bit within it.
                    0xa3 | 0xab | 0xb3 | 0xbb => {
                        if state.lock_prefix {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        }
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let index = read_operand(
                            memory,
                            Operand::Register(decoded.reg),
                            size,
                            state,
                            rex_present,
                        )?;
                        let bits = u64::from(bit_count(size));
                        let (operand, bit) = match decoded.operand {
                            Operand::Memory(address) => {
                                let word = index / bits;
                                let offset =
                                    word.checked_mul(u64::from(size)).ok_or_else(|| {
                                        CpuError::Host(format!(
                                            "bit test address overflows at 0x{address:x}"
                                        ))
                                    })?;
                                let address = address.checked_add(offset).ok_or_else(|| {
                                    CpuError::Host(format!(
                                        "bit test address overflows at 0x{address:x}"
                                    ))
                                })?;
                                (Operand::Memory(address), index % bits)
                            }
                            operand => (operand, index & (bits - 1)),
                        };
                        let value = read_operand(memory, operand, size, state, rex_present)?;
                        let mask = 1_u64 << bit;
                        state.rflags = (state.rflags & !flags::CF)
                            | if value & mask != 0 { flags::CF } else { 0 };
                        let updated = match second {
                            0xab => Some(value | mask),
                            0xb3 => Some(value & !mask),
                            0xbb => Some(value ^ mask),
                            _ => None,
                        };
                        if let Some(updated) = updated {
                            write_operand(memory, operand, size, updated, state, rex_present)?;
                        }
                        state.rip = cursor.address;
                    }
                    // CMOVcc r16/32/64, r/m16/32/64. The source is read unconditionally, as
                    // the architecture does; the destination is written only when the condition
                    // holds. A 66 prefix selects the 16-bit form and leaves the upper 48 bits
                    // of the destination register unchanged.
                    0x40..=0x4f => {
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let value =
                            read_operand(memory, decoded.operand, size, state, rex_present)?;
                        if condition(second & 0x0f, state) {
                            write_operand(
                                memory,
                                Operand::Register(decoded.reg),
                                size,
                                value,
                                state,
                                rex_present,
                            )?;
                        }
                        state.rip = cursor.address;
                    }
                    // SETcc r/m8.
                    0x90..=0x9f => {
                        if operand_override {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        }
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let value = u64::from(condition(second & 0x0f, state));
                        write_operand(memory, decoded.operand, 1, value, state, rex_present)?;
                        state.rip = cursor.address;
                    }
                    // SHLD/SHRD r/m32/64, r32/64, imm8 | CL.
                    0xa4 | 0xa5 | 0xac | 0xad => {
                        if operand_override {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        }
                        let decoded = decode_modrm_with_immediate(
                            memory,
                            &mut cursor,
                            rex,
                            state,
                            if second & 1 == 0 { 1 } else { 0 },
                        )?;
                        let count = if second & 1 == 0 {
                            u64::from(cursor.u8(memory)?)
                        } else {
                            read_register(state, 1, 1, rex_present) & 0xff
                        };
                        let destination =
                            read_operand(memory, decoded.operand, size, state, rex_present)?;
                        let source = read_operand(
                            memory,
                            Operand::Register(decoded.reg),
                            size,
                            state,
                            rex_present,
                        )?;
                        let result = shift_double(
                            destination,
                            source,
                            count,
                            size,
                            matches!(second, 0xa4 | 0xa5),
                            state,
                        );
                        write_operand(memory, decoded.operand, size, result, state, rex_present)?;
                        state.rip = cursor.address;
                    }
                    // CMPXCHG8B m64 (/0) and CMPXCHG16B m128 (/1) compare EDX:EAX or
                    // RDX:RAX with memory, store ECX:EBX or RCX:RBX on equality, and load the
                    // memory value into the accumulator pair on mismatch. Only ZF is defined;
                    // the other arithmetic flags keep their previous values here.
                    0xc7 => {
                        let _atomic = state.lock_prefix.then(|| {
                            ATOMIC_GUEST_LOCK
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                        });
                        let decoded = decode_modrm(memory, &mut cursor, rex, state)?;
                        let Operand::Memory(address) = decoded.operand else {
                            return Err(CpuError::Unsupported {
                                rip: start,
                                opcode: second,
                            });
                        };
                        match decoded.reg {
                            0 => {
                                let mut raw = [0_u8; 8];
                                memory.read(address, &mut raw)?;
                                let value = u64::from_le_bytes(raw);
                                let expected = ((state.registers[2] as u32 as u64) << 32)
                                    | (state.registers[0] as u32 as u64);
                                state.rflags &= !flags::ZF;
                                if expected == value {
                                    state.rflags |= flags::ZF;
                                    let replacement = ((state.registers[1] as u32 as u64) << 32)
                                        | (state.registers[3] as u32 as u64);
                                    memory.write(address, &replacement.to_le_bytes())?;
                                } else {
                                    state.registers[0] = (state.registers[0]
                                        & 0xffff_ffff_0000_0000)
                                        | (value & 0xffff_ffff);
                                    state.registers[2] = (state.registers[2]
                                        & 0xffff_ffff_0000_0000)
                                        | (value >> 32);
                                }
                            }
                            1 if rex & 0x08 != 0 => {
                                let mut raw = [0_u8; 16];
                                memory.read(address, &mut raw)?;
                                let low = u64::from_le_bytes(raw[..8].try_into().expect("low"));
                                let high = u64::from_le_bytes(raw[8..].try_into().expect("high"));
                                state.rflags &= !flags::ZF;
                                if state.registers[0] == low && state.registers[2] == high {
                                    state.rflags |= flags::ZF;
                                    let mut replacement = [0_u8; 16];
                                    replacement[..8]
                                        .copy_from_slice(&state.registers[3].to_le_bytes());
                                    replacement[8..]
                                        .copy_from_slice(&state.registers[1].to_le_bytes());
                                    memory.write(address, &replacement)?;
                                } else {
                                    state.registers[0] = low;
                                    state.registers[2] = high;
                                }
                            }
                            _ => {
                                return Err(CpuError::Unsupported {
                                    rip: start,
                                    opcode: second,
                                })
                            }
                        }
                        state.rip = cursor.address;
                    }
                    // BSWAP r32/64.
                    0xc8..=0xcf => {
                        let index = (second & 7) | rex_extension(rex, 0x01);
                        let value = state.registers[usize::from(index & 15)];
                        let swapped = if size == 8 {
                            value.swap_bytes()
                        } else {
                            u64::from((value as u32).swap_bytes())
                        };
                        write_register(state, index, size, swapped, rex_present);
                        state.rip = cursor.address;
                    }
                    other => {
                        return Err(CpuError::Unsupported {
                            rip: start,
                            opcode: other,
                        })
                    }
                }
            }
            // INT3 is a defined x86 instruction, not an unknown opcode. A real CPU raises
            // breakpoint exception #BP; because this runtime has no guest IDT or exception
            // model it stops here, preserving the full register file for the diagnostic. It
            // never advances RIP and never pretends the breakpoint returned.
            0xcc => {
                return Err(CpuError::Breakpoint {
                    rip: start,
                    registers: Box::new(state.clone()),
                    context: None,
                })
            }
            _ => return Err(CpuError::Unsupported { rip: start, opcode }),
        }
        Ok(Step::Next)
    }
}

impl CpuBackend for Interpreter {
    fn run(&mut self, image: &mut LoadedImage) -> Result<RunResult, CpuError> {
        let entry = image.entry;
        self.execute(&mut CachedImageMemory::new(image), entry)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Next,
    Halt,
}

/// A decoded memory or register operand.
#[derive(Clone, Copy, Debug)]
enum Operand {
    /// A general-purpose register index, 0..=15.
    Register(u8),
    /// A resolved guest address.
    Memory(u64),
}

struct Decoded {
    /// The ModR/M `reg` field, extended by REX.R.
    reg: u8,
    operand: Operand,
    /// Whether the operand address was formed relative to RIP. Instructions that carry an
    /// immediate must add its length to the address after decoding; see
    /// [`decode_modrm_with_immediate`].
    rip_relative: bool,
}

impl Decoded {
    /// The RIP-relative base is the address after the complete instruction, including an
    /// immediate that follows the ModR/M bytes. Decoders that learn the group number only after
    /// reading ModR/M use this to apply that adjustment once they know the immediate length.
    fn adjust_for_immediate(&mut self, immediate_len: u64) {
        if self.rip_relative {
            if let Operand::Memory(address) = &mut self.operand {
                *address = address.wrapping_add(immediate_len);
            }
        }
    }
}

/// A CPU execution failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuError {
    Memory {
        rip: u64,
        length: usize,
    },
    Unsupported {
        rip: u64,
        opcode: u8,
    },
    /// A guest `int3` (0xCC). x86 delivers breakpoint exception `#BP`; this runtime has no guest
    /// IDT or exception model, so it stops and preserves the complete register file rather than
    /// treating the byte as an unknown opcode or advancing RIP past it.
    Breakpoint {
        rip: u64,
        registers: Box<GuestState>,
        /// Set when a host-mediated nested guest call (a CRT initializer, for example) reached
        /// the breakpoint, so the report keeps the context that was executing.
        context: Option<String>,
    },
    AddressOverflow {
        rip: u64,
    },
    InstructionLimit(u64),
    DivisionByZero {
        rip: u64,
    },
    DivisionOverflow {
        rip: u64,
    },
    Misaligned {
        rip: u64,
        address: u64,
        needed: u64,
    },
    Host(String),
}

impl fmt::Display for CpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory { rip, length } => {
                write!(f, "guest memory at 0x{rip:x} cannot supply {length} bytes")
            }
            Self::Unsupported { rip, opcode } => {
                write!(f, "unsupported opcode 0x{opcode:02x} at 0x{rip:x}")
            }
            Self::Breakpoint { rip, context, .. } => match context {
                Some(context) => write!(f, "guest breakpoint (int3) at 0x{rip:x} ({context})"),
                None => write!(f, "guest breakpoint (int3) at 0x{rip:x}"),
            },
            Self::AddressOverflow { rip } => {
                write!(f, "instruction address overflows at 0x{rip:x}")
            }
            Self::InstructionLimit(limit) => write!(f, "instruction limit of {limit} reached"),
            Self::DivisionByZero { rip } => write!(f, "division by zero at 0x{rip:x}"),
            Self::DivisionOverflow { rip } => write!(f, "division overflow at 0x{rip:x}"),
            Self::Misaligned {
                rip,
                address,
                needed,
            } => write!(
                f,
                "aligned SSE access needs {needed} bytes at 0x{address:x} (instruction 0x{rip:x})"
            ),
            Self::Host(message) => write!(f, "host call failed: {message}"),
        }
    }
}

impl UnsupportedDiagnostic {
    fn capture(
        memory: &dyn Memory,
        rip: u64,
        opcode: u8,
        state: &GuestState,
        instructions: u64,
    ) -> Self {
        let mut bytes = Vec::new();
        for length in (1..=15).rev() {
            let mut candidate = vec![0_u8; length];
            if memory.fetch(rip, &mut candidate).is_ok() {
                bytes = candidate;
                break;
            }
        }
        // Unsupported errors are emitted before the instruction writes its destination. Cloning
        // here preserves the instruction-start register and flag state; only RIP needs repair
        // because the caller may already have advanced it.
        let mut state = state.clone();
        state.rip = rip;
        Self {
            rip,
            opcode,
            bytes,
            state,
            instructions,
        }
    }
}

impl CpuError {
    /// Adds context to an error from a host-mediated nested guest call. A breakpoint keeps its
    /// RIP and register snapshot and only gains the context; every other error becomes a
    /// [`CpuError::Host`] with the same text the callers previously built by hand.
    pub fn with_context(self, context: impl FnOnce() -> String) -> Self {
        let context = context();
        match self {
            Self::Breakpoint { rip, registers, .. } => Self::Breakpoint {
                rip,
                registers,
                context: Some(context),
            },
            other => Self::Host(format!("{context}: {other}")),
        }
    }
}

impl std::error::Error for CpuError {}

struct InstructionCache {
    start: u64,
    bytes: [u8; Self::WINDOW],
    len: usize,
    epoch: Option<u64>,
    valid: bool,
}

impl InstructionCache {
    const WINDOW: usize = 1024;

    fn new() -> Self {
        Self {
            start: 0,
            bytes: [0; Self::WINDOW],
            len: 0,
            epoch: None,
            valid: false,
        }
    }

    fn invalidate(&mut self) {
        self.valid = false;
        self.len = 0;
        self.epoch = None;
    }
}

impl Default for InstructionCache {
    fn default() -> Self {
        Self::new()
    }
}

struct Cursor<'a> {
    address: u64,
    cache: &'a mut InstructionCache,
    epoch: Option<u64>,
}

impl<'a> Cursor<'a> {
    /// Legacy per-instruction fallback window for memories without an executable epoch.
    const FALLBACK_WINDOW: usize = 16;

    #[inline]
    fn new(cache: &'a mut InstructionCache, address: u64, epoch: Option<u64>) -> Self {
        if epoch.is_none() || !cache.valid || cache.epoch != epoch {
            // A write or protection change advanced the shared epoch, or this memory cannot
            // report one. Drop the window before the next fetch.
            cache.invalidate();
        }
        Self {
            address,
            cache,
            epoch,
        }
    }

    /// Refills the window when the next read is not already covered. A wide fetch can fail at
    /// the end of an executable page even though the instruction itself fits; the caller falls
    /// back to an exact-width fetch, preserving the execute-permission boundary.
    fn refill(&mut self, memory: &dyn Memory) -> bool {
        let cache = &mut *self.cache;
        if let Some(epoch) = self.epoch {
            for size in [InstructionCache::WINDOW, 256, 64, Self::FALLBACK_WINDOW] {
                if memory.fetch(self.address, &mut cache.bytes[..size]).is_ok() {
                    cache.start = self.address;
                    cache.len = size;
                    cache.epoch = Some(epoch);
                    cache.valid = true;
                    return true;
                }
            }
            cache.valid = false;
            cache.len = 0;
            return false;
        }
        let mut window = [0_u8; Self::FALLBACK_WINDOW];
        if memory.fetch(self.address, &mut window).is_ok() {
            cache.start = self.address;
            cache.bytes[..Self::FALLBACK_WINDOW].copy_from_slice(&window);
            cache.len = Self::FALLBACK_WINDOW;
            cache.valid = true;
            true
        } else {
            cache.valid = false;
            cache.len = 0;
            false
        }
    }

    /// Every byte consumed by the decoder is instruction-stream data: the opcode, prefixes,
    /// ModR/M, SIB and displacement/immediate bytes. Fetching all of them prevents an instruction
    /// from starting in RX memory and continuing into a neighbouring data page.
    #[inline(always)]
    fn bytes<const N: usize>(&mut self, memory: &dyn Memory) -> Result<[u8; N], CpuError> {
        let cache = &*self.cache;
        let offset = self.address.wrapping_sub(cache.start) as usize;
        if cache.valid && offset.checked_add(N).is_some_and(|end| end <= cache.len) {
            let value = cache.bytes[offset..offset + N]
                .try_into()
                .expect("the window covers the requested width");
            self.address = self.address.wrapping_add(N as u64);
            return Ok(value);
        }
        if self.refill(memory) {
            let offset = self.address.wrapping_sub(self.cache.start) as usize;
            let value = self.cache.bytes[offset..offset + N]
                .try_into()
                .expect("the refilled window covers the requested width");
            self.address = self.address.wrapping_add(N as u64);
            return Ok(value);
        }
        let mut exact = [0_u8; N];
        memory.fetch(self.address, &mut exact)?;
        self.address = self.address.wrapping_add(N as u64);
        Ok(exact)
    }

    #[inline(always)]
    fn u8(&mut self, memory: &dyn Memory) -> Result<u8, CpuError> {
        Ok(self.bytes::<1>(memory)?[0])
    }

    /// Looks at the next instruction byte without advancing the cursor. The fast paths use this
    /// to inspect a 0x0f second byte or a 0xfe/0xff ModR/M before consuming it. On a cache miss,
    /// refill the window so the following consume does not fetch the same address again.
    #[inline(always)]
    fn peek_u8(&mut self, memory: &dyn Memory) -> Result<u8, CpuError> {
        let cache = &*self.cache;
        let offset = self.address.wrapping_sub(cache.start) as usize;
        if cache.valid && cache.len > offset {
            return Ok(cache.bytes[offset]);
        }
        if self.refill(memory) {
            let offset = self.address.wrapping_sub(self.cache.start) as usize;
            if self.cache.len > offset {
                return Ok(self.cache.bytes[offset]);
            }
        }
        let mut exact = [0_u8; 1];
        memory.fetch(self.address, &mut exact)?;
        Ok(exact[0])
    }

    #[inline(always)]
    fn u16(&mut self, memory: &dyn Memory) -> Result<u16, CpuError> {
        Ok(u16::from_le_bytes(self.bytes::<2>(memory)?))
    }

    #[inline(always)]
    fn u32(&mut self, memory: &dyn Memory) -> Result<u32, CpuError> {
        Ok(u32::from_le_bytes(self.bytes::<4>(memory)?))
    }

    #[inline(always)]
    fn i32(&mut self, memory: &dyn Memory) -> Result<i32, CpuError> {
        Ok(self.u32(memory)? as i32)
    }

    #[inline(always)]
    fn u64(&mut self, memory: &dyn Memory) -> Result<u64, CpuError> {
        Ok(u64::from_le_bytes(self.bytes::<8>(memory)?))
    }
}

fn rex_extension(rex: u8, bit: u8) -> u8 {
    if rex & bit != 0 {
        8
    } else {
        0
    }
}

fn byte_swap(value: u64, width: u8) -> u64 {
    match width {
        2 => u64::from((value as u16).swap_bytes()),
        4 => u64::from((value as u32).swap_bytes()),
        8 => value.swap_bytes(),
        _ => value,
    }
}

#[inline]
fn mask(size: u8) -> u64 {
    match size {
        1 => 0xff,
        2 => 0xffff,
        4 => 0xffff_ffff,
        _ => u64::MAX,
    }
}

#[inline]
fn bit_count(size: u8) -> u32 {
    u32::from(size) * 8
}

/// Lean ModR/M decoder for the plain-prefix fast path. `state.active_segment` is always `None`
/// there, so segment-base adjustment is omitted. It handles every ModR/M, SIB and RIP-relative
/// form the full decoder accepts and is only called after the opcode is known to be supported.
#[inline(always)]
fn decode_modrm_fast(
    memory: &dyn Memory,
    cursor: &mut Cursor<'_>,
    rex: u8,
    state: &GuestState,
    immediate_len: u64,
) -> Result<Decoded, CpuError> {
    let byte = cursor.u8(memory)?;
    let mode = byte >> 6;
    let reg = ((byte >> 3) & 7) | rex_extension(rex, 0x04);
    let rm = byte & 7;
    if mode == 3 {
        let index = rm | rex_extension(rex, 0x01);
        return Ok(Decoded {
            reg,
            operand: Operand::Register(index),
            rip_relative: false,
        });
    }

    let mut address: u64;
    let mut has_base = true;
    if rm == 4 {
        let sib = cursor.u8(memory)?;
        let scale = 1_u64 << (sib >> 6);
        let index_field = (sib >> 3) & 7;
        let base_field = sib & 7;
        let index_value = if index_field == 4 && rex & 0x02 == 0 {
            0
        } else {
            let index = index_field | rex_extension(rex, 0x02);
            state.registers[usize::from(index & 15)]
        };
        if base_field == 5 && mode == 0 {
            has_base = false;
            address = index_value.wrapping_mul(scale);
        } else {
            let base = base_field | rex_extension(rex, 0x01);
            address = state.registers[usize::from(base & 15)]
                .wrapping_add(index_value.wrapping_mul(scale));
        }
    } else if rm == 5 && mode == 0 {
        has_base = false;
        address = 0;
    } else {
        let base = rm | rex_extension(rex, 0x01);
        address = state.registers[usize::from(base & 15)];
    }

    let displacement = match mode {
        0 if has_base => 0,
        0 => i64::from(cursor.i32(memory)?),
        1 => i64::from(cursor.u8(memory)? as i8),
        _ => i64::from(cursor.i32(memory)?),
    };
    if mode == 0 && rm == 5 {
        address = cursor
            .address
            .wrapping_add(immediate_len)
            .wrapping_add(displacement as u64);
    } else {
        address = address.wrapping_add(displacement as u64);
    }
    Ok(Decoded {
        reg,
        operand: Operand::Memory(address),
        rip_relative: mode == 0 && rm == 5,
    })
}

/// Executes the common plain-prefix (no 0x66, repeat, segment, address or lock prefix)
/// instructions. Returning `None` leaves the cursor after the opcode/prefixes so the full decoder
/// can handle the instruction without any state having changed.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn fast_step(
    opcode: u8,
    rex: u8,
    rex_present: bool,
    size: u8,
    cursor: &mut Cursor<'_>,
    memory: &mut dyn Memory,
    state: &mut GuestState,
    start: u64,
) -> Result<Option<Step>, CpuError> {
    match opcode {
        // MOV r, r/m; MOV r/m, r (byte and 32/64-bit forms).
        0x88..=0x8b => {
            let decoded = decode_modrm_fast(memory, cursor, rex, state, 0)?;
            let width = if opcode & 1 == 0 { 1 } else { size };
            let (destination, source) = if opcode & 2 == 0 {
                (decoded.operand, Operand::Register(decoded.reg))
            } else {
                (Operand::Register(decoded.reg), decoded.operand)
            };
            let value = read_operand(memory, source, width, state, rex_present)?;
            write_operand(memory, destination, width, value, state, rex_present)?;
            state.rip = cursor.address;
        }
        // LEA r, m.
        0x8d => {
            let decoded = decode_modrm_fast(memory, cursor, rex, state, 0)?;
            let Operand::Memory(address) = decoded.operand else {
                return Err(CpuError::Unsupported { rip: start, opcode });
            };
            write_register(state, decoded.reg, size, address, rex_present);
            state.rip = cursor.address;
        }
        // TEST r/m, r.
        0x84 | 0x85 => {
            let decoded = decode_modrm_fast(memory, cursor, rex, state, 0)?;
            let width = if opcode == 0x84 { 1 } else { size };
            let left = read_operand(memory, decoded.operand, width, state, rex_present)?;
            let right = read_register(state, decoded.reg, width, rex_present);
            logical_flags(left & right, width, state);
            state.rip = cursor.address;
        }
        // ADD/OR/ADC/SBB/AND/SUB/XOR/CMP r/m, r and r, r/m.
        0x00..=0x3b if (opcode & 7) <= 3 => {
            let decoded = decode_modrm_fast(memory, cursor, rex, state, 0)?;
            let operation = opcode >> 3;
            let width = if opcode & 1 == 0 { 1 } else { size };
            let (destination, source) = if opcode & 2 == 0 {
                (decoded.operand, Operand::Register(decoded.reg))
            } else {
                (Operand::Register(decoded.reg), decoded.operand)
            };
            let left = read_operand(memory, destination, width, state, rex_present)?;
            let right = read_operand(memory, source, width, state, rex_present)?;
            let result = alu(operation, left, right, width, state);
            if operation != 7 {
                write_operand(memory, destination, width, result, state, rex_present)?;
            }
            state.rip = cursor.address;
        }
        // ALU r/m, imm8/imm32.
        0x80 | 0x81 | 0x83 => {
            let immediate_len = if opcode == 0x81 { 4 } else { 1 };
            let decoded = decode_modrm_fast(memory, cursor, rex, state, immediate_len)?;
            let width = if opcode == 0x80 { 1 } else { size };
            let left = read_operand(memory, decoded.operand, width, state, rex_present)?;
            let right = match opcode {
                0x80 => u64::from(cursor.u8(memory)?),
                0x83 => cursor.u8(memory)? as i8 as i64 as u64,
                _ => {
                    let raw = cursor.u32(memory)?;
                    if width == 8 {
                        raw as i32 as i64 as u64
                    } else {
                        u64::from(raw)
                    }
                }
            };
            let result = alu(decoded.reg, left, right, width, state);
            if decoded.reg != 7 {
                write_operand(memory, decoded.operand, width, result, state, rex_present)?;
            }
            state.rip = cursor.address;
        }
        // Shifts/rotates by immediate or CL.
        0xc0 | 0xc1 | 0xd0..=0xd3 => {
            let immediate_len = if matches!(opcode, 0xc0 | 0xc1) { 1 } else { 0 };
            let decoded = decode_modrm_fast(memory, cursor, rex, state, immediate_len)?;
            let width = if opcode & 1 == 0 { 1 } else { size };
            let count = match opcode {
                0xc0 | 0xc1 => u64::from(cursor.u8(memory)?),
                0xd0 | 0xd1 => 1,
                _ => state.registers[1] & 0x3f,
            };
            let value = read_operand(memory, decoded.operand, width, state, rex_present)?;
            let result = shift(decoded.reg, value, count, width, state);
            write_operand(memory, decoded.operand, width, result, state, rex_present)?;
            state.rip = cursor.address;
        }
        // INC/DEC/CALL/JMP/PUSH and the byte INC/DEC forms.
        0xfe | 0xff => {
            let width = if opcode == 0xfe { 1 } else { size };
            let decoded = decode_modrm_fast(memory, cursor, rex, state, 0)?;
            if opcode == 0xfe {
                // The generic decoder reads the operand before validating the group. Keep that
                // order so an invalid group with a faulting operand reports Memory, not
                // Unsupported.
                let value = read_operand(memory, decoded.operand, 1, state, rex_present)?;
                match decoded.reg {
                    0 | 1 => {
                        let result = inc_dec(value, 1, state, decoded.reg == 0);
                        write_operand(memory, decoded.operand, 1, result, state, rex_present)?;
                        state.rip = cursor.address;
                    }
                    _ => return Err(CpuError::Unsupported { rip: start, opcode }),
                }
            } else {
                match decoded.reg {
                    0 | 1 => {
                        let value =
                            read_operand(memory, decoded.operand, width, state, rex_present)?;
                        let result = inc_dec(value, width, state, decoded.reg == 0);
                        write_operand(memory, decoded.operand, width, result, state, rex_present)?;
                        state.rip = cursor.address;
                    }
                    2 => {
                        let target = read_operand(memory, decoded.operand, 8, state, rex_present)?;
                        push_u64(memory, state, cursor.address)?;
                        state.rip = target;
                    }
                    4 => {
                        state.rip = read_operand(memory, decoded.operand, 8, state, rex_present)?;
                    }
                    6 => {
                        let value = read_operand(memory, decoded.operand, 8, state, rex_present)?;
                        push_u64(memory, state, value)?;
                        state.rip = cursor.address;
                    }
                    _ => return Err(CpuError::Unsupported { rip: start, opcode }),
                }
            }
        }
        // VEX-encoded SIMD.
        0xc4 | 0xc5 => {
            execute_vex(
                memory,
                cursor,
                state,
                opcode,
                start,
                rex_present,
                false,
                None,
                false,
            )?;
            state.rip = cursor.address;
        }
        // MOV r32/64, imm32/64.
        0xb8..=0xbf => {
            let index = (opcode & 7) | rex_extension(rex, 0x01);
            let value = if size == 8 {
                cursor.u64(memory)?
            } else {
                u64::from(cursor.u32(memory)?)
            };
            write_register(state, index, size, value, rex_present);
            state.rip = cursor.address;
        }
        // Short/near branches.
        0x70..=0x7f => {
            let displacement = cursor.u8(memory)? as i8;
            state.rip = if condition(opcode & 0x0f, state) {
                cursor.address.wrapping_add(displacement as i64 as u64)
            } else {
                cursor.address
            };
        }
        0xeb => {
            let displacement = cursor.u8(memory)? as i8;
            state.rip = cursor.address.wrapping_add(displacement as i64 as u64);
        }
        0xe9 => {
            let displacement = cursor.i32(memory)?;
            state.rip = cursor.address.wrapping_add(displacement as i64 as u64);
        }
        0x90 => state.rip = cursor.address,
        // Two-byte forms: MOVZX/MOVSX, IMUL, Jcc rel32, CMOVcc and long NOP.
        0x0f => {
            let second = cursor.peek_u8(memory)?;
            let supported = matches!(
                second,
                0x40..=0x4f | 0x80..=0x8f | 0x1f | 0xaf | 0xb6 | 0xb7 | 0xbe | 0xbf
            );
            if !supported {
                return Ok(None);
            }
            let _ = cursor.u8(memory)?;
            match second {
                0xb6 | 0xb7 | 0xbe | 0xbf => {
                    let source_width = if second & 1 == 0 { 1 } else { 2 };
                    let decoded = decode_modrm_fast(memory, cursor, rex, state, 0)?;
                    let raw =
                        read_operand(memory, decoded.operand, source_width, state, rex_present)?;
                    let value = if second < 0xbe {
                        raw
                    } else if source_width == 1 {
                        raw as u8 as i8 as i64 as u64
                    } else {
                        raw as u16 as i16 as i64 as u64
                    };
                    write_register(state, decoded.reg, size, value, rex_present);
                    state.rip = cursor.address;
                }
                0xaf => {
                    let decoded = decode_modrm_fast(memory, cursor, rex, state, 0)?;
                    let left = read_register(state, decoded.reg, size, rex_present);
                    let right = read_operand(memory, decoded.operand, size, state, rex_present)?;
                    let product = if size == 8 {
                        (left as i64).wrapping_mul(right as i64) as u64
                    } else {
                        (left as u32 as i32).wrapping_mul(right as u32 as i32) as u32 as u64
                    };
                    write_register(state, decoded.reg, size, product, rex_present);
                    set_imul_flags(state, size, left, right);
                    state.rip = cursor.address;
                }
                0x80..=0x8f => {
                    let displacement = cursor.i32(memory)?;
                    state.rip = if condition(second & 0x0f, state) {
                        cursor.address.wrapping_add(displacement as i64 as u64)
                    } else {
                        cursor.address
                    };
                }
                0x40..=0x4f => {
                    let decoded = decode_modrm_fast(memory, cursor, rex, state, 0)?;
                    let value = read_operand(memory, decoded.operand, size, state, rex_present)?;
                    if condition(second & 0x0f, state) {
                        write_register(state, decoded.reg, size, value, rex_present);
                    }
                    state.rip = cursor.address;
                }
                0x1f => {
                    let _ = decode_modrm_fast(memory, cursor, rex, state, 0)?;
                    state.rip = cursor.address;
                }
                _ => unreachable!(),
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(Step::Next))
}

/// Reads the ModR/M byte and any SIB/displacement bytes, resolving the effective address.
fn decode_modrm(
    memory: &dyn Memory,
    cursor: &mut Cursor<'_>,
    rex: u8,
    state: &GuestState,
) -> Result<Decoded, CpuError> {
    decode_modrm_with_immediate(memory, cursor, rex, state, 0)
}

/// Decodes ModR/M and resolves its effective address. `immediate_len` is the number of immediate
/// bytes that follow the ModR/M (and SIB/displacement) bytes. It is needed for RIP-relative
/// addressing: x86 measures the displacement from the end of the whole instruction, not from the
/// end of the ModR/M encoding. Omitting it makes `cmp dword ptr [rip+disp], imm8` read one byte
/// too early.
fn decode_modrm_with_immediate(
    memory: &dyn Memory,
    cursor: &mut Cursor<'_>,
    rex: u8,
    state: &GuestState,
    immediate_len: u64,
) -> Result<Decoded, CpuError> {
    let byte = cursor.u8(memory)?;
    let mode = byte >> 6;
    let reg = ((byte >> 3) & 7) | rex_extension(rex, 0x04);
    let rm = byte & 7;
    if mode == 3 {
        let index = rm | rex_extension(rex, 0x01);
        return Ok(Decoded {
            reg,
            operand: Operand::Register(index),
            rip_relative: false,
        });
    }

    let mut address: u64 = 0;
    let mut has_base = true;
    if rm == 4 {
        let sib = cursor.u8(memory)?;
        let scale = 1_u64 << (sib >> 6);
        let index_field = (sib >> 3) & 7;
        let base_field = sib & 7;
        let index_value = if index_field == 4 && rex & 0x02 == 0 {
            0
        } else {
            let index = index_field | rex_extension(rex, 0x02);
            state.registers[usize::from(index & 15)]
        };
        if base_field == 5 && mode == 0 {
            // No base register: disp32 only.
            has_base = false;
            address = index_value.wrapping_mul(scale);
        } else {
            let base = base_field | rex_extension(rex, 0x01);
            address = state.registers[usize::from(base & 15)]
                .wrapping_add(index_value.wrapping_mul(scale));
        }
    } else if rm == 5 && mode == 0 {
        // RIP-relative addressing.
        has_base = false;
    } else {
        let base = rm | rex_extension(rex, 0x01);
        address = state.registers[usize::from(base & 15)];
    }

    let displacement = match mode {
        0 if has_base => 0,
        0 => i64::from(cursor.i32(memory)?),
        1 => i64::from(cursor.u8(memory)? as i8),
        _ => i64::from(cursor.i32(memory)?),
    };

    if mode == 0 && rm == 5 {
        address = cursor
            .address
            .wrapping_add(immediate_len)
            .wrapping_add(displacement as u64);
    } else {
        address = address.wrapping_add(displacement as u64);
    }
    if state.active_segment == Some(0x65) {
        address = address.wrapping_add(state.gs_base);
    } else if state.active_segment == Some(0x64) {
        address = address.wrapping_add(state.fs_base);
    }
    Ok(Decoded {
        reg,
        operand: Operand::Memory(address),
        rip_relative: mode == 0 && rm == 5,
    })
}

#[inline]
fn read_value(memory: &dyn Memory, address: u64, size: u8) -> Result<u64, CpuError> {
    let mut buffer = [0_u8; 8];
    let length = usize::from(size);
    memory.read(address, &mut buffer[..length])?;
    Ok(u64::from_le_bytes(buffer))
}

#[inline]
fn write_value(
    memory: &mut dyn Memory,
    address: u64,
    size: u8,
    value: u64,
) -> Result<(), CpuError> {
    let bytes = value.to_le_bytes();
    memory.write(address, &bytes[..usize::from(size)])
}

fn read_register(state: &GuestState, index: u8, size: u8, rex_present: bool) -> u64 {
    // Without REX, 8-bit indices 4..=7 name AH, CH, DH and BH, not SPL, BPL, SIL and DIL.
    // Their parent registers are RAX..RBX, so the index must be rebased before lookup.
    if size == 1 && !rex_present && (4..=7).contains(&index) {
        let raw = state.registers[usize::from(index - 4)];
        return (raw >> 8) & 0xff;
    }
    let raw = state.registers[usize::from(index & 15)];
    match size {
        1 => raw & 0xff,
        2 => raw & 0xffff,
        4 => raw & 0xffff_ffff,
        _ => raw,
    }
}

fn write_register(state: &mut GuestState, index: u8, size: u8, value: u64, rex_present: bool) {
    if size == 1 && !rex_present && (4..=7).contains(&index) {
        let slot = &mut state.registers[usize::from(index - 4)];
        *slot = (*slot & !0xff00) | ((value & 0xff) << 8);
        return;
    }
    let slot = &mut state.registers[usize::from(index & 15)];
    match size {
        1 => *slot = (*slot & !0xff) | (value & 0xff),
        2 => *slot = (*slot & !0xffff) | (value & 0xffff),
        // A 32-bit write zero-extends into the 64-bit register.
        4 => *slot = value & 0xffff_ffff,
        _ => *slot = value,
    }
}

#[inline]
fn read_operand(
    memory: &dyn Memory,
    operand: Operand,
    size: u8,
    state: &GuestState,
    rex_present: bool,
) -> Result<u64, CpuError> {
    match operand {
        Operand::Register(index) => Ok(read_register(state, index, size, rex_present)),
        Operand::Memory(address) => read_value(memory, address, size),
    }
}

#[inline]
fn write_operand(
    memory: &mut dyn Memory,
    operand: Operand,
    size: u8,
    value: u64,
    state: &mut GuestState,
    rex_present: bool,
) -> Result<(), CpuError> {
    match operand {
        Operand::Register(index) => {
            write_register(state, index, size, value, rex_present);
            Ok(())
        }
        Operand::Memory(address) => write_value(memory, address, size, value),
    }
}

/// The aligned SSE moves require the memory operand to be 16-byte aligned. A misaligned access
/// reports the exact guest address instead of silently degrading to the unaligned form.
fn aligned_address(address: u64, needed: u64, start: u64) -> Result<(), CpuError> {
    if address.is_multiple_of(needed) {
        Ok(())
    } else {
        Err(CpuError::Misaligned {
            rip: start,
            address,
            needed,
        })
    }
}

fn read_xmm_operand(
    memory: &dyn Memory,
    operand: Operand,
    state: &GuestState,
    aligned: bool,
    start: u64,
) -> Result<u128, CpuError> {
    match operand {
        Operand::Register(index) => Ok(state.xmm[usize::from(index & 15)]),
        Operand::Memory(address) => {
            if aligned {
                aligned_address(address, 16, start)?;
            }
            let mut bytes = [0_u8; 16];
            memory.read(address, &mut bytes)?;
            Ok(u128::from_le_bytes(bytes))
        }
    }
}

fn write_xmm_operand(
    memory: &mut dyn Memory,
    operand: Operand,
    state: &mut GuestState,
    aligned: bool,
    start: u64,
    value: u128,
) -> Result<(), CpuError> {
    match operand {
        Operand::Register(index) => {
            state.xmm[usize::from(index & 15)] = value;
            Ok(())
        }
        Operand::Memory(address) => {
            if aligned {
                aligned_address(address, 16, start)?;
            }
            memory.write(address, &value.to_le_bytes())
        }
    }
}

fn read_ymm_operand(
    memory: &dyn Memory,
    operand: Operand,
    state: &GuestState,
    aligned: bool,
    start: u64,
) -> Result<(u128, u128), CpuError> {
    match operand {
        Operand::Register(index) => {
            let index = usize::from(index & 15);
            Ok((state.xmm[index], state.ymm_high[index]))
        }
        Operand::Memory(address) => {
            if aligned {
                aligned_address(address, 32, start)?;
            }
            let mut bytes = [0_u8; 32];
            memory.read(address, &mut bytes)?;
            Ok((
                u128::from_le_bytes(bytes[..16].try_into().expect("low")),
                u128::from_le_bytes(bytes[16..].try_into().expect("high")),
            ))
        }
    }
}

fn write_ymm_operand(
    memory: &mut dyn Memory,
    operand: Operand,
    state: &mut GuestState,
    aligned: bool,
    start: u64,
    value: (u128, u128),
) -> Result<(), CpuError> {
    match operand {
        Operand::Register(index) => {
            let index = usize::from(index & 15);
            state.xmm[index] = value.0;
            state.ymm_high[index] = value.1;
            Ok(())
        }
        Operand::Memory(address) => {
            if aligned {
                aligned_address(address, 32, start)?;
            }
            let mut bytes = [0_u8; 32];
            bytes[..16].copy_from_slice(&value.0.to_le_bytes());
            bytes[16..].copy_from_slice(&value.1.to_le_bytes());
            memory.write(address, &bytes)
        }
    }
}

/// Executes one verified SSE/SSE2 instruction and advances RIP. `66` selects movdqa/pxor and the
/// MOVD/MOVQ transfers between an XMM register and a general register or memory, `F3` selects the
/// unaligned movdqu forms, and without a prefix the same move opcodes are
/// movups/movaps/xorps/allps. Forms such as movupd, addpd, movss and ucomisd are not implemented
/// and are reported rather than mistranslated.
#[allow(clippy::too_many_arguments)]
fn execute_sse(
    memory: &mut dyn Memory,
    cursor: &mut Cursor<'_>,
    rex: u8,
    state: &mut GuestState,
    second: u8,
    operand_override: bool,
    repeat: Option<u8>,
    start: u64,
) -> Result<(), CpuError> {
    // `66 0F 6E /r` is MOVD/MOVQ xmm, r/m32|64 and `66 0F 7E /r` is the reverse. `66 0F 60 /r`
    // is PUNPCKLBW xmm, xmm/m128, the byte broadcast the real `vcruntime140!memset` prologue uses.
    // Without the 66 prefix the same opcodes are MMX instructions, and F2/F3 name other forms;
    // only the exact SSE2 encodings are executed.
    if matches!(second, 0x60 | 0x6e | 0x70 | 0x74 | 0x7e | 0xd7) {
        // PSHUFHW/PSHUFLW are the F3/F2 spellings of 0F 70; every other form here needs 66
        // and no repeat prefix.
        let shuffle_words = second == 0x70 && matches!(repeat, Some(0xf2) | Some(0xf3));
        if (!operand_override && !shuffle_words) || (repeat.is_some() && !shuffle_words) {
            return Err(CpuError::Unsupported {
                rip: start,
                opcode: second,
            });
        }
        let width = if rex & 0x08 != 0 { 8 } else { 4 };
        let decoded = decode_modrm(memory, cursor, rex, state)?;
        let index = usize::from(decoded.reg & 15);
        match second {
            0x70 if shuffle_words => {
                // PSHUFLW shuffles the low four words, PSHUFHW the high four; the other half is
                // copied unchanged.
                let control = cursor.u8(memory)?;
                let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
                let mut shuffled = source.to_le_bytes();
                let offset = if repeat == Some(0xf2) { 0 } else { 8 };
                for lane in 0..4 {
                    let pick = usize::from((control >> (lane * 2)) & 3);
                    shuffled[offset + lane * 2..offset + lane * 2 + 2].copy_from_slice(
                        &source.to_le_bytes()[offset + pick * 2..offset + pick * 2 + 2],
                    );
                }
                state.xmm[index] = u128::from_le_bytes(shuffled);
            }
            0x74 => {
                // PCMPEQB xmm, xmm/m128: 0xFF per equal byte, 0x00 otherwise.
                let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
                let destination = state.xmm[index].to_le_bytes();
                let source = source.to_le_bytes();
                let mut compared = [0_u8; 16];
                for byte in 0..16 {
                    compared[byte] = if destination[byte] == source[byte] {
                        0xff
                    } else {
                        0
                    };
                }
                state.xmm[index] = u128::from_le_bytes(compared);
            }
            0xd7 => {
                // PMOVMSKB r32, xmm: one bit per source byte, its most significant bit.
                let Operand::Register(source) = decoded.operand else {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: second,
                    });
                };
                let source = state.xmm[usize::from(source & 15)];
                let mut mask = 0_u32;
                for (byte, value) in source.to_le_bytes().iter().enumerate() {
                    mask |= u32::from(value >> 7) << byte;
                }
                write_register(state, decoded.reg, 4, u64::from(mask), rex != 0);
            }
            0x70 => {
                // PSHUFD xmm, xmm/m128, imm8: each destination dword picks a source dword.
                let control = cursor.u8(memory)?;
                let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
                let source = source.to_le_bytes();
                let mut shuffled = [0_u8; 16];
                for lane in 0..4 {
                    let pick = usize::from((control >> (lane * 2)) & 3);
                    shuffled[lane * 4..lane * 4 + 4]
                        .copy_from_slice(&source[pick * 4..pick * 4 + 4]);
                }
                state.xmm[index] = u128::from_le_bytes(shuffled);
            }
            0x6e => {
                let value = read_operand(memory, decoded.operand, width, state, rex != 0)?;
                // MOVD and MOVQ both zero the rest of the destination register.
                state.xmm[index] = u128::from(value);
            }
            0x7e => {
                let value = state.xmm[index] as u64;
                write_operand(memory, decoded.operand, width, value, state, rex != 0)?;
            }
            0x60 => {
                // Low eight bytes of the destination and the source, interleaved.
                let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
                let destination = state.xmm[index].to_le_bytes();
                let source = source.to_le_bytes();
                let mut unpacked = [0_u8; 16];
                for lane in 0..8 {
                    unpacked[lane * 2] = destination[lane];
                    unpacked[lane * 2 + 1] = source[lane];
                }
                state.xmm[index] = u128::from_le_bytes(unpacked);
            }
            _ => unreachable!("the prefix guard limits this block to the decoded forms"),
        }
        state.rip = cursor.address;
        return Ok(());
    }
    let packed_integer = matches!(second, 0x6f | 0x7f | 0xeb | 0xef);
    let unaligned_move = repeat == Some(0xf3) && matches!(second, 0x6f | 0x7f);
    // A 66 prefix on the move opcodes names MOVUPD/MOVAPD. They are pure 128-bit moves, so they
    // are executed as the same transfer as MOVUPS/MOVAPS; no double-precision arithmetic is
    // implied or mistranslated.
    let double_move = operand_override && matches!(second, 0x10 | 0x11 | 0x28 | 0x29);
    if (repeat.is_some() && !unaligned_move)
        || (!unaligned_move && !double_move && packed_integer != operand_override)
    {
        return Err(CpuError::Unsupported {
            rip: start,
            opcode: second,
        });
    }
    let decoded = decode_modrm(memory, cursor, rex, state)?;
    let register = Operand::Register(decoded.reg);
    match second {
        0x10 | 0x28 => {
            let aligned = second == 0x28;
            let value = read_xmm_operand(memory, decoded.operand, state, aligned, start)?;
            write_xmm_operand(memory, register, state, false, start, value)?;
        }
        0x11 | 0x29 => {
            let aligned = second == 0x29;
            let value = state.xmm[usize::from(decoded.reg & 15)];
            write_xmm_operand(memory, decoded.operand, state, aligned, start, value)?;
        }
        0x6f => {
            let value = read_xmm_operand(memory, decoded.operand, state, !unaligned_move, start)?;
            write_xmm_operand(memory, register, state, false, start, value)?;
        }
        0x7f => {
            let value = state.xmm[usize::from(decoded.reg & 15)];
            write_xmm_operand(
                memory,
                decoded.operand,
                state,
                !unaligned_move,
                start,
                value,
            )?;
        }
        0x57 | 0xef => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            state.xmm[usize::from(decoded.reg & 15)] ^= source;
        }
        0xeb => {
            // POR xmm, xmm/m128.
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            state.xmm[usize::from(decoded.reg & 15)] |= source;
        }
        0x58 => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let destination = state.xmm[usize::from(decoded.reg & 15)];
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let left = f32::from_le_bytes(
                    destination.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                let right = f32::from_le_bytes(
                    source.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&(left + right).to_le_bytes());
            }
            state.xmm[usize::from(decoded.reg & 15)] = u128::from_le_bytes(lanes);
        }
        0x2e | 0x2f => {
            let left = f32::from_bits(state.xmm[usize::from(decoded.reg & 15)] as u32);
            let right = match decoded.operand {
                Operand::Register(index) => {
                    f32::from_bits(state.xmm[usize::from(index & 15)] as u32)
                }
                Operand::Memory(address) => {
                    let mut bytes = [0_u8; 4];
                    memory.read(address, &mut bytes)?;
                    f32::from_bits(u32::from_le_bytes(bytes))
                }
            };
            state.rflags &=
                !(flags::CF | flags::PF | flags::ZF | flags::OF | flags::SF | flags::AF);
            if left.is_nan() || right.is_nan() {
                state.rflags |= flags::CF | flags::PF | flags::ZF;
            } else if left < right {
                state.rflags |= flags::CF;
            } else if left == right {
                state.rflags |= flags::ZF;
            }
        }
        _ => {
            return Err(CpuError::Unsupported {
                rip: start,
                opcode: second,
            })
        }
    }
    state.rip = cursor.address;
    Ok(())
}

/// IEEE-754 binary32 to binary16 conversion with the x86 `VCVTPS2PH` rounding modes: 0 is
/// round-to-nearest-even, 1 toward negative infinity, 2 toward positive infinity and 3 truncate.
/// The conversion keeps NaN payload bits where they fit and saturates overflow to infinity.
fn f32_to_f16(value: f32, mode: u8) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xff) as i32;
    let mantissa = bits & 0x7f_ffff;
    if exponent == 0xff {
        return sign
            | 0x7c00
            | if mantissa != 0 {
                0x0200 | ((mantissa >> 13) as u16 & 0x03ff)
            } else {
                0
            };
    }
    if exponent == 0 && mantissa == 0 {
        return sign;
    }
    let biased = exponent - 127 + 15;
    let significand = 0x80_0000_u32 | mantissa;
    let rounded = |shift: u32| -> u32 {
        if shift == 0 {
            return significand;
        }
        let quotient = significand >> shift;
        let remainder = significand & ((1_u32 << shift) - 1);
        if remainder == 0 {
            return quotient;
        }
        let round_up = match mode {
            0 => {
                let half = 1_u32 << (shift - 1);
                remainder > half || (remainder == half && quotient & 1 == 1)
            }
            1 => sign == 0,
            2 => sign != 0,
            _ => false,
        };
        quotient + u32::from(round_up)
    };
    if biased >= 31 {
        return sign | 0x7c00;
    }
    if biased <= 0 {
        let shift = (14 - biased) as u32;
        if shift > 24 {
            return sign;
        }
        let value = rounded(shift);
        if value >= 0x0400 {
            return sign | 0x0400;
        }
        return sign | value as u16;
    }
    let mut value = rounded(13);
    let mut biased = biased;
    if value >= 0x0400 {
        value >>= 1;
        biased += 1;
        if biased >= 31 {
            return sign | 0x7c00;
        }
    }
    sign | ((biased as u16) << 10) | value as u16
}

/// Applies a packed VEX floating-point operation to one or two 128-bit halves. The lane width is
/// four bytes for single precision (pp=0) and eight bytes for double precision (pp=1). Unary
/// square root (0x51) consumes the right operand; all other operations consume both operands.
fn vex_packed_float_operation(
    second: u8,
    pp: u8,
    left_low: u128,
    left_high: u128,
    right_low: u128,
    right_high: u128,
    wide: bool,
) -> (u128, u128) {
    let width = if pp == 0 { 4 } else { 8 };
    let halves = if wide { 2 } else { 1 };
    let left_halves = [left_low, left_high];
    let right_halves = [right_low, right_high];
    let mut result = [0_u8; 32];
    for half in 0..halves {
        let left = left_halves[half].to_le_bytes();
        let right = right_halves[half].to_le_bytes();
        for lane in 0..16 / width {
            let base = lane * width;
            let output = half * 16 + base;
            if width == 4 {
                let a = f32::from_le_bytes(left[base..base + 4].try_into().expect("lane"));
                let b = f32::from_le_bytes(right[base..base + 4].try_into().expect("lane"));
                let value = match second {
                    0x51 => b.sqrt(),
                    0x58 => a + b,
                    0x59 => a * b,
                    0x5c => a - b,
                    0x5d => {
                        if a.is_nan() || b.is_nan() {
                            b
                        } else {
                            a.min(b)
                        }
                    }
                    0x5e => a / b,
                    0x5f => {
                        if a.is_nan() || b.is_nan() {
                            b
                        } else {
                            a.max(b)
                        }
                    }
                    _ => unreachable!("packed float opcode"),
                };
                result[output..output + 4].copy_from_slice(&value.to_le_bytes());
            } else {
                let a = f64::from_le_bytes(left[base..base + 8].try_into().expect("lane"));
                let b = f64::from_le_bytes(right[base..base + 8].try_into().expect("lane"));
                let value = match second {
                    0x51 => b.sqrt(),
                    0x58 => a + b,
                    0x59 => a * b,
                    0x5c => a - b,
                    0x5d => {
                        if a.is_nan() || b.is_nan() {
                            b
                        } else {
                            a.min(b)
                        }
                    }
                    0x5e => a / b,
                    0x5f => {
                        if a.is_nan() || b.is_nan() {
                            b
                        } else {
                            a.max(b)
                        }
                    }
                    _ => unreachable!("packed double opcode"),
                };
                result[output..output + 8].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    (
        u128::from_le_bytes(result[..16].try_into().expect("low half")),
        u128::from_le_bytes(result[16..].try_into().expect("high half")),
    )
}

/// Converts two packed doubles in each 128-bit half to single precision. The caller decides how
/// many halves to use and where the packed floats go in the destination.
/// VCVTTPS2DQ converts toward zero and returns the integer indefinite `0x80000000` for NaN,
/// infinities and values outside the signed 32-bit range. Rust's `as i32` would saturate, so
/// check the range before the cast.
fn vex_truncate_float_to_i32(value: f32) -> i32 {
    let truncated = value.trunc();
    if truncated.is_finite() && (-2_147_483_648.0..2_147_483_648.0).contains(&truncated) {
        truncated as i32
    } else {
        i32::MIN
    }
}

fn vex_packed_double_to_float(value: u128) -> u64 {
    let bytes = value.to_le_bytes();
    let low = f64::from_le_bytes(bytes[..8].try_into().expect("low double")) as f32;
    let high = f64::from_le_bytes(bytes[8..16].try_into().expect("high double")) as f32;
    u64::from(low.to_bits()) | (u64::from(high.to_bits()) << 32)
}

/// Executes VEX-encoded AVX forms used by static initializers and generated code. VEX.vvvv is
/// the three-operand source for logical/arithmetic forms. 256-bit forms operate on the full
/// 32-byte YMM value; 128-bit forms zero the upper half of the destination register.
#[allow(clippy::too_many_arguments)]
fn execute_vex(
    memory: &mut dyn Memory,
    cursor: &mut Cursor<'_>,
    state: &mut GuestState,
    first: u8,
    start: u64,
    rex_present: bool,
    operand_override: bool,
    repeat: Option<u8>,
    lock_prefix: bool,
) -> Result<(), CpuError> {
    if rex_present || operand_override || repeat.is_some() || lock_prefix {
        return Err(CpuError::Unsupported {
            rip: start,
            opcode: first,
        });
    }
    let p1 = cursor.u8(memory)?;
    let (r, x, b, w, vvvv, l, pp, map) = if first == 0xc5 {
        (
            (p1 >> 7) & 1 == 0,
            false,
            false,
            false,
            (!(p1 >> 3)) & 0xf,
            (p1 >> 2) & 1,
            p1 & 3,
            1_u8,
        )
    } else {
        let p2 = cursor.u8(memory)?;
        (
            (p1 >> 7) & 1 == 0,
            (p1 >> 6) & 1 == 0,
            (p1 >> 5) & 1 == 0,
            (p2 >> 7) & 1 != 0,
            (!(p2 >> 3)) & 0xf,
            (p2 >> 2) & 1,
            p2 & 3,
            p1 & 0x1f,
        )
    };
    let second = cursor.u8(memory)?;
    let wide_move = w && matches!(second, 0x6e | 0x7e | 0xd6);
    let vector_extract = map == 3 && matches!(second, 0x16 | 0x22);
    let move_mask = map == 1 && second == 0x50 && pp <= 1;
    let bmi1 = map == 2 && second == 0xf3 && pp == 0;
    let andn = map == 2 && second == 0xf2 && pp == 0;
    let broadcast =
        map == 2 && pp == 1 && matches!(second, 0x18 | 0x19 | 0x58 | 0x59 | 0x78 | 0x79);
    // 0F3A.W1 00 is VPERMQ and 0F3A.W1 01 is VPERMPD: both take 64-bit lanes and the same
    // immediate lane selectors, so one handler covers the integer and the floating-point form.
    let permute_qwords = map == 3 && matches!(second, 0x00 | 0x01) && pp == 1 && l != 0;
    let permute_imm = map == 3 && matches!(second, 0x04 | 0x05) && pp == 1;
    let permute_2x128 = map == 3 && second == 0x46 && pp == 1 && l != 0;
    let mulx = map == 2 && second == 0xf6 && pp == 3 && w;
    let rorx = map == 3 && second == 0xf0 && pp == 3 && l == 0;
    let fma = map == 2
        && pp == 1
        && l == 0
        && matches!(
            second,
            0x98 | 0x9a | 0x9c | 0x9e | 0xa8 | 0xaa | 0xac | 0xae | 0xb8 | 0xba | 0xbc | 0xbe
        );
    let fma_wide = map == 2
        && pp == 1
        && l != 0
        && matches!(
            second,
            0x98 | 0x9a | 0x9c | 0x9e | 0xa8 | 0xaa | 0xac | 0xae | 0xb8 | 0xba | 0xbc | 0xbe
        );
    let shuffle = map == 1 && second == 0xc6 && pp == 0;
    let shuffle_double = map == 1 && second == 0xc6 && pp == 1;
    let blend = map == 3 && matches!(second, 0x02 | 0x0c) && pp == 1;
    let blend_word = map == 3 && second == 0x0e && pp == 1;
    let round_float = map == 3 && second == 0x08 && pp == 1;
    let round_scalar = map == 3 && matches!(second, 0x0a | 0x0b) && pp == 1 && l == 0;
    let insert_float = map == 3 && second == 0x21 && pp == 1 && l == 0;
    let broadcast128 = map == 2 && matches!(second, 0x1a | 0x5a) && pp == 1 && l != 0;
    let scalar_fma = map == 2
        && pp == 1
        && l == 0
        && matches!(
            second,
            0x99 | 0x9b | 0x9d | 0x9f | 0xa9 | 0xab | 0xad | 0xaf | 0xb9 | 0xbb | 0xbd | 0xbf
        );
    let compare_float = map == 1 && second == 0xc2 && (pp == 2 || pp == 0) && l == 0;
    let blendv = map == 3 && matches!(second, 0x4a..=0x4c) && pp == 1;
    let bmi2_shift = map == 2 && second == 0xf7 && matches!(pp, 1..=3) && l == 0;
    let bextr = map == 2 && second == 0xf7 && pp == 0 && l == 0;
    let bzhi = map == 2 && second == 0xf5 && pp == 0 && l == 0;
    let vector_shift_imm = map == 1 && matches!(second, 0x71..=0x73) && pp == 1;
    let sign_packed = map == 2 && second == 0x08 && pp == 1;
    let packed_extend = map == 2 && pp == 1 && matches!(second, 0x20..=0x25 | 0x30..=0x35);
    let extract_word = map == 3 && second == 0x15 && pp == 1;
    let extract_byte = map == 3 && second == 0x14 && pp == 1;
    let extract_high_lane = map == 3 && second == 0x39 && pp == 1;
    // VEXTRACTF128 xmm/m128, ymm, imm8 is the floating-point twin of VEXTRACTI128. Its
    // source is ModRM.reg (an YMM register), its destination is ModRM.rm, and imm8 bit 0
    // selects the 128-bit lane. VEXTRACTI128 (0x39) is handled by `extract_high_lane`.
    let extract_float_128 = map == 3 && second == 0x19 && pp == 1 && l != 0;
    let packed_compare = map == 2 && matches!(second, 0x29 | 0x37) && pp == 1;
    let insert_high_lane = map == 3 && matches!(second, 0x18 | 0x38) && pp == 1;
    let insert_word = map == 1 && second == 0xc4 && pp == 1 && l == 0;
    let insert_byte = map == 3 && second == 0x20 && pp == 1 && l == 0 && !w;
    let vptest = map == 2 && second == 0x17 && pp == 1;
    let vtest = map == 2 && matches!(second, 0x0e | 0x0f) && pp == 1;
    let extract_ps = map == 3 && second == 0x17 && pp == 1;
    let packed_minmax = map == 2 && matches!(second, 0x39 | 0x3b | 0x3d | 0x3f) && pp == 1;
    let packed_shift_variable = map == 2 && matches!(second, 0x45..=0x47) && pp == 1;
    let unpack_bytes = map == 1 && matches!(second, 0x60 | 0x68) && pp == 1;
    let sum_absolute_differences = map == 1 && second == 0xf6 && pp == 1;
    let multiply_add_words = map == 1 && second == 0xf5 && pp == 1;
    let horizontal_add_dwords = map == 2 && second == 0x02 && pp == 1;
    let shuffle_words = map == 1 && second == 0x70;
    let shuffle_bytes = map == 2 && second == 0x00 && pp == 1;
    let move_duplicate_double = map == 1 && second == 0x12 && pp == 3 && l == 0;
    let move_duplicate_float = map == 1 && matches!(second, 0x12 | 0x16) && pp == 2;
    let masked_move = map == 2 && matches!(second, 0x2c | 0x2e | 0x8c | 0x8e) && pp == 1;
    let convert_half = map == 3 && second == 0x1d && pp == 1;
    let mxcsr = map == 1 && second == 0xae && pp == 0 && l == 0;
    let scalar_float = l == 0
        && (pp == 2 || pp == 3)
        && matches!(
            second,
            0x10 | 0x11 | 0x2a | 0x2c | 0x2d | 0x58 | 0x59 | 0x5c | 0x5e
        );
    let packed_float =
        map == 1 && matches!(second, 0x51 | 0x58 | 0x59 | 0x5c | 0x5d | 0x5e | 0x5f) && pp <= 1;
    if (map != 1
        && !vector_extract
        && !move_mask
        && !packed_float
        && !bmi1
        && !andn
        && !broadcast
        && !permute_qwords
        && !permute_imm
        && !permute_2x128
        && !mulx
        && !rorx
        && !fma
        && !fma_wide
        && !shuffle
        && !shuffle_double
        && !blend
        && !blend_word
        && !round_float
        && !round_scalar
        && !insert_float
        && !broadcast128
        && !scalar_fma
        && !compare_float
        && !blendv
        && !bmi2_shift
        && !bextr
        && !bzhi
        && !sign_packed
        && !packed_extend
        && !extract_word
        && !extract_byte
        && !extract_high_lane
        && !extract_float_128
        && !packed_compare
        && !insert_high_lane
        && !insert_word
        && !insert_byte
        && !vptest
        && !vtest
        && !extract_ps
        && !packed_minmax
        && !packed_shift_variable
        && !unpack_bytes
        && !sum_absolute_differences
        && !multiply_add_words
        && !horizontal_add_dwords
        && !shuffle_words
        && !shuffle_bytes
        && !move_duplicate_double
        && !move_duplicate_float
        && !masked_move
        && !convert_half
        && !mxcsr)
        || (w
            && !wide_move
            && !vector_extract
            && !bmi1
            && !andn
            && !broadcast
            && !permute_qwords
            && !permute_imm
            && !mulx
            && !rorx
            && !scalar_float
            && !bmi2_shift
            && !bextr
            && !bzhi
            && !horizontal_add_dwords
            && !masked_move
            && !blend
            && !blend_word)
    {
        return Err(CpuError::Unsupported {
            rip: start,
            opcode: second,
        });
    }
    // VZEROUPPER / VZEROALL have no ModR/M byte. They are the only VEX instructions that do not.
    if second == 0x77 && pp == 0 {
        if l == 0 {
            state.ymm_high = [0; 16];
        } else {
            state.xmm = [0; 16];
            state.ymm_high = [0; 16];
        }
        return Ok(());
    }
    let rex = (if r { 0x04 } else { 0 }) | (if x { 0x02 } else { 0 }) | (if b { 0x01 } else { 0 });
    if mxcsr {
        let decoded = decode_modrm_with_immediate(memory, cursor, rex, state, 0)?;
        let Operand::Memory(address) = decoded.operand else {
            return Err(CpuError::Unsupported {
                rip: start,
                opcode: second,
            });
        };
        match decoded.reg & 7 {
            2 => {
                state.mxcsr = (read_value(memory, address, 4)? as u32) & 0xffff;
            }
            3 => write_value(memory, address, 4, u64::from(state.mxcsr))?,
            _ => {
                return Err(CpuError::Unsupported {
                    rip: start,
                    opcode: second,
                });
            }
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if vector_extract {
        let decoded = decode_modrm_with_immediate(memory, cursor, rex, state, 1)?;
        let immediate = cursor.u8(memory)?;
        let index = usize::from(decoded.reg & 15);
        if second == 0x16 {
            let width: u8 = if w { 8 } else { 4 };
            let shift = usize::from(immediate & if w { 1 } else { 3 }) * usize::from(width) * 8;
            let value =
                ((state.xmm[index] >> shift) & ((1_u128 << (usize::from(width) * 8)) - 1)) as u64;
            write_operand(memory, decoded.operand, width, value, state, true)?;
        } else {
            let width: u8 = if w { 8 } else { 4 };
            let shift = usize::from(immediate & if w { 1 } else { 3 }) * usize::from(width) * 8;
            let value = read_operand(memory, decoded.operand, width, state, true)?;
            let mask = ((1_u128 << (usize::from(width) * 8)) - 1) << shift;
            let source = state.xmm[usize::from(vvvv & 15)];
            state.xmm[index] = (source & !mask) | ((u128::from(value) << shift) & mask);
            state.ymm_high[index] = 0;
        }
        state.rip = cursor.address;
        return Ok(());
    }
    // Every VEX form below that consumes an imm8 must include it when resolving a RIP-relative
    // effective address. The decoder otherwise uses the address after the ModR/M displacement,
    // which is one byte early. Forms without an immediate keep the old base.
    let immediate_len = if extract_word
        || extract_byte
        || extract_high_lane
        || extract_float_128
        || insert_high_lane
        || insert_word
        || insert_byte
        || extract_ps
        || shuffle_words
        || insert_float
        || blendv
        || rorx
        || permute_qwords
        || permute_imm
        || permute_2x128
        || convert_half
        || vector_shift_imm
        || compare_float
        || shuffle
        || shuffle_double
        || blend
        || blend_word
        || round_float
        || round_scalar
    {
        1
    } else {
        0
    };
    let decoded = decode_modrm_with_immediate(memory, cursor, rex, state, immediate_len)?;
    let register = Operand::Register(decoded.reg);
    let source1 = usize::from(vvvv & 15);
    if move_mask {
        // VMOVMSKPS (pp=0) extracts one sign bit per dword; VMOVMSKPD (pp=1) extracts one
        // sign bit per qword. A 256-bit source contributes its upper lane after the lower
        // lane's bits. The destination is a 32-bit GPR, which zero-extends into the full
        // register.
        let Operand::Register(index) = decoded.operand else {
            return Err(CpuError::Unsupported {
                rip: start,
                opcode: second,
            });
        };
        let index = usize::from(index & 15);
        let low = state.xmm[index];
        let high = if l != 0 { state.ymm_high[index] } else { 0 };
        let mut mask = 0_u32;
        if pp == 0 {
            for lane in 0..4 {
                mask |= (((low >> (lane * 32 + 31)) & 1) as u32) << lane;
                if l != 0 {
                    mask |= (((high >> (lane * 32 + 31)) & 1) as u32) << (lane + 4);
                }
            }
        } else {
            for lane in 0..2 {
                mask |= (((low >> (lane * 64 + 63)) & 1) as u32) << lane;
                if l != 0 {
                    mask |= (((high >> (lane * 64 + 63)) & 1) as u32) << (lane + 2);
                }
            }
        }
        state.registers[usize::from(decoded.reg & 15)] = u64::from(mask);
        state.rip = cursor.address;
        return Ok(());
    }
    if packed_extend {
        let destination_width = match second & 7 {
            0 => 2,
            1 | 3 => 4,
            _ => 8,
        };
        let source_width = match second & 7 {
            0..=2 => 1,
            3 | 4 => 2,
            _ => 4,
        };
        let destination_bytes = if l != 0 { 32 } else { 16 };
        let elements = destination_bytes / destination_width;
        let source_bytes = elements * source_width;
        let mut source = [0_u8; 16];
        match decoded.operand {
            Operand::Register(index) => {
                source.copy_from_slice(&state.xmm[usize::from(index & 15)].to_le_bytes());
            }
            Operand::Memory(address) => memory.read(address, &mut source[..source_bytes])?,
        }
        let signed = second < 0x30;
        let mut destination = [0_u8; 32];
        for element in 0..elements {
            let base = element * source_width;
            let value = match source_width {
                1 => {
                    if signed {
                        source[base] as i8 as i64 as u64
                    } else {
                        u64::from(source[base])
                    }
                }
                2 => {
                    let raw = i16::from_le_bytes(source[base..base + 2].try_into().expect("lane"));
                    if signed {
                        raw as i64 as u64
                    } else {
                        raw as u16 as u64
                    }
                }
                _ => {
                    let raw = i32::from_le_bytes(source[base..base + 4].try_into().expect("lane"));
                    if signed {
                        raw as i64 as u64
                    } else {
                        raw as u32 as u64
                    }
                }
            };
            let bytes = value.to_le_bytes();
            let offset = element * destination_width;
            destination[offset..offset + destination_width]
                .copy_from_slice(&bytes[..destination_width]);
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(destination[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(destination[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if extract_word {
        let immediate = cursor.u8(memory)?;
        let index = usize::from((immediate & 7) * 2);
        let value = u16::from_le_bytes(
            state.xmm[usize::from(decoded.reg & 15)].to_le_bytes()[index..index + 2]
                .try_into()
                .expect("word"),
        );
        let size = if matches!(decoded.operand, Operand::Memory(_)) {
            2
        } else {
            4
        };
        write_operand(memory, decoded.operand, size, u64::from(value), state, true)?;
        state.rip = cursor.address;
        return Ok(());
    }
    if extract_byte {
        let immediate = cursor.u8(memory)?;
        let index = usize::from(immediate & 15);
        let value = state.xmm[usize::from(decoded.reg & 15)].to_le_bytes()[index];
        let size = if matches!(decoded.operand, Operand::Memory(_)) {
            1
        } else {
            4
        };
        write_operand(memory, decoded.operand, size, u64::from(value), state, true)?;
        state.rip = cursor.address;
        return Ok(());
    }
    if extract_high_lane || extract_float_128 {
        let immediate = cursor.u8(memory)?;
        let index = usize::from(decoded.reg & 15);
        let value = if immediate & 1 != 0 {
            state.ymm_high[index]
        } else {
            state.xmm[index]
        };
        write_xmm_operand(memory, decoded.operand, state, false, start, value)?;
        if matches!(decoded.operand, Operand::Register(_)) {
            let destination = match decoded.operand {
                Operand::Register(index) => usize::from(index & 15),
                Operand::Memory(_) => unreachable!(),
            };
            state.ymm_high[destination] = 0;
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if packed_compare {
        let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let left_halves = [state.xmm[source1], state.ymm_high[source1]];
        let right_halves = [low, high];
        let mut result = [0_u8; 32];
        for (half, (left, right)) in left_halves.into_iter().zip(right_halves).enumerate() {
            let left = left.to_le_bytes();
            let right = right.to_le_bytes();
            for lane in 0..2 {
                let base = lane * 8;
                let a = i64::from_le_bytes(left[base..base + 8].try_into().expect("lane"));
                let b = i64::from_le_bytes(right[base..base + 8].try_into().expect("lane"));
                let offset = half * 16 + base;
                let matches = if second == 0x29 { a == b } else { a > b };
                result[offset..offset + 8].fill(if matches { 0xff } else { 0 });
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if packed_minmax {
        let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let left_halves = [state.xmm[source1], state.ymm_high[source1]];
        let right_halves = [low, high];
        let mut result = [0_u8; 32];
        for (half, (left, right)) in left_halves.into_iter().zip(right_halves).enumerate() {
            let left = left.to_le_bytes();
            let right = right.to_le_bytes();
            for lane in 0..4 {
                let base = lane * 4;
                // 0x39/0x3d are VPMINSD/VPMAXSD (signed); 0x3b/0x3f are VPMINUD/VPMAXUD
                // (unsigned). Both compare 32-bit lanes and write the original 4 bytes.
                let a = left[base..base + 4].try_into().expect("lane");
                let b = right[base..base + 4].try_into().expect("lane");
                let value = match second {
                    0x39 | 0x3d => {
                        let signed_a = i32::from_le_bytes(a);
                        let signed_b = i32::from_le_bytes(b);
                        if second == 0x39 {
                            signed_a.min(signed_b).to_le_bytes()
                        } else {
                            signed_a.max(signed_b).to_le_bytes()
                        }
                    }
                    _ => {
                        let unsigned_a = u32::from_le_bytes(a);
                        let unsigned_b = u32::from_le_bytes(b);
                        if second == 0x3b {
                            unsigned_a.min(unsigned_b).to_le_bytes()
                        } else {
                            unsigned_a.max(unsigned_b).to_le_bytes()
                        }
                    }
                };
                let offset = half * 16 + base;
                result[offset..offset + 4].copy_from_slice(&value);
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if insert_high_lane {
        let immediate = cursor.u8(memory)?;
        let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
        let index = usize::from(decoded.reg & 15);
        if immediate & 1 == 0 {
            state.xmm[index] = right;
            state.ymm_high[index] = state.ymm_high[source1];
        } else {
            state.xmm[index] = state.xmm[source1];
            state.ymm_high[index] = right;
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if permute_2x128 {
        // VPERM2I128 ymm1, ymm2, ymm3/m256, imm8. Bits 1:0 select the low 128-bit
        // result and bits 5:4 the high result: 0/1 take the first source's low/high half,
        // 2/3 the second source's low/high half; bit 3 (low) or bit 7 (high) zeroes that
        // half. Bits 2 and 6 are ignored.
        let immediate = cursor.u8(memory)?;
        let (right_low, right_high) =
            read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let left = [state.xmm[source1], state.ymm_high[source1]];
        let right = [right_low, right_high];
        let select = |bits: u8| -> u128 {
            if bits & 0x08 != 0 {
                0
            } else {
                match bits & 0x03 {
                    0 => left[0],
                    1 => left[1],
                    2 => right[0],
                    _ => right[1],
                }
            }
        };
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = select(immediate & 0x0f);
        state.ymm_high[index] = select((immediate >> 4) & 0x0f);
        state.rip = cursor.address;
        return Ok(());
    }
    if insert_word {
        let immediate = cursor.u8(memory)?;
        // VPINSRW's second operand is a general-purpose register (or a 16-bit memory slot),
        // not an XMM register: the low word of EAX/ECX/... is inserted.
        let source = read_operand(memory, decoded.operand, 2, state, true)? as u16;
        let mut lanes = state.xmm[source1].to_le_bytes();
        let offset = usize::from(immediate & 7) * 2;
        lanes[offset..offset + 2].copy_from_slice(&source.to_le_bytes());
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes);
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if insert_byte {
        // VPINSRB is `xmm1 = xmm2 with one byte replaced`; the r/m operand is a GPR or memory
        // byte, not an XMM register. VEX.vvvv carries the source vector and ModRM.reg the
        // destination. The upper half of the destination YMM is cleared by a VEX.128 write.
        let immediate = cursor.u8(memory)?;
        let source = read_operand(memory, decoded.operand, 1, state, true)? as u8;
        let mut lanes = state.xmm[source1].to_le_bytes();
        let offset = usize::from(immediate & 15);
        lanes[offset] = source;
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes);
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if vtest {
        // VTESTPS/VTESTPD inspect only the sign bit of each lane (bit 31 for single,
        // bit 63 for double). The operands are ModRM.reg and r/m; VEX.vvvv is reserved.
        let index = usize::from(decoded.reg & 15);
        let (left_low, left_high, right_low, right_high) = if l == 0 {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            (state.xmm[index], 0, right, 0)
        } else {
            let (right_low, right_high) =
                read_ymm_operand(memory, decoded.operand, state, false, start)?;
            (
                state.xmm[index],
                state.ymm_high[index],
                right_low,
                right_high,
            )
        };
        let mask = if second == 0x0e {
            0x8000_0000_8000_0000_8000_0000_8000_0000_u128
        } else {
            0x8000_0000_0000_0000_8000_0000_0000_0000_u128
        };
        let (left_low, left_high) = (left_low & mask, left_high & mask);
        let (right_low, right_high) = (right_low & mask, right_high & mask);
        state.rflags &= !flags::ARITHMETIC;
        state.rflags |= flags::RESERVED;
        if (left_low & right_low) == 0 && (left_high & right_high) == 0 {
            state.rflags |= flags::ZF;
        }
        if (left_low & !right_low) == 0 && (left_high & !right_high) == 0 {
            state.rflags |= flags::CF;
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if vptest {
        // The tested operands are the ModRM destination and the r/m operand; VEX.vvvv is
        // reserved (1111b) for PTEST and must not be used as a source. Keep both 128-bit halves
        // separate: packing a 256-bit value into a u128 would discard half of the YMM state.
        let index = usize::from(decoded.reg & 15);
        let (left_low, left_high, right_low, right_high) = if l == 0 {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            (state.xmm[index], 0, right, 0)
        } else {
            let (right_low, right_high) =
                read_ymm_operand(memory, decoded.operand, state, false, start)?;
            (
                state.xmm[index],
                state.ymm_high[index],
                right_low,
                right_high,
            )
        };
        state.rflags &= !(flags::ARITHMETIC);
        state.rflags |= flags::RESERVED;
        if (left_low & right_low) == 0 && (left_high & right_high) == 0 {
            state.rflags |= flags::ZF;
        }
        if (left_low & !right_low) == 0 && (left_high & !right_high) == 0 {
            state.rflags |= flags::CF;
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if extract_ps {
        let immediate = cursor.u8(memory)?;
        let source = state.xmm[usize::from(decoded.reg & 15)].to_le_bytes();
        let offset = usize::from(immediate & 3) * 4;
        let value = u32::from_le_bytes(source[offset..offset + 4].try_into().expect("lane"));
        match decoded.operand {
            Operand::Register(index) => state.registers[usize::from(index & 15)] = u64::from(value),
            Operand::Memory(address) => {
                memory.write(address, &value.to_le_bytes())?;
            }
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if packed_shift_variable {
        let (count_low, count_high) =
            read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let value_halves = [state.xmm[source1], state.ymm_high[source1]];
        let count_halves = [count_low, count_high];
        let mut result = [0_u8; 32];
        for (half, (value, count)) in value_halves.into_iter().zip(count_halves).enumerate() {
            let value = value.to_le_bytes();
            let count = count.to_le_bytes();
            for lane in 0..4 {
                let base = lane * 4;
                let a = u32::from_le_bytes(value[base..base + 4].try_into().expect("lane"));
                let shift =
                    u32::from_le_bytes(count[base..base + 4].try_into().expect("lane")) & 31;
                let shifted = match second {
                    0x47 => a.wrapping_shl(shift),
                    0x45 => a.wrapping_shr(shift),
                    _ => (a as i32).wrapping_shr(shift) as u32,
                };
                let offset = half * 16 + base;
                result[offset..offset + 4].copy_from_slice(&shifted.to_le_bytes());
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if multiply_add_words {
        let (right_low, right_high) = if l != 0 {
            read_ymm_operand(memory, decoded.operand, state, false, start)?
        } else {
            (
                read_xmm_operand(memory, decoded.operand, state, false, start)?,
                0,
            )
        };
        let mut result = [0_u8; 32];
        for half in 0..(if l != 0 { 2 } else { 1 }) {
            let left = if half == 0 {
                state.xmm[source1]
            } else {
                state.ymm_high[source1]
            };
            let right = if half == 0 { right_low } else { right_high };
            let left_bytes = left.to_le_bytes();
            let right_bytes = right.to_le_bytes();
            let base = half * 16;
            for lane in 0..4 {
                let offset = lane * 4;
                let left_low = i16::from_le_bytes(
                    left_bytes[offset..offset + 2]
                        .try_into()
                        .expect("left word"),
                ) as i32;
                let left_high = i16::from_le_bytes(
                    left_bytes[offset + 2..offset + 4]
                        .try_into()
                        .expect("left word"),
                ) as i32;
                let right_low = i16::from_le_bytes(
                    right_bytes[offset..offset + 2]
                        .try_into()
                        .expect("right word"),
                ) as i32;
                let right_high = i16::from_le_bytes(
                    right_bytes[offset + 2..offset + 4]
                        .try_into()
                        .expect("right word"),
                ) as i32;
                let value = left_low
                    .wrapping_mul(right_low)
                    .wrapping_add(left_high.wrapping_mul(right_high));
                result[base + offset..base + offset + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if sum_absolute_differences {
        let (right_low, right_high) = if l != 0 {
            read_ymm_operand(memory, decoded.operand, state, false, start)?
        } else {
            (
                read_xmm_operand(memory, decoded.operand, state, false, start)?,
                0,
            )
        };
        let mut result = [0_u8; 32];
        for half in 0..(if l != 0 { 2 } else { 1 }) {
            let left = if half == 0 {
                state.xmm[source1]
            } else {
                state.ymm_high[source1]
            };
            let right = if half == 0 { right_low } else { right_high };
            let left_bytes = left.to_le_bytes();
            let right_bytes = right.to_le_bytes();
            let base = half * 16;
            for group in 0..2 {
                let offset = group * 8;
                let sum: u16 = (0..8)
                    .map(|index| {
                        u16::from(left_bytes[offset + index].abs_diff(right_bytes[offset + index]))
                    })
                    .sum();
                result[base + group * 2..base + group * 2 + 2].copy_from_slice(&sum.to_le_bytes());
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if unpack_bytes {
        let high = second == 0x68;
        let (right_low, right_high) = if l != 0 {
            read_ymm_operand(memory, decoded.operand, state, false, start)?
        } else {
            (
                read_xmm_operand(memory, decoded.operand, state, false, start)?,
                0,
            )
        };
        let mut result = [0_u8; 32];
        for half in 0..(if l != 0 { 2 } else { 1 }) {
            let left = if half == 0 {
                state.xmm[source1]
            } else {
                state.ymm_high[source1]
            };
            let right = if half == 0 { right_low } else { right_high };
            let left_bytes = left.to_le_bytes();
            let right_bytes = right.to_le_bytes();
            let source_offset = if high { 8 } else { 0 };
            let base = half * 16;
            for index in 0..8 {
                result[base + index * 2] = left_bytes[source_offset + index];
                result[base + index * 2 + 1] = right_bytes[source_offset + index];
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if shuffle_words {
        let immediate = cursor.u8(memory)?;
        let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let mut result = [0_u8; 32];
        for (half, source) in [low, high].into_iter().enumerate() {
            let source = source.to_le_bytes();
            let base = half * 16;
            match pp {
                1 => {
                    for lane in 0..4 {
                        let selected = usize::from((immediate >> (lane * 2)) & 3);
                        let offset = selected * 4;
                        result[base + lane * 4..base + lane * 4 + 4]
                            .copy_from_slice(&source[offset..offset + 4]);
                    }
                }
                2 | 3 => {
                    let first = if pp == 3 { 0 } else { 4 };
                    result[base..base + 16].copy_from_slice(&source);
                    for lane in 0..4 {
                        let selected = usize::from((immediate >> (lane * 2)) & 3);
                        let offset = (first + selected) * 2;
                        let destination = base + (first + lane) * 2;
                        result[destination..destination + 2]
                            .copy_from_slice(&source[offset..offset + 2]);
                    }
                }
                _ => unreachable!(),
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if shuffle_bytes {
        let (mask_low, mask_high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let value_halves = [state.xmm[source1], state.ymm_high[source1]];
        let mask_halves = [mask_low, mask_high];
        let mut result = [0_u8; 32];
        for (half, (value, mask)) in value_halves.into_iter().zip(mask_halves).enumerate() {
            let value = value.to_le_bytes();
            let mask = mask.to_le_bytes();
            for lane in 0..16 {
                result[half * 16 + lane] = if mask[lane] & 0x80 != 0 {
                    0
                } else {
                    value[usize::from(mask[lane] & 15)]
                };
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if move_duplicate_double {
        let value = read_operand(memory, decoded.operand, 8, state, true)?;
        let low = u128::from(value);
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = low | (low << 64);
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if move_duplicate_float {
        let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let mut result = [0_u8; 32];
        for (half, source) in [low, high].into_iter().enumerate() {
            let source = source.to_le_bytes();
            for lane in 0..4 {
                let selected = if second == 0x16 { lane | 1 } else { lane & !1 };
                let offset = half * 16 + lane * 4;
                result[offset..offset + 4].copy_from_slice(&source[selected * 4..selected * 4 + 4]);
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if masked_move {
        let lane_width: usize = if w { 8 } else { 4 };
        let mask_halves = [state.xmm[source1], state.ymm_high[source1]];
        let index = usize::from(decoded.reg & 15);
        let data_halves = [state.xmm[index], state.ymm_high[index]];
        let destination = match decoded.operand {
            Operand::Memory(address) => address,
            Operand::Register(_) => {
                return Err(CpuError::Unsupported {
                    rip: start,
                    opcode: second,
                })
            }
        };
        if matches!(second, 0x2e | 0x8e) {
            let mut offset = 0_usize;
            let halves = if l != 0 { 2 } else { 1 };
            for (mask, data) in mask_halves.into_iter().zip(data_halves).take(halves) {
                let mask = mask.to_le_bytes();
                let data = data.to_le_bytes();
                for lane in (0..16).step_by(lane_width) {
                    if lane_width == 8 {
                        if mask[lane + 7] & 0x80 != 0 {
                            memory.write(
                                destination.wrapping_add((offset + lane) as u64),
                                &data[lane..lane + 8],
                            )?;
                        }
                    } else if mask[lane + 3] & 0x80 != 0 {
                        memory.write(
                            destination.wrapping_add((offset + lane) as u64),
                            &data[lane..lane + 4],
                        )?;
                    }
                }
                offset += 16;
            }
        } else {
            let mut bytes = [0_u8; 32];
            if l != 0 {
                memory.read(destination, &mut bytes)?;
            } else {
                memory.read(destination, &mut bytes[..16])?;
            }
            let mut result = [0_u8; 32];
            for (half, mask) in mask_halves.into_iter().enumerate() {
                let mask = mask.to_le_bytes();
                for lane in (0..16).step_by(lane_width) {
                    let offset = half * 16 + lane;
                    let set = if lane_width == 8 {
                        mask[lane + 7] & 0x80 != 0
                    } else {
                        mask[lane + 3] & 0x80 != 0
                    };
                    if set {
                        result[offset..offset + lane_width]
                            .copy_from_slice(&bytes[offset..offset + lane_width]);
                    }
                }
            }
            state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
            state.ymm_high[index] = if l != 0 {
                u128::from_le_bytes(result[16..].try_into().expect("high"))
            } else {
                0
            };
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if convert_half {
        let immediate = cursor.u8(memory)?;
        let mode = immediate & 3;
        let source_index = usize::from(decoded.reg & 15);
        let sources = [state.xmm[source_index], state.ymm_high[source_index]];
        let count = if l != 0 { 8 } else { 4 };
        let mut output = [0_u8; 16];
        for lane in 0..count {
            let half = lane / 4;
            let within = lane % 4;
            let value = f32::from_le_bytes(
                sources[half].to_le_bytes()[within * 4..within * 4 + 4]
                    .try_into()
                    .expect("lane"),
            );
            output[lane * 2..lane * 2 + 2].copy_from_slice(&f32_to_f16(value, mode).to_le_bytes());
        }
        match decoded.operand {
            Operand::Memory(address) => memory.write(address, &output[..count * 2])?,
            Operand::Register(index) => {
                let index = usize::from(index & 15);
                let mut bytes = [0_u8; 16];
                bytes[..count * 2].copy_from_slice(&output[..count * 2]);
                state.xmm[index] = u128::from_le_bytes(bytes);
                state.ymm_high[index] = 0;
            }
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if sign_packed && l == 0 {
        let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
        let signs = state.xmm[source1].to_le_bytes();
        let values = source2.to_le_bytes();
        let mut lanes = [0_u8; 16];
        for lane in 0..16 {
            lanes[lane] = match signs[lane] as i8 {
                sign if sign < 0 => (values[lane] as i8).wrapping_neg() as u8,
                0 => 0,
                _ => values[lane],
            };
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes);
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if vector_shift_imm {
        let immediate = cursor.u8(memory)?;
        let (source_low, source_high) = if l != 0 {
            read_ymm_operand(memory, decoded.operand, state, false, start)?
        } else {
            (
                read_xmm_operand(memory, decoded.operand, state, false, start)?,
                0,
            )
        };
        let operation = decoded.reg;
        if second == 0x73 && matches!(operation, 3 | 7) {
            // VPSRLDQ/VPSLLDQ shift every byte of each complete 128-bit lane; they are not
            // per-qword bit shifts. The other 0x73 forms (/2 and /6) are packed dword shifts
            // and must continue through the lane loop below.
            let lanes = if l != 0 { 2 } else { 1 };
            let count = usize::from(immediate);
            let mut input = [0_u8; 32];
            input[..16].copy_from_slice(&source_low.to_le_bytes());
            input[16..].copy_from_slice(&source_high.to_le_bytes());
            let mut output = [0_u8; 32];
            for lane in 0..lanes {
                let base = lane * 16;
                let value =
                    u128::from_le_bytes(input[base..base + 16].try_into().expect("128-bit lane"));
                let shifted = match operation {
                    3 => value.checked_shr((count * 8) as u32).unwrap_or(0),
                    7 => value.checked_shl((count * 8) as u32).unwrap_or(0),
                    _ => {
                        return Err(CpuError::Unsupported {
                            rip: start,
                            opcode: second,
                        })
                    }
                };
                output[base..base + 16].copy_from_slice(&shifted.to_le_bytes());
            }
            state.xmm[source1] = u128::from_le_bytes(output[..16].try_into().expect("low"));
            state.ymm_high[source1] = if l != 0 {
                u128::from_le_bytes(output[16..].try_into().expect("high"))
            } else {
                0
            };
            state.rip = cursor.address;
            return Ok(());
        }
        let lane_width = match second {
            0x71 => 2,
            0x72 => 4,
            0x73 if matches!(operation, 2 | 6) => 4,
            _ => {
                return Err(CpuError::Unsupported {
                    rip: start,
                    opcode: second,
                })
            }
        };
        let count = u32::from(immediate) & (lane_width * 8 - 1);
        let bytes = if l != 0 { 32 } else { 16 };
        let mut lanes = [0_u8; 32];
        for lane in 0..(bytes / lane_width as usize) {
            let base = lane * lane_width as usize;
            let source = if base < 16 { source_low } else { source_high };
            let lane_base = base % 16;
            let bits = if lane_width == 2 {
                u64::from(u16::from_le_bytes(
                    source.to_le_bytes()[lane_base..lane_base + 2]
                        .try_into()
                        .expect("lane"),
                ))
            } else {
                u64::from(u32::from_le_bytes(
                    source.to_le_bytes()[lane_base..lane_base + 4]
                        .try_into()
                        .expect("lane"),
                ))
            };
            let shifted = match operation {
                2 => {
                    if lane_width == 2 {
                        u64::from((bits as u16).wrapping_shr(count))
                    } else {
                        u64::from((bits as u32).wrapping_shr(count))
                    }
                }
                4 => {
                    if lane_width == 2 {
                        u64::from((bits as u16 as i16).wrapping_shr(count) as u16)
                    } else {
                        u64::from((bits as u32 as i32).wrapping_shr(count) as u32)
                    }
                }
                6 => {
                    if lane_width == 2 {
                        u64::from((bits as u16).wrapping_shl(count))
                    } else {
                        u64::from((bits as u32).wrapping_shl(count))
                    }
                }
                _ => {
                    return Err(CpuError::Unsupported {
                        rip: start,
                        opcode: second,
                    })
                }
            };
            let bytes = shifted.to_le_bytes();
            lanes[base..base + lane_width as usize].copy_from_slice(&bytes[..lane_width as usize]);
        }
        state.xmm[source1] = u128::from_le_bytes(lanes[..16].try_into().expect("low"));
        state.ymm_high[source1] = if l != 0 {
            u128::from_le_bytes(lanes[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if horizontal_add_dwords {
        // VPHADDD adds adjacent dwords within each 128-bit lane: the first two results
        // come from src1 (vvvv) and the next two from src2 (r/m), with wrapping addition.
        let (right_low, right_high) = if l != 0 {
            read_ymm_operand(memory, decoded.operand, state, false, start)?
        } else {
            (
                read_xmm_operand(memory, decoded.operand, state, false, start)?,
                0,
            )
        };
        let mut result = [0_u8; 32];
        for half in 0..(if l != 0 { 2 } else { 1 }) {
            let left = if half == 0 {
                state.xmm[source1]
            } else {
                state.ymm_high[source1]
            };
            let right = if half == 0 { right_low } else { right_high };
            let left_lanes = [
                (left as u32).wrapping_add((left >> 32) as u32),
                ((left >> 64) as u32).wrapping_add((left >> 96) as u32),
            ];
            let right_lanes = [
                (right as u32).wrapping_add((right >> 32) as u32),
                ((right >> 64) as u32).wrapping_add((right >> 96) as u32),
            ];
            let base = half * 16;
            result[base..base + 4].copy_from_slice(&left_lanes[0].to_le_bytes());
            result[base + 4..base + 8].copy_from_slice(&left_lanes[1].to_le_bytes());
            result[base + 8..base + 12].copy_from_slice(&right_lanes[0].to_le_bytes());
            result[base + 12..base + 16].copy_from_slice(&right_lanes[1].to_le_bytes());
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if bmi2_shift {
        let size: u8 = if w { 8 } else { 4 };
        let source = read_operand(memory, decoded.operand, size, state, true)?;
        let count = state.registers[source1] & (u64::from(size) * 8 - 1);
        let result = if size == 8 {
            match pp {
                1 => source.wrapping_shl(count as u32),
                2 => (source as i64).wrapping_shr(count as u32) as u64,
                _ => source.wrapping_shr(count as u32),
            }
        } else {
            let value = source as u32;
            match pp {
                1 => u64::from(value.wrapping_shl(count as u32)),
                2 => (value as i32).wrapping_shr(count as u32) as u32 as u64,
                _ => u64::from(value.wrapping_shr(count as u32)),
            }
        };
        write_register(state, decoded.reg, size, result, true);
        state.rip = cursor.address;
        return Ok(());
    }
    if bextr {
        let size: u8 = if w { 8 } else { 4 };
        let source = read_operand(memory, decoded.operand, size, state, true)?;
        let control = state.registers[source1];
        let start = control & 0xff;
        let length = (control >> 8) & 0xff;
        let bits = u64::from(size) * 8;
        let result = if start >= bits {
            0
        } else {
            let length = length.min(bits - start);
            if length >= bits {
                source >> start
            } else {
                (source >> start) & ((1_u64 << length) - 1)
            }
        };
        // A 32-bit BMI destination is still a 32-bit architectural write: the upper half of
        // the 64-bit register must be cleared. Preserving it is what corrupted zstd's bit
        // reservoir pointer (RDX carried 0x7_00000004 into a 64-bit subtraction).
        write_register(state, decoded.reg, size, result, true);
        state.rip = cursor.address;
        return Ok(());
    }
    if bzhi {
        let size: u8 = if w { 8 } else { 4 };
        let source = read_operand(memory, decoded.operand, size, state, true)?;
        let index = state.registers[source1] & 0xff;
        let bits = u64::from(size) * 8;
        let result = if index >= bits {
            source & mask(size)
        } else {
            source & ((1_u64 << index) - 1)
        };
        write_register(state, decoded.reg, size, result, true);
        state.rip = cursor.address;
        return Ok(());
    }
    if compare_float {
        let immediate = cursor.u8(memory)?;
        let predicate = immediate & 7;
        let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
        let left = state.xmm[source1];
        let lanes_count = if pp == 2 { 1 } else { 4 };
        let mut lanes = [0_u8; 16];
        for lane in 0..lanes_count {
            let base = lane * 4;
            let a =
                f32::from_le_bytes(left.to_le_bytes()[base..base + 4].try_into().expect("lane"));
            let b = f32::from_le_bytes(
                right.to_le_bytes()[base..base + 4]
                    .try_into()
                    .expect("lane"),
            );
            let result = match predicate {
                0 => a == b,
                1 => a < b,
                2 => a <= b,
                3 => a.is_nan() || b.is_nan(),
                4 => a != b || a.is_nan() || b.is_nan(),
                5 => !matches!(a.partial_cmp(&b), Some(std::cmp::Ordering::Less)),
                6 => !matches!(
                    a.partial_cmp(&b),
                    Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
                ),
                _ => !a.is_nan() && !b.is_nan(),
            };
            let bits = if result { u32::MAX } else { 0 };
            lanes[base..base + 4].copy_from_slice(&bits.to_le_bytes());
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes);
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if scalar_fma {
        let index = usize::from(decoded.reg & 15);
        // Scalar FMA's r/m operand is an XMM register, not a general-purpose register. Memory
        // forms are read at the scalar width so they do not touch bytes beyond the operand.
        let source2 = match decoded.operand {
            Operand::Register(register) => state.xmm[usize::from(register & 15)] as u64,
            Operand::Memory(address) => read_value(memory, address, if w { 8 } else { 4 })?,
        };
        let destination = state.xmm[index];
        let first = state.xmm[source1];
        let result_bits = if w {
            let a = f64::from_bits(first as u64);
            let b = f64::from_bits(source2);
            let c = f64::from_bits(destination as u64);
            let (left, right, addend) = if second < 0xa0 {
                (c, b, a)
            } else if second < 0xb0 {
                (a, c, b)
            } else {
                (a, b, c)
            };
            // mul_add is a single fused rounding, matching the hardware instruction (unlike a
            // separate multiply followed by an add). Negating an operand is exact.
            let result = match second & 0x0f {
                0x09 => left.mul_add(right, addend),
                0x0b => left.mul_add(right, -addend),
                0x0d => (-left).mul_add(right, addend),
                _ => (-left).mul_add(right, -addend),
            };
            u128::from(result.to_bits())
        } else {
            let a = f32::from_bits(first as u32);
            let b = f32::from_bits(source2 as u32);
            let c = f32::from_bits(destination as u32);
            let (left, right, addend) = if second < 0xa0 {
                (c, b, a)
            } else if second < 0xb0 {
                (a, c, b)
            } else {
                (a, b, c)
            };
            let result = match second & 0x0f {
                0x09 => left.mul_add(right, addend),
                0x0b => left.mul_add(right, -addend),
                0x0d => (-left).mul_add(right, addend),
                _ => (-left).mul_add(right, -addend),
            };
            u128::from(result.to_bits())
        };
        // VEX.128 scalar FMA preserves the old destination's upper lanes and clears the YMM
        // upper half. Using vvvv's upper lanes here would silently invent state.
        let low_mask = if w {
            u128::from(u64::MAX)
        } else {
            u128::from(u32::MAX)
        };
        state.xmm[index] = (destination & !low_mask) | result_bits;
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if broadcast128 {
        let value = read_xmm_operand(memory, decoded.operand, state, false, start)?;
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = value;
        state.ymm_high[index] = value;
        state.rip = cursor.address;
        return Ok(());
    }
    if fma {
        let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
        let left = state.xmm[source1];
        let destination = state.xmm[usize::from(decoded.reg & 15)];
        let width: usize = if w { 8 } else { 4 };
        let mut lanes = [0_u8; 16];
        for lane in 0..(16 / width) {
            let base = lane * width;
            let (product_left, product_right, addend) = if second < 0xa0 {
                (destination, right, left)
            } else if second < 0xb0 {
                (left, destination, right)
            } else {
                (left, right, destination)
            };
            if width == 8 {
                let a = f64::from_le_bytes(
                    product_left.to_le_bytes()[base..base + 8]
                        .try_into()
                        .expect("lane"),
                );
                let b = f64::from_le_bytes(
                    product_right.to_le_bytes()[base..base + 8]
                        .try_into()
                        .expect("lane"),
                );
                let c = f64::from_le_bytes(
                    addend.to_le_bytes()[base..base + 8]
                        .try_into()
                        .expect("lane"),
                );
                let result = match second & 0x0f {
                    0x08 => a * b + c,
                    0x0a => a * b - c,
                    0x0c => -(a * b) + c,
                    _ => -(a * b) - c,
                };
                lanes[base..base + 8].copy_from_slice(&result.to_le_bytes());
            } else {
                let a = f32::from_le_bytes(
                    product_left.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                let b = f32::from_le_bytes(
                    product_right.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                let c = f32::from_le_bytes(
                    addend.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                let result = match second & 0x0f {
                    0x08 => a * b + c,
                    0x0a => a * b - c,
                    0x0c => -(a * b) + c,
                    _ => -(a * b) - c,
                };
                lanes[base..base + 4].copy_from_slice(&result.to_le_bytes());
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes);
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if shuffle {
        // VSHUFPS applies the same imm8 dword selectors to each 128-bit lane. The two
        // low result dwords come from the first source and the two high result dwords from
        // the second source, both inside the same 128-bit lane.
        let immediate = cursor.u8(memory)?;
        let (right_low, right_high) =
            read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let left_halves = [state.xmm[source1], state.ymm_high[source1]];
        let right_halves = [right_low, right_high];
        let halves = if l != 0 { 2 } else { 1 };
        let mut lanes = [0_u8; 32];
        for half in 0..halves {
            let left = left_halves[half].to_le_bytes();
            let right = right_halves[half].to_le_bytes();
            for lane in 0..4 {
                let selector = (immediate >> (lane * 2)) & 3;
                let source = if lane < 2 { &left } else { &right };
                let base = usize::from(selector) * 4;
                let offset = half * 16 + lane * 4;
                lanes[offset..offset + 4].copy_from_slice(&source[base..base + 4]);
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(lanes[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if fma_wide {
        let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let left_halves = [state.xmm[source1], state.ymm_high[source1]];
        let right_halves = [low, high];
        let destination_index = usize::from(decoded.reg & 15);
        let destination_halves = [
            state.xmm[destination_index],
            state.ymm_high[destination_index],
        ];
        let width: usize = if w { 8 } else { 4 };
        let mut result = [0_u8; 32];
        for (half, ((left, right), addend)) in left_halves
            .into_iter()
            .zip(right_halves)
            .zip(destination_halves)
            .enumerate()
        {
            let left = left.to_le_bytes();
            let right = right.to_le_bytes();
            let addend = addend.to_le_bytes();
            for lane in 0..(16 / width) {
                let base = lane * width;
                let (product_left, product_right, addend_value) = if second < 0xa0 {
                    (addend, right, left)
                } else if second < 0xb0 {
                    (left, addend, right)
                } else {
                    (left, right, addend)
                };
                let mut bytes = [0_u8; 8];
                if width == 8 {
                    let a =
                        f64::from_le_bytes(product_left[base..base + 8].try_into().expect("lane"));
                    let b =
                        f64::from_le_bytes(product_right[base..base + 8].try_into().expect("lane"));
                    let c =
                        f64::from_le_bytes(addend_value[base..base + 8].try_into().expect("lane"));
                    let value = match second & 0x0f {
                        0x08 => a * b + c,
                        0x0a => a * b - c,
                        0x0c => -(a * b) + c,
                        _ => -(a * b) - c,
                    };
                    bytes = value.to_le_bytes();
                } else {
                    let a =
                        f32::from_le_bytes(product_left[base..base + 4].try_into().expect("lane"));
                    let b =
                        f32::from_le_bytes(product_right[base..base + 4].try_into().expect("lane"));
                    let c =
                        f32::from_le_bytes(addend_value[base..base + 4].try_into().expect("lane"));
                    let value = match second & 0x0f {
                        0x08 => a * b + c,
                        0x0a => a * b - c,
                        0x0c => -(a * b) + c,
                        _ => -(a * b) - c,
                    };
                    bytes[..4].copy_from_slice(&value.to_le_bytes());
                }
                let offset = half * 16 + base;
                result[offset..offset + width].copy_from_slice(&bytes[..width]);
            }
        }
        state.xmm[destination_index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[destination_index] =
            u128::from_le_bytes(result[16..].try_into().expect("high"));
        state.rip = cursor.address;
        return Ok(());
    }
    if shuffle_double {
        // VSHUFPD selects one qword from the first source and one from the second source in
        // each 128-bit lane; imm8 bit 0 picks the low qword and bit 1 the high qword.
        let immediate = cursor.u8(memory)?;
        let (right_low, right_high) =
            read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let left_halves = [state.xmm[source1], state.ymm_high[source1]];
        let right_halves = [right_low, right_high];
        let halves = if l != 0 { 2 } else { 1 };
        let mut result = [0_u8; 32];
        for half in 0..halves {
            let left = left_halves[half];
            let right = right_halves[half];
            let left_low = left as u64;
            let left_high = (left >> 64) as u64;
            let right_low = right as u64;
            let right_high = (right >> 64) as u64;
            let low = if immediate & 1 == 0 {
                left_low
            } else {
                left_high
            };
            let high = if immediate & 2 == 0 {
                right_low
            } else {
                right_high
            };
            let offset = half * 16;
            result[offset..offset + 8].copy_from_slice(&low.to_le_bytes());
            result[offset + 8..offset + 16].copy_from_slice(&high.to_le_bytes());
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if blend || blend_word {
        let immediate = cursor.u8(memory)?;
        let (right_low, right_high) =
            read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let left_halves = [state.xmm[source1], state.ymm_high[source1]];
        let right_halves = [right_low, right_high];
        let halves = if l != 0 { 2 } else { 1 };
        let width = if blend_word { 2 } else { 4 };
        let mut lanes = [0_u8; 32];
        for half in 0..halves {
            let left = left_halves[half].to_le_bytes();
            let right = right_halves[half].to_le_bytes();
            for lane in 0..16 / width {
                // Dword blends use mask bits 0-7 for all eight 256-bit lanes; word blends
                // (which have sixteen lanes) repeat mask bits 0-7 in each 128-bit lane.
                let mask_bit = if l != 0 && !blend_word {
                    half * (16 / width) + lane
                } else {
                    lane
                };
                let source = if immediate & (1 << mask_bit) != 0 {
                    right
                } else {
                    left
                };
                let base = half * 16 + lane * width;
                lanes[base..base + width]
                    .copy_from_slice(&source[lane * width..lane * width + width]);
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(lanes[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if round_float {
        let immediate = cursor.u8(memory)?;
        let (low, high) = if l == 0 {
            (
                read_xmm_operand(memory, decoded.operand, state, false, start)?,
                0,
            )
        } else {
            read_ymm_operand(memory, decoded.operand, state, false, start)?
        };
        let mut lanes = [0_u8; 32];
        for (half, source) in [low, high].into_iter().enumerate() {
            let source = source.to_le_bytes();
            for lane in 0..4 {
                let base = half * 16 + lane * 4;
                let value =
                    f32::from_le_bytes(source[lane * 4..lane * 4 + 4].try_into().expect("lane"));
                let rounded = match immediate & 3 {
                    1 => value.floor(),
                    2 => value.ceil(),
                    3 => value.trunc(),
                    _ => value.round_ties_even(),
                };
                lanes[base..base + 4].copy_from_slice(&rounded.to_le_bytes());
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(lanes[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if round_scalar {
        // VROUNDSS/VROUNDSD: round the low scalar from the r/m operand, taking the rest of
        // the destination from VEX.vvvv. A register r/m operand names an XMM register, not a
        // GPR, so only its low lane is consumed.
        let immediate = cursor.u8(memory)?;
        let width: usize = if second == 0x0a { 4 } else { 8 };
        let raw = match decoded.operand {
            Operand::Register(index) => state.xmm[usize::from(index & 15)] as u64,
            Operand::Memory(address) => {
                let mut bytes = [0_u8; 8];
                memory.read(address, &mut bytes[..width])?;
                u64::from_le_bytes(bytes)
            }
        };
        let mut lanes = state.xmm[source1].to_le_bytes();
        if width == 4 {
            let value = f32::from_bits(raw as u32);
            let rounded = match immediate & 3 {
                1 => value.floor(),
                2 => value.ceil(),
                3 => value.trunc(),
                _ => value.round_ties_even(),
            };
            lanes[..4].copy_from_slice(&rounded.to_bits().to_le_bytes());
        } else {
            let value = f64::from_bits(raw);
            let rounded = match immediate & 3 {
                1 => value.floor(),
                2 => value.ceil(),
                3 => value.trunc(),
                _ => value.round_ties_even(),
            };
            lanes[..8].copy_from_slice(&rounded.to_bits().to_le_bytes());
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes);
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if insert_float {
        let immediate = cursor.u8(memory)?;
        let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
        let mut lanes = state.xmm[source1].to_le_bytes();
        let source_lane = usize::from((immediate >> 6) & 3) * 4;
        let destination_lane = usize::from((immediate >> 4) & 3) * 4;
        lanes[destination_lane..destination_lane + 4]
            .copy_from_slice(&source2.to_le_bytes()[source_lane..source_lane + 4]);
        for lane in 0..4 {
            if immediate & (1 << lane) != 0 {
                lanes[lane * 4..lane * 4 + 4].fill(0);
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes);
        state.ymm_high[index] = 0;
        state.rip = cursor.address;
        return Ok(());
    }
    if blendv {
        let immediate = cursor.u8(memory)?;
        let mask_index = usize::from((immediate >> 4) & 15);
        let (right_low, right_high) =
            read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let left_halves = [state.xmm[source1], state.ymm_high[source1]];
        let mask_halves = [state.xmm[mask_index], state.ymm_high[mask_index]];
        let right_halves = [right_low, right_high];
        let halves = if l != 0 { 2 } else { 1 };
        let width = match second {
            0x4c => 1,
            0x4b => 8,
            _ => 4,
        };
        let mut lanes = [0_u8; 32];
        for half in 0..halves {
            let left = left_halves[half].to_le_bytes();
            let right = right_halves[half].to_le_bytes();
            let mask = mask_halves[half].to_le_bytes();
            for lane in 0..16 / width {
                let base = lane * width;
                let source = if mask[base + width - 1] & 0x80 != 0 {
                    right
                } else {
                    left
                };
                let destination = half * 16 + base;
                lanes[destination..destination + width]
                    .copy_from_slice(&source[base..base + width]);
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(lanes[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if rorx {
        let immediate = cursor.u8(memory)?;
        let size: u8 = if w { 8 } else { 4 };
        let source = read_operand(memory, decoded.operand, size, state, true)?;
        let bits = u32::from(size) * 8;
        let count = u32::from(immediate) & (bits - 1);
        let result = if size == 8 {
            source.rotate_right(count)
        } else {
            u64::from((source as u32).rotate_right(count))
        };
        write_register(state, decoded.reg, size, result, true);
        state.rip = cursor.address;
        return Ok(());
    }
    if mulx {
        let source = read_operand(memory, decoded.operand, 8, state, true)?;
        let left = state.registers[GuestState::RDX];
        let product = u128::from(left) * u128::from(source);
        // Intel: low half to the second destination (VEX.vvvv), high half to the first
        // (ModRM.reg). Writing high last also gives the documented result when both are equal.
        write_register(state, vvvv, 8, product as u64, true);
        write_register(state, decoded.reg, 8, (product >> 64) as u64, true);
        state.rip = cursor.address;
        return Ok(());
    }
    if permute_imm {
        let immediate = cursor.u8(memory)?;
        let (source_low, source_high) = if l != 0 {
            read_ymm_operand(memory, decoded.operand, state, false, start)?
        } else {
            (
                read_xmm_operand(memory, decoded.operand, state, false, start)?,
                0,
            )
        };
        let mut result = [0_u8; 32];
        let lanes = if l != 0 { 2 } else { 1 };
        for half in 0..lanes {
            let source = if half == 0 { source_low } else { source_high };
            let bytes = source.to_le_bytes();
            let base = half * 16;
            if second == 0x04 {
                for lane in 0..4 {
                    let selected = usize::from((immediate >> (lane * 2)) & 3) * 4;
                    result[base + lane * 4..base + lane * 4 + 4]
                        .copy_from_slice(&bytes[selected..selected + 4]);
                }
            } else {
                for lane in 0..2 {
                    let selected = usize::from((immediate >> lane) & 1) * 8;
                    result[base + lane * 8..base + lane * 8 + 8]
                        .copy_from_slice(&bytes[selected..selected + 8]);
                }
            }
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(result[16..].try_into().expect("high"))
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if permute_qwords {
        let immediate = cursor.u8(memory)?;
        let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
        let source = [
            low as u64,
            (low >> 64) as u64,
            high as u64,
            (high >> 64) as u64,
        ];
        let mut lanes = [0_u64; 4];
        for (index, lane) in lanes.iter_mut().enumerate() {
            *lane = source[usize::from((immediate >> (index * 2)) & 3)];
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from(lanes[0]) | (u128::from(lanes[1]) << 64);
        state.ymm_high[index] = u128::from(lanes[2]) | (u128::from(lanes[3]) << 64);
        state.rip = cursor.address;
        return Ok(());
    }
    if broadcast {
        let width = match second {
            0x78 => 1,
            0x79 => 2,
            0x18 | 0x58 => 4,
            _ => 8,
        };
        let mask = if width == 8 {
            u64::MAX
        } else {
            (1_u64 << (width * 8)) - 1
        };
        let scalar = match decoded.operand {
            Operand::Register(index) => (state.xmm[usize::from(index & 15)] as u64) & mask,
            Operand::Memory(address) => {
                let mut bytes = [0_u8; 8];
                memory.read(address, &mut bytes[..width])?;
                u64::from_le_bytes(bytes) & mask
            }
        };
        let mut lanes = [0_u8; 16];
        let bytes = scalar.to_le_bytes();
        for lane in (0..16).step_by(width) {
            lanes[lane..lane + width].copy_from_slice(&bytes[..width]);
        }
        let index = usize::from(decoded.reg & 15);
        state.xmm[index] = u128::from_le_bytes(lanes);
        state.ymm_high[index] = if l != 0 {
            u128::from_le_bytes(lanes)
        } else {
            0
        };
        state.rip = cursor.address;
        return Ok(());
    }
    if bmi1 {
        let size: u8 = if w { 8 } else { 4 };
        let source = read_operand(memory, decoded.operand, size, state, true)?;
        let result = match decoded.reg {
            1 => source & source.wrapping_sub(1),
            2 => source ^ source.wrapping_sub(1),
            3 => source.isolate_lowest_one(),
            _ => {
                return Err(CpuError::Unsupported {
                    rip: start,
                    opcode: second,
                })
            }
        };
        write_register(state, vvvv, size, result, true);
        state.rflags &= !(flags::CF | flags::ZF | flags::OF | flags::SF);
        if source != 0 {
            state.rflags |= flags::CF;
        }
        if result == 0 {
            state.rflags |= flags::ZF;
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if andn {
        let size: u8 = if w { 8 } else { 4 };
        let source = read_operand(memory, decoded.operand, size, state, true)?;
        let result = !state.registers[source1] & source;
        write_register(state, decoded.reg, size, result, true);
        state.rflags &= !(flags::CF | flags::OF | flags::SF | flags::ZF);
        if result == 0 {
            state.rflags |= flags::ZF;
        }
        if result >> (u32::from(size) * 8 - 1) != 0 {
            state.rflags |= flags::SF;
        }
        state.rip = cursor.address;
        return Ok(());
    }
    if l != 0 {
        match (second, pp) {
            (0x10, 0) | (0x10, 1) | (0x28, 0) | (0x28, 1) => {
                let aligned = second == 0x28;
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, aligned, start)?;
                state.xmm[usize::from(decoded.reg & 15)] = low;
                state.ymm_high[usize::from(decoded.reg & 15)] = high;
            }
            (0x11, 0) | (0x11, 1) | (0x29, 0) | (0x29, 1) => {
                let aligned = second == 0x29;
                let value = (
                    state.xmm[usize::from(decoded.reg & 15)],
                    state.ymm_high[usize::from(decoded.reg & 15)],
                );
                write_ymm_operand(memory, decoded.operand, state, aligned, start, value)?;
            }
            (0x6f, 1) | (0x6f, 2) => {
                let aligned = pp == 1;
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, aligned, start)?;
                state.xmm[usize::from(decoded.reg & 15)] = low;
                state.ymm_high[usize::from(decoded.reg & 15)] = high;
            }
            (0x7f, 1) | (0x7f, 2) => {
                let aligned = pp == 1;
                let value = (
                    state.xmm[usize::from(decoded.reg & 15)],
                    state.ymm_high[usize::from(decoded.reg & 15)],
                );
                write_ymm_operand(memory, decoded.operand, state, aligned, start, value)?;
            }
            (0x57, 0) | (0x57, 1) | (0xef, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = state.xmm[source1] ^ low;
                state.ymm_high[index] = state.ymm_high[source1] ^ high;
            }
            (0xdb, 1) | (0xdf, 1) | (0xeb, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let index = usize::from(decoded.reg & 15);
                let (left_low, left_high) = (state.xmm[source1], state.ymm_high[source1]);
                let (result_low, result_high) = match second {
                    0xdb => (left_low & low, left_high & high),
                    0xdf => (!left_low & low, !left_high & high),
                    _ => (left_low | low, left_high | high),
                };
                state.xmm[index] = result_low;
                state.ymm_high[index] = result_high;
            }
            (0x54, 0) | (0x54, 1) | (0x55, 0) | (0x55, 1) | (0x56, 0) | (0x56, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let index = usize::from(decoded.reg & 15);
                let (left_low, left_high) = (state.xmm[source1], state.ymm_high[source1]);
                let (result_low, result_high) = match second {
                    0x54 => (left_low & low, left_high & high),
                    0x55 => (!left_low & low, !left_high & high),
                    _ => (left_low | low, left_high | high),
                };
                state.xmm[index] = result_low;
                state.ymm_high[index] = result_high;
            }
            (0x51, 1)
            | (0x58, 1)
            | (0x59, 0)
            | (0x59, 1)
            | (0x5c, 0)
            | (0x5c, 1)
            | (0x5d, 0)
            | (0x5d, 1)
            | (0x5e, 0)
            | (0x5e, 1)
            | (0x5f, 0)
            | (0x5f, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let (result_low, result_high) = vex_packed_float_operation(
                    second,
                    pp,
                    state.xmm[source1],
                    state.ymm_high[source1],
                    low,
                    high,
                    true,
                );
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = result_low;
                state.ymm_high[index] = result_high;
            }
            (0x5b, 2) => {
                // VCVTTPS2DQ ymm1, ymm2/m256: eight packed single-precision values become
                // eight signed dwords, truncating toward zero with integer-indefinite for
                // NaN, infinity and out-of-range values.
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let mut result = [0_u8; 32];
                for (half, source) in [low, high].into_iter().enumerate() {
                    let source = source.to_le_bytes();
                    for lane in 0..4 {
                        let base = half * 16 + lane * 4;
                        let value = f32::from_le_bytes(
                            source[lane * 4..lane * 4 + 4].try_into().expect("lane"),
                        );
                        let converted = vex_truncate_float_to_i32(value);
                        result[base..base + 4].copy_from_slice(&converted.to_le_bytes());
                    }
                }
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(result[16..].try_into().expect("high"));
            }
            (0x5a, 1) => {
                // VCVTPD2PS xmm1, ymm2/m256: four doubles become four packed floats in the
                // low 128 bits; the upper half of the destination YMM is zeroed.
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let low_float = vex_packed_double_to_float(low);
                let high_float = vex_packed_double_to_float(high);
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from(low_float) | (u128::from(high_float) << 64);
                state.ymm_high[index] = 0;
            }
            (0x51, 0) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let mut result = [0_u8; 32];
                for (half, source) in [low, high].into_iter().enumerate() {
                    let source = source.to_le_bytes();
                    for lane in 0..4 {
                        let base = half * 16 + lane * 4;
                        let value = f32::from_le_bytes(
                            source[lane * 4..lane * 4 + 4].try_into().expect("lane"),
                        );
                        result[base..base + 4].copy_from_slice(&value.sqrt().to_le_bytes());
                    }
                }
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(result[16..].try_into().expect("high"));
            }
            (0x53, 0) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let mut result = [0_u8; 32];
                for (half, source) in [low, high].into_iter().enumerate() {
                    let source = source.to_le_bytes();
                    for lane in 0..4 {
                        let base = half * 16 + lane * 4;
                        let value = f32::from_le_bytes(
                            source[lane * 4..lane * 4 + 4].try_into().expect("lane"),
                        );
                        result[base..base + 4].copy_from_slice(&(1.0 / value).to_le_bytes());
                    }
                }
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(result[16..].try_into().expect("high"));
            }
            (0xfb, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let index = usize::from(decoded.reg & 15);
                let left_halves = [state.xmm[source1], state.ymm_high[source1]];
                let right_halves = [low, high];
                let mut result = [0_u8; 32];
                for (half, (left, right)) in left_halves.into_iter().zip(right_halves).enumerate() {
                    let left = left.to_le_bytes();
                    let right = right.to_le_bytes();
                    for lane in 0..2 {
                        let base = lane * 8;
                        let a = u64::from_le_bytes(left[base..base + 8].try_into().expect("lane"));
                        let b = u64::from_le_bytes(right[base..base + 8].try_into().expect("lane"));
                        let offset = half * 16 + base;
                        result[offset..offset + 8]
                            .copy_from_slice(&a.wrapping_sub(b).to_le_bytes());
                    }
                }
                state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(result[16..].try_into().expect("high"));
            }
            (0x6b, 1) | (0x63, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let left_halves = [state.xmm[source1], state.ymm_high[source1]];
                let right_halves = [low, high];
                let mut result = [0_u8; 32];
                for (half, (left, right)) in left_halves.into_iter().zip(right_halves).enumerate() {
                    let left = left.to_le_bytes();
                    let right = right.to_le_bytes();
                    if second == 0x6b {
                        for (side, source) in [left, right].into_iter().enumerate() {
                            for lane in 0..4 {
                                let base = lane * 4;
                                let value = i32::from_le_bytes(
                                    source[base..base + 4].try_into().expect("lane"),
                                );
                                let packed =
                                    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                                let offset = half * 16 + side * 8 + lane * 2;
                                result[offset..offset + 2].copy_from_slice(&packed.to_le_bytes());
                            }
                        }
                    } else {
                        for (side, source) in [left, right].into_iter().enumerate() {
                            for lane in 0..8 {
                                let base = lane * 2;
                                let value = i16::from_le_bytes(
                                    source[base..base + 2].try_into().expect("lane"),
                                );
                                let packed =
                                    value.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8;
                                result[half * 16 + side * 8 + lane] = packed as u8;
                            }
                        }
                    }
                }
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(result[16..].try_into().expect("high"));
            }
            (0x6c, 1) | (0x6d, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let left_halves = [state.xmm[source1], state.ymm_high[source1]];
                let right_halves = [low, high];
                let mut result = [0_u8; 32];
                let offset = if second == 0x6c { 0 } else { 8 };
                for (half, (left, right)) in left_halves.into_iter().zip(right_halves).enumerate() {
                    let left = left.to_le_bytes();
                    let right = right.to_le_bytes();
                    let base = half * 16;
                    result[base..base + 8].copy_from_slice(&left[offset..offset + 8]);
                    result[base + 8..base + 16].copy_from_slice(&right[offset..offset + 8]);
                }
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(result[16..].try_into().expect("high"));
            }
            (0xf8, 1) | (0xf9, 1) | (0xfa, 1) | (0xfc, 1) | (0xfd, 1) | (0xfe, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let lane_width = match second {
                    0xf8 | 0xfc => 1,
                    0xf9 | 0xfd => 2,
                    _ => 4,
                };
                let subtract = matches!(second, 0xf8..=0xfa);
                let left_halves = [state.xmm[source1], state.ymm_high[source1]];
                let right_halves = [low, high];
                let mut result = [0_u8; 32];
                for (half, (left, right)) in left_halves.into_iter().zip(right_halves).enumerate() {
                    let left = left.to_le_bytes();
                    let right = right.to_le_bytes();
                    for lane in 0..(16 / lane_width) {
                        let base = lane * lane_width;
                        let a = match lane_width {
                            1 => u32::from(left[base]),
                            2 => u32::from(u16::from_le_bytes(
                                left[base..base + 2].try_into().expect("lane"),
                            )),
                            _ => u32::from_le_bytes(left[base..base + 4].try_into().expect("lane")),
                        };
                        let b = match lane_width {
                            1 => u32::from(right[base]),
                            2 => u32::from(u16::from_le_bytes(
                                right[base..base + 2].try_into().expect("lane"),
                            )),
                            _ => {
                                u32::from_le_bytes(right[base..base + 4].try_into().expect("lane"))
                            }
                        };
                        let mask = if lane_width == 4 {
                            u32::MAX
                        } else {
                            (1_u32 << (lane_width * 8)) - 1
                        };
                        let value = if subtract {
                            a.wrapping_sub(b) & mask
                        } else {
                            a.wrapping_add(b) & mask
                        };
                        let offset = half * 16 + base;
                        result[offset..offset + lane_width]
                            .copy_from_slice(&value.to_le_bytes()[..lane_width]);
                    }
                }
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from_le_bytes(result[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(result[16..].try_into().expect("high"));
            }
            (0x74, 1) | (0x75, 1) | (0x76, 1) | (0x64, 1) | (0x65, 1) | (0x66, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let lane_width = match second {
                    0x74 | 0x64 => 1,
                    0x75 | 0x65 => 2,
                    _ => 4,
                };
                let compares = second >= 0x70;
                let mut lanes = [0_u8; 32];
                for (half, (left, right)) in
                    [(state.xmm[source1], low), (state.ymm_high[source1], high)]
                        .into_iter()
                        .enumerate()
                {
                    let left = left.to_le_bytes();
                    let right = right.to_le_bytes();
                    for lane in 0..(16 / lane_width) {
                        let base = half * 16 + lane * lane_width;
                        let matches = match lane_width {
                            1 => {
                                if compares {
                                    left[lane] == right[lane]
                                } else {
                                    (left[lane] as i8) > (right[lane] as i8)
                                }
                            }
                            2 => {
                                let a = i16::from_le_bytes(
                                    left[lane * 2..lane * 2 + 2].try_into().expect("lane"),
                                );
                                let b = i16::from_le_bytes(
                                    right[lane * 2..lane * 2 + 2].try_into().expect("lane"),
                                );
                                if compares {
                                    a == b
                                } else {
                                    a > b
                                }
                            }
                            _ => {
                                let a = i32::from_le_bytes(
                                    left[lane * 4..lane * 4 + 4].try_into().expect("lane"),
                                );
                                let b = i32::from_le_bytes(
                                    right[lane * 4..lane * 4 + 4].try_into().expect("lane"),
                                );
                                if compares {
                                    a == b
                                } else {
                                    a > b
                                }
                            }
                        };
                        lanes[base..base + lane_width].fill(if matches { 0xff } else { 0 });
                    }
                }
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from_le_bytes(lanes[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(lanes[16..].try_into().expect("high"));
            }
            (0x58, 0) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let left_low = state.xmm[source1];
                let left_high = state.ymm_high[source1];
                let mut lanes = [0_u8; 32];
                for (half, (left, right)) in
                    [(left_low, low), (left_high, high)].into_iter().enumerate()
                {
                    for lane in 0..4 {
                        let base = half * 16 + lane * 4;
                        let a = f32::from_le_bytes(
                            left.to_le_bytes()[lane * 4..lane * 4 + 4]
                                .try_into()
                                .expect("lane"),
                        );
                        let b = f32::from_le_bytes(
                            right.to_le_bytes()[lane * 4..lane * 4 + 4]
                                .try_into()
                                .expect("lane"),
                        );
                        lanes[base..base + 4].copy_from_slice(&(a + b).to_le_bytes());
                    }
                }
                let index = usize::from(decoded.reg & 15);
                state.xmm[index] = u128::from_le_bytes(lanes[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(lanes[16..].try_into().expect("high"));
            }
            (0xd4, 1) => {
                let (low, high) = read_ymm_operand(memory, decoded.operand, state, false, start)?;
                let index = usize::from(decoded.reg & 15);
                let mut lanes = [0_u8; 32];
                let left_halves = [state.xmm[source1], state.ymm_high[source1]];
                let right_halves = [low, high];
                for (half_index, (half, right)) in
                    left_halves.into_iter().zip(right_halves).enumerate()
                {
                    for lane in 0..2 {
                        let base = lane * 8;
                        let a = u64::from_le_bytes(
                            half.to_le_bytes()[base..base + 8].try_into().expect("lane"),
                        );
                        let b = u64::from_le_bytes(
                            right.to_le_bytes()[base..base + 8]
                                .try_into()
                                .expect("lane"),
                        );
                        let offset = half_index * 16 + base;
                        lanes[offset..offset + 8].copy_from_slice(&a.wrapping_add(b).to_le_bytes());
                    }
                }
                state.xmm[index] = u128::from_le_bytes(lanes[..16].try_into().expect("low"));
                state.ymm_high[index] = u128::from_le_bytes(lanes[16..].try_into().expect("high"));
            }
            _ => {
                return Err(CpuError::Unsupported {
                    rip: start,
                    opcode: second,
                })
            }
        }
        return Ok(());
    }
    match (second, pp) {
        // vmovaps / vmovups / vmovapd / vmovupd
        (0x28, 0) | (0x28, 1) => {
            let value = read_xmm_operand(memory, decoded.operand, state, true, start)?;
            write_xmm_operand(memory, register, state, false, start, value)?;
            state.ymm_high[usize::from(decoded.reg & 15)] = 0;
        }
        (0x29, 0) | (0x29, 1) => {
            let value = state.xmm[usize::from(decoded.reg & 15)];
            write_xmm_operand(memory, decoded.operand, state, true, start, value)?;
        }
        (0x10, 0) | (0x10, 1) => {
            let value = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            write_xmm_operand(memory, register, state, false, start, value)?;
            state.ymm_high[usize::from(decoded.reg & 15)] = 0;
        }
        (0x11, 0) | (0x11, 1) => {
            let value = state.xmm[usize::from(decoded.reg & 15)];
            write_xmm_operand(memory, decoded.operand, state, false, start, value)?;
        }
        (0x16, 0) => {
            let high = match decoded.operand {
                Operand::Register(index) => state.xmm[usize::from(index & 15)] as u64,
                Operand::Memory(address) => {
                    let mut bytes = [0_u8; 8];
                    memory.read(address, &mut bytes)?;
                    u64::from_le_bytes(bytes)
                }
            };
            let low = state.xmm[source1] as u64;
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from(low) | (u128::from(high) << 64);
            state.ymm_high[index] = 0;
        }
        (0x14, 0) | (0x14, 1) | (0x15, 0) | (0x15, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let left = left.to_le_bytes();
            let right = right.to_le_bytes();
            let mut lanes = [0_u8; 16];
            if pp == 1 {
                let source_left = if second == 0x14 { 0 } else { 8 };
                lanes[..8].copy_from_slice(&left[source_left..source_left + 8]);
                lanes[8..].copy_from_slice(&right[source_left..source_left + 8]);
            } else {
                let source_left = if second == 0x14 { 0 } else { 8 };
                lanes[..4].copy_from_slice(&left[source_left..source_left + 4]);
                lanes[4..8].copy_from_slice(&right[source_left..source_left + 4]);
                lanes[8..12].copy_from_slice(&left[source_left + 4..source_left + 8]);
                lanes[12..].copy_from_slice(&right[source_left + 4..source_left + 8]);
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x13, 0) => {
            let value = state.xmm[usize::from(decoded.reg & 15)] as u64;
            match decoded.operand {
                Operand::Register(index) => {
                    let slot = &mut state.xmm[usize::from(index & 15)];
                    *slot = (*slot & !u128::from(u64::MAX)) | u128::from(value);
                }
                Operand::Memory(address) => memory.write(address, &value.to_le_bytes())?,
            }
        }
        (0x10, 2) | (0x10, 3) => {
            let width = if pp == 2 { 4 } else { 8 };
            let scalar = match decoded.operand {
                Operand::Register(index) => state.xmm[usize::from(index & 15)] as u64,
                Operand::Memory(address) => {
                    let mut bytes = [0_u8; 8];
                    memory.read(address, &mut bytes[..width])?;
                    u64::from_le_bytes(bytes)
                }
            };
            let mask = if width == 4 { 0xffff_ffff } else { u64::MAX };
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from(scalar & mask);
            state.ymm_high[index] = 0;
        }
        (0x11, 2) | (0x11, 3) => {
            let width = if pp == 2 { 4 } else { 8 };
            let value = state.xmm[usize::from(decoded.reg & 15)] as u64;
            let bytes = value.to_le_bytes();
            match decoded.operand {
                Operand::Register(index) => {
                    let slot = &mut state.xmm[usize::from(index & 15)];
                    let mask = if width == 4 {
                        0xffff_ffff_u128
                    } else {
                        u64::MAX as u128
                    };
                    *slot = (*slot & !mask) | (u128::from(value) & mask);
                }
                Operand::Memory(address) => memory.write(address, &bytes[..width])?,
            }
        }
        (0x2a, 2) | (0x2a, 3) => {
            let source = read_operand(memory, decoded.operand, if w { 8 } else { 4 }, state, true)?;
            let upper = state.xmm[source1] & !u128::from(u64::MAX);
            let value = if pp == 2 {
                u128::from((source as i64 as f32).to_bits())
            } else {
                u128::from((source as i64 as f64).to_bits())
            };
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = upper | value;
            state.ymm_high[index] = 0;
        }
        (0x2c, 2) | (0x2c, 3) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let value = if pp == 2 {
                f32::from_bits(source as u32) as i64
            } else {
                f64::from_bits(source as u64) as i64
            };
            let width: u8 = if w { 8 } else { 4 };
            write_register(state, decoded.reg, width, value as u64, true);
        }
        (0x58, 2)
        | (0x58, 3)
        | (0x59, 2)
        | (0x59, 3)
        | (0x5c, 2)
        | (0x5c, 3)
        | (0x5e, 2)
        | (0x5e, 3) => {
            let width = if pp == 2 { 4 } else { 8 };
            let right = match decoded.operand {
                Operand::Register(index) => state.xmm[usize::from(index & 15)] as u64,
                Operand::Memory(address) => {
                    let mut bytes = [0_u8; 8];
                    memory.read(address, &mut bytes[..width])?;
                    u64::from_le_bytes(bytes)
                }
            };
            let upper = state.xmm[source1] & !u128::from(u64::MAX);
            let value = if width == 4 {
                let left = f32::from_bits(state.xmm[source1] as u32);
                let right = f32::from_bits(right as u32);
                let result = match second {
                    0x58 => left + right,
                    0x59 => left * right,
                    0x5c => left - right,
                    _ => left / right,
                };
                u128::from(result.to_bits())
            } else {
                let left = f64::from_bits(state.xmm[source1] as u64);
                let right = f64::from_bits(right);
                let result = match second {
                    0x58 => left + right,
                    0x59 => left * right,
                    0x5c => left - right,
                    _ => left / right,
                };
                u128::from(result.to_bits())
            };
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = upper | value;
            state.ymm_high[index] = 0;
        }
        (0x7c, 3) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for (half, source) in [left, right].into_iter().enumerate() {
                for pair in 0..2 {
                    let base = pair * 8;
                    let a = f32::from_le_bytes(
                        source.to_le_bytes()[base..base + 4]
                            .try_into()
                            .expect("lane"),
                    );
                    let b = f32::from_le_bytes(
                        source.to_le_bytes()[base + 4..base + 8]
                            .try_into()
                            .expect("lane"),
                    );
                    let offset = half * 8 + pair * 4;
                    lanes[offset..offset + 4].copy_from_slice(&(a + b).to_le_bytes());
                }
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x2e, 0) | (0x2f, 0) => {
            let left = f32::from_bits(state.xmm[source1] as u32);
            let right = match decoded.operand {
                Operand::Register(index) => {
                    f32::from_bits(state.xmm[usize::from(index & 15)] as u32)
                }
                Operand::Memory(address) => {
                    let mut bytes = [0_u8; 4];
                    memory.read(address, &mut bytes)?;
                    f32::from_bits(u32::from_le_bytes(bytes))
                }
            };
            state.rflags &=
                !(flags::CF | flags::PF | flags::ZF | flags::OF | flags::SF | flags::AF);
            if left.is_nan() || right.is_nan() {
                state.rflags |= flags::CF | flags::PF | flags::ZF;
            } else if left < right {
                state.rflags |= flags::CF;
            } else if left == right {
                state.rflags |= flags::ZF;
            }
        }
        (0x52, 0) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let value = f32::from_le_bytes(
                    source.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&(1.0_f32 / value.sqrt()).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x53, 0) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let value = f32::from_le_bytes(
                    source.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&(1.0_f32 / value).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x52, 2) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let index = usize::from(decoded.reg & 15);
            let value = 1.0_f32 / f32::from_bits(source as u32).sqrt();
            let upper = state.xmm[source1] & !u128::from(u32::MAX);
            state.xmm[index] = upper | u128::from(value.to_bits());
            state.ymm_high[index] = 0;
        }
        (0x5b, 2) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let value = f32::from_le_bytes(
                    source.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                let converted = vex_truncate_float_to_i32(value);
                lanes[base..base + 4].copy_from_slice(&converted.to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x5b, 0) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let value = i32::from_le_bytes(
                    source.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&(value as f32).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0xfe, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let a = u32::from_le_bytes(
                    left.to_le_bytes()[base..base + 4].try_into().expect("lane"),
                );
                let b = u32::from_le_bytes(
                    right.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&a.wrapping_add(b).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x72, 1) => {
            let immediate = cursor.u8(memory)?;
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let mut lanes = [0_u8; 16];
            let count = u32::from(immediate) & 31;
            for lane in 0..4 {
                let base = lane * 4;
                let value = i32::from_le_bytes(
                    source.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&value.wrapping_shr(count).to_le_bytes());
            }
            let index = source1;
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x69, 1) | (0x61, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let left = left.to_le_bytes();
            let right = right.to_le_bytes();
            let mut lanes = [0_u8; 16];
            let start = if second == 0x61 { 0 } else { 4 };
            for index in 0..4 {
                let lane = (start + index) * 2;
                lanes[index * 4..index * 4 + 2].copy_from_slice(&left[lane..lane + 2]);
                lanes[index * 4 + 2..index * 4 + 4].copy_from_slice(&right[lane..lane + 2]);
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0xf9, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for lane in 0..8 {
                let base = lane * 2;
                let a = u16::from_le_bytes(
                    left.to_le_bytes()[base..base + 2].try_into().expect("lane"),
                );
                let b = u16::from_le_bytes(
                    right.to_le_bytes()[base..base + 2]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 2].copy_from_slice(&a.wrapping_sub(b).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x6b, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for (half, source) in [left, right].into_iter().enumerate() {
                for lane in 0..4 {
                    let base = lane * 4;
                    let value = i32::from_le_bytes(
                        source.to_le_bytes()[base..base + 4]
                            .try_into()
                            .expect("lane"),
                    );
                    let packed = value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                    let offset = half * 8 + lane * 2;
                    lanes[offset..offset + 2].copy_from_slice(&packed.to_le_bytes());
                }
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x63, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for (half, source) in [left, right].into_iter().enumerate() {
                for lane in 0..8 {
                    let base = lane * 2;
                    let value = i16::from_le_bytes(
                        source.to_le_bytes()[base..base + 2]
                            .try_into()
                            .expect("lane"),
                    );
                    let packed = value.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8;
                    lanes[half * 8 + lane] = packed as u8;
                }
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x6c, 1) | (0x6d, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let left = left.to_le_bytes();
            let right = right.to_le_bytes();
            let offset = if second == 0x6c { 0 } else { 8 };
            let mut lanes = [0_u8; 16];
            lanes[..8].copy_from_slice(&left[offset..offset + 8]);
            lanes[8..].copy_from_slice(&right[offset..offset + 8]);
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0xfb, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1].to_le_bytes();
            let right = right.to_le_bytes();
            let mut lanes = [0_u8; 16];
            for lane in 0..2 {
                let base = lane * 8;
                let a = u64::from_le_bytes(left[base..base + 8].try_into().expect("lane"));
                let b = u64::from_le_bytes(right[base..base + 8].try_into().expect("lane"));
                lanes[base..base + 8].copy_from_slice(&a.wrapping_sub(b).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x59, 0) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let a = f32::from_le_bytes(
                    left.to_le_bytes()[base..base + 4].try_into().expect("lane"),
                );
                let b = f32::from_le_bytes(
                    right.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&(a * b).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x5c, 0) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let a = f32::from_le_bytes(
                    left.to_le_bytes()[base..base + 4].try_into().expect("lane"),
                );
                let b = f32::from_le_bytes(
                    right.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&(a - b).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x5e, 0) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let a = f32::from_le_bytes(
                    left.to_le_bytes()[base..base + 4].try_into().expect("lane"),
                );
                let b = f32::from_le_bytes(
                    right.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&(a / b).to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        // vmovdqa / vmovdqu
        (0x6f, 1) | (0x6f, 2) => {
            let aligned = pp == 1;
            let value = read_xmm_operand(memory, decoded.operand, state, aligned, start)?;
            write_xmm_operand(memory, register, state, false, start, value)?;
            state.ymm_high[usize::from(decoded.reg & 15)] = 0;
        }
        (0x7f, 1) | (0x7f, 2) => {
            let aligned = pp == 1;
            let value = state.xmm[usize::from(decoded.reg & 15)];
            write_xmm_operand(memory, decoded.operand, state, aligned, start, value)?;
        }
        (0x12, 0) => {
            let low = read_operand(memory, decoded.operand, 8, state, true)?;
            let index = usize::from(decoded.reg & 15);
            let upper = state.xmm[source1] & !u128::from(u64::MAX);
            state.xmm[index] = upper | u128::from(low);
            state.ymm_high[index] = 0;
        }
        // vxorps / vxorpd / vpxor: bitwise, so the same implementation is exact for all three.
        (0x57, 0) | (0x57, 1) | (0xef, 1) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = state.xmm[source1] ^ source2;
            state.ymm_high[index] = 0;
        }
        (0x54, 0) | (0x54, 1) | (0x55, 0) | (0x55, 1) | (0x56, 0) | (0x56, 1) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let index = usize::from(decoded.reg & 15);
            let left = state.xmm[source1];
            state.xmm[index] = match second {
                0x54 => left & source2,
                0x55 => !left & source2,
                _ => left | source2,
            };
            state.ymm_high[index] = 0;
        }
        (0x51, 0) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let value = f32::from_le_bytes(
                    source2.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&value.sqrt().to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x51, 2) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let index = usize::from(decoded.reg & 15);
            let value = f32::from_bits(source2 as u32).sqrt();
            let upper = state.xmm[source1] & !u128::from(u32::MAX);
            state.xmm[index] = upper | u128::from(value.to_bits());
            state.ymm_high[index] = 0;
        }
        (0x5d, 2) | (0x5f, 2) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let a = f32::from_bits(state.xmm[source1] as u32);
            let b = f32::from_bits(source2 as u32);
            let value = if a.is_nan() || b.is_nan() {
                b
            } else if second == 0x5d {
                a.min(b)
            } else {
                a.max(b)
            };
            let index = usize::from(decoded.reg & 15);
            let upper = state.xmm[index] & !u128::from(u32::MAX);
            state.xmm[index] = upper | u128::from(value.to_bits());
            state.ymm_high[index] = 0;
        }
        (0x51, 1) | (0x58, 1) | (0x59, 1) | (0x5c, 1) | (0x5d, 1) | (0x5e, 1) | (0x5f, 1) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let (low, _) =
                vex_packed_float_operation(second, pp, state.xmm[source1], 0, right, 0, false);
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = low;
            state.ymm_high[index] = 0;
        }
        (0x5d, 0) | (0x5f, 0) => {
            let right = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let a = f32::from_le_bytes(
                    left.to_le_bytes()[base..base + 4].try_into().expect("lane"),
                );
                let b = f32::from_le_bytes(
                    right.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                let value = if a.is_nan() || b.is_nan() {
                    b
                } else if second == 0x5d {
                    a.min(b)
                } else {
                    a.max(b)
                };
                lanes[base..base + 4].copy_from_slice(&value.to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x5b, 1) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let value = f32::from_le_bytes(
                    source.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                let converted = if value.is_nan() {
                    i32::MIN
                } else {
                    value.round_ties_even() as i32
                };
                lanes[base..base + 4].copy_from_slice(&converted.to_le_bytes());
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x5a, 1) => {
            // VCVTPD2PS xmm1, xmm2/m128: two doubles become two packed floats in the low
            // 64 bits; the remaining bits of the destination are zeroed.
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from(vex_packed_double_to_float(source));
            state.ymm_high[index] = 0;
        }
        (0x5a, 2) | (0x5a, 3) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let index = usize::from(decoded.reg & 15);
            let upper = state.xmm[source1] & !u128::from(u32::MAX);
            if pp == 3 {
                let value = f64::from_bits(source as u64) as f32;
                state.xmm[index] = upper | u128::from(value.to_bits());
            } else {
                let value = f64::from(f32::from_bits(source as u32));
                state.xmm[index] = (upper & !u128::from(u64::MAX)) | u128::from(value.to_bits());
            }
            state.ymm_high[index] = 0;
        }
        (0xdb, 1) | (0xdf, 1) | (0xeb, 1) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let index = usize::from(decoded.reg & 15);
            let left = state.xmm[source1];
            state.xmm[index] = match second {
                0xdb => left & source2,
                0xdf => !left & source2,
                _ => left | source2,
            };
            state.ymm_high[index] = 0;
        }
        (0xf8, 1) | (0xfa, 1) | (0xfc, 1) | (0xfd, 1) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1].to_le_bytes();
            let right = source2.to_le_bytes();
            let lane_width = match second {
                0xf8 | 0xfc => 1,
                0xf9 | 0xfd => 2,
                _ => 4,
            };
            let subtract = matches!(second, 0xf8..=0xfa);
            let mut lanes = [0_u8; 16];
            for lane in (0..16).step_by(lane_width) {
                let a = u64::from_le_bytes({
                    let mut value = [0_u8; 8];
                    value[..lane_width].copy_from_slice(&left[lane..lane + lane_width]);
                    value
                });
                let b = u64::from_le_bytes({
                    let mut value = [0_u8; 8];
                    value[..lane_width].copy_from_slice(&right[lane..lane + lane_width]);
                    value
                });
                let width_mask = if lane_width == 8 {
                    u64::MAX
                } else {
                    (1_u64 << (lane_width * 8)) - 1
                };
                let result = if subtract {
                    a.wrapping_sub(b)
                } else {
                    a.wrapping_add(b)
                } & width_mask;
                lanes[lane..lane + lane_width].copy_from_slice(&result.to_le_bytes()[..lane_width]);
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0x37, 1)
        | (0x64, 1)
        | (0x65, 1)
        | (0x66, 1)
        | (0x67, 1)
        | (0x74, 1)
        | (0x75, 1)
        | (0x76, 1) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1].to_le_bytes();
            let right = source2.to_le_bytes();
            let lane_width = match second {
                0x64 | 0x74 => 1,
                0x65 | 0x75 => 2,
                0x66 | 0x76 => 4,
                _ => 8,
            };
            let equality = (0x70..=0x76).contains(&second);
            let mut lanes = [0_u8; 16];
            for lane in 0..(16 / lane_width) {
                let base = lane * lane_width;
                let matched = match lane_width {
                    1 => {
                        if equality {
                            left[base] == right[base]
                        } else {
                            (left[base] as i8) > (right[base] as i8)
                        }
                    }
                    2 => {
                        let a = i16::from_le_bytes(left[base..base + 2].try_into().expect("lane"));
                        let b = i16::from_le_bytes(right[base..base + 2].try_into().expect("lane"));
                        if equality {
                            a == b
                        } else {
                            a > b
                        }
                    }
                    4 => {
                        let a = i32::from_le_bytes(left[base..base + 4].try_into().expect("lane"));
                        let b = i32::from_le_bytes(right[base..base + 4].try_into().expect("lane"));
                        if equality {
                            a == b
                        } else {
                            a > b
                        }
                    }
                    _ => {
                        let a = i64::from_le_bytes(left[base..base + 8].try_into().expect("lane"));
                        let b = i64::from_le_bytes(right[base..base + 8].try_into().expect("lane"));
                        if equality {
                            a == b
                        } else {
                            a > b
                        }
                    }
                };
                lanes[base..base + lane_width].fill(if matched { 0xff } else { 0 });
            }
            let index = usize::from(decoded.reg & 15);
            state.xmm[index] = u128::from_le_bytes(lanes);
            state.ymm_high[index] = 0;
        }
        (0xd7, 1) => {
            let source = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let bytes = source.to_le_bytes();
            let mut mask = 0_u32;
            for (lane, byte) in bytes.iter().enumerate() {
                if byte & 0x80 != 0 {
                    mask |= 1 << lane;
                }
            }
            write_register(state, decoded.reg, 4, u64::from(mask), true);
        }
        (0x58, 0) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for lane in 0..4 {
                let base = lane * 4;
                let a = f32::from_le_bytes(
                    left.to_le_bytes()[base..base + 4].try_into().expect("lane"),
                );
                let b = f32::from_le_bytes(
                    source2.to_le_bytes()[base..base + 4]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 4].copy_from_slice(&(a + b).to_le_bytes());
            }
            state.xmm[usize::from(decoded.reg & 15)] = u128::from_le_bytes(lanes);
            state.ymm_high[usize::from(decoded.reg & 15)] = 0;
        }
        (0x6e, 1) if !w => {
            let value = read_operand(memory, decoded.operand, 4, state, true)?;
            state.xmm[usize::from(decoded.reg & 15)] = u128::from(value);
            state.ymm_high[usize::from(decoded.reg & 15)] = 0;
        }
        (0x7e, 2) if !w => {
            let value = read_operand(memory, decoded.operand, 8, state, true)?;
            state.xmm[usize::from(decoded.reg & 15)] = u128::from(value);
            state.ymm_high[usize::from(decoded.reg & 15)] = 0;
        }
        (0x7e, 1) if !w => {
            let value = state.xmm[usize::from(decoded.reg & 15)] as u32;
            write_operand(memory, decoded.operand, 4, u64::from(value), state, true)?;
        }
        (0x6e, 1) if w => {
            // VMOVQ xmm1, r/m64: the r/m operand is the source.
            let value = read_operand(memory, decoded.operand, 8, state, true)?;
            state.xmm[usize::from(decoded.reg & 15)] = u128::from(value);
            state.ymm_high[usize::from(decoded.reg & 15)] = 0;
        }
        (0x7e, 1) if w => {
            // VMOVQ r/m64, xmm1: the ModR/M r/m operand is the destination. This is the
            // mirror image of 0x6E, not another load. Treating it as a load reads the stale
            // value of the r/m register instead of moving the low xmm lane into it.
            let value = state.xmm[usize::from(decoded.reg & 15)] as u64;
            write_operand(memory, decoded.operand, 8, value, state, true)?;
        }
        (0xd6, 1) => {
            let value = state.xmm[usize::from(decoded.reg & 15)] as u64;
            write_operand(memory, decoded.operand, 8, value, state, true)?;
        }
        (0xd4, 1) => {
            let source2 = read_xmm_operand(memory, decoded.operand, state, false, start)?;
            let left = state.xmm[source1];
            let mut lanes = [0_u8; 16];
            for lane in 0..2 {
                let base = lane * 8;
                let a = u64::from_le_bytes(
                    left.to_le_bytes()[base..base + 8].try_into().expect("lane"),
                );
                let b = u64::from_le_bytes(
                    source2.to_le_bytes()[base..base + 8]
                        .try_into()
                        .expect("lane"),
                );
                lanes[base..base + 8].copy_from_slice(&a.wrapping_add(b).to_le_bytes());
            }
            state.xmm[usize::from(decoded.reg & 15)] = u128::from_le_bytes(lanes);
            state.ymm_high[usize::from(decoded.reg & 15)] = 0;
        }
        _ => {
            return Err(CpuError::Unsupported {
                rip: start,
                opcode: second,
            })
        }
    }
    Ok(())
}

/// CPUID leaves implemented by the virtual x86-64 CPU. Only features the interpreter actually
/// executes are advertised; AVX, SSE3+, x87 and the other unimplemented extensions are absent.
fn execute_cpuid(state: &mut GuestState) {
    let leaf = state.registers[GuestState::RAX] as u32;
    let subleaf = state.registers[GuestState::RCX] as u32;
    let (eax, ebx, ecx, edx) = match leaf {
        0 => {
            let vendor = *b"ElvoraVCPU\0\0";
            (
                1,
                u32::from_le_bytes(vendor[0..4].try_into().expect("vendor")),
                u32::from_le_bytes(vendor[8..12].try_into().expect("vendor")),
                u32::from_le_bytes(vendor[4..8].try_into().expect("vendor")),
            )
        }
        1 => {
            let features: u32 = (1 << 4) | (1 << 8) | (1 << 15) | (1 << 25) | (1 << 26);
            (0x0000_06f1_u32, 0, 0, features)
        }
        0x8000_0000 => (0x8000_0001, 0, 0, 0),
        0x8000_0001 => (0, 0, 0, 1_u32 << 29),
        _ => (0, 0, 0, 0),
    };
    let _ = subleaf;
    state.registers[GuestState::RAX] = u64::from(eax);
    state.registers[3] = u64::from(ebx);
    state.registers[GuestState::RCX] = u64::from(ecx);
    state.registers[GuestState::RDX] = u64::from(edx);
}

/// The largest REP count the interpreter expands in one step, so a bad RCX cannot hang the host.
const MAX_REPETITIONS: u64 = 1_000_000;

/// Executes MOVS/STOS/LODS/CMPS/SCAS with an optional REP/REPE/REPNE prefix and the direction
/// flag. Segment and address-size overrides are rejected because this subset has no segment
/// model and 32-bit addressing would silently change which memory the guest named.
#[allow(clippy::too_many_arguments)]
fn execute_string(
    memory: &mut dyn Memory,
    cursor: &mut Cursor<'_>,
    state: &mut GuestState,
    opcode: u8,
    rex: u8,
    operand_override: bool,
    repeat: Option<u8>,
    segment_override: bool,
    address_override: bool,
    start: u64,
) -> Result<(), CpuError> {
    if segment_override || address_override {
        return Err(CpuError::Unsupported { rip: start, opcode });
    }
    let byte = matches!(opcode, 0xa4 | 0xa6 | 0xaa | 0xac | 0xae);
    let width: u8 = if byte {
        1
    } else if rex & 0x08 != 0 {
        8
    } else if operand_override {
        2
    } else {
        4
    };
    let repeats = repeat.is_some();
    if repeats && state.registers[GuestState::RCX] > MAX_REPETITIONS {
        return Err(CpuError::InstructionLimit(MAX_REPETITIONS));
    }
    let delta = if state.flag(flags::DF) {
        -(i64::from(width))
    } else {
        i64::from(width)
    };
    loop {
        if repeats && state.registers[GuestState::RCX] == 0 {
            break;
        }
        let rsi = state.registers[GuestState::RSI];
        let rdi = state.registers[GuestState::RDI];
        match opcode {
            0xa4 | 0xa5 => {
                let value = read_value(memory, rsi, width)?;
                write_value(memory, rdi, width, value)?;
                state.registers[GuestState::RSI] = rsi.wrapping_add(delta as u64);
                state.registers[GuestState::RDI] = rdi.wrapping_add(delta as u64);
            }
            0xaa | 0xab => {
                let value = read_register(state, GuestState::RAX as u8, width, true);
                write_value(memory, rdi, width, value)?;
                state.registers[GuestState::RDI] = rdi.wrapping_add(delta as u64);
            }
            0xac | 0xad => {
                let value = read_value(memory, rsi, width)?;
                write_register(state, GuestState::RAX as u8, width, value, true);
                state.registers[GuestState::RSI] = rsi.wrapping_add(delta as u64);
            }
            0xa6 | 0xa7 => {
                let left = read_value(memory, rsi, width)?;
                let right = read_value(memory, rdi, width)?;
                let _ = alu(5, left, right, width, state);
                state.registers[GuestState::RSI] = rsi.wrapping_add(delta as u64);
                state.registers[GuestState::RDI] = rdi.wrapping_add(delta as u64);
            }
            0xae | 0xaf => {
                let left = read_register(state, GuestState::RAX as u8, width, true);
                let right = read_value(memory, rdi, width)?;
                let _ = alu(5, left, right, width, state);
                state.registers[GuestState::RDI] = rdi.wrapping_add(delta as u64);
            }
            _ => return Err(CpuError::Unsupported { rip: start, opcode }),
        }
        if repeats {
            state.registers[GuestState::RCX] = state.registers[GuestState::RCX].wrapping_sub(1);
            let repeat_while_equal = repeat == Some(0xf3);
            let repeat_while_not_equal = repeat == Some(0xf2);
            if matches!(opcode, 0xa6 | 0xa7 | 0xae | 0xaf)
                && ((repeat_while_equal && !state.flag(flags::ZF))
                    || (repeat_while_not_equal && state.flag(flags::ZF)))
            {
                break;
            }
        } else {
            break;
        }
    }
    state.rip = cursor.address;
    Ok(())
}

/// Applies an ALU operation and records the arithmetic flags. `operation` is the x86 group
/// number: 0 add, 1 or, 2 adc, 3 sbb, 4 and, 5 sub, 6 xor, 7 cmp.
fn alu(operation: u8, left: u64, right: u64, size: u8, state: &mut GuestState) -> u64 {
    let width = mask(size);
    let bits = bit_count(size);
    let sign = 1_u64 << (bits - 1);
    let carry_in = u64::from(state.rflags & flags::CF != 0);
    state.rflags &= !flags::ARITHMETIC;

    let (result, carry, overflow) = match operation {
        1 | 4 | 6 => {
            let result = match operation {
                1 => left | right,
                4 => left & right,
                _ => left ^ right,
            } & width;
            (result, false, false)
        }
        2 | 3 => {
            if operation == 2 {
                let wide = u128::from(left) + u128::from(right) + u128::from(carry_in);
                let result = (wide as u64) & width;
                let carry = wide > u128::from(width);
                let overflow = ((left ^ result) & (right ^ result) & sign) != 0;
                (result, carry, overflow)
            } else {
                let borrow = u128::from(right) + u128::from(carry_in);
                let result = (u128::from(left).wrapping_sub(borrow) as u64) & width;
                let carry = borrow > u128::from(left);
                let overflow = ((left ^ right) & (left ^ result) & sign) != 0;
                (result, carry, overflow)
            }
        }
        0 | 5 | 7 => {
            if operation == 0 {
                let wide = u128::from(left) + u128::from(right);
                let result = (wide as u64) & width;
                let carry = wide > u128::from(width);
                let overflow = ((left ^ result) & (right ^ result) & sign) != 0;
                (result, carry, overflow)
            } else {
                let result = left.wrapping_sub(right) & width;
                let carry = right > left;
                let overflow = ((left ^ right) & (left ^ result) & sign) != 0;
                (result, carry, overflow)
            }
        }
        _ => (left, false, false),
    };

    set_flags(state, result, width, bits, carry, overflow);
    result
}

/// Applies the x86 INC/DEC register operation without the generic ALU dispatch. Both forms
/// leave CF untouched; they define OF/PF/ZF/SF and, as the rest of this interpreter does, clear
/// AF. Keeping the carry bit separate also avoids the old clear-then-restore dance.
fn inc_dec(value: u64, size: u8, state: &mut GuestState, increment: bool) -> u64 {
    let width = mask(size);
    let bits = bit_count(size);
    let sign = 1_u64 << (bits - 1);
    let result = if increment {
        value.wrapping_add(1)
    } else {
        value.wrapping_sub(1)
    } & width;
    let overflow = if increment {
        result == sign
    } else {
        result == sign - 1
    };
    let mut computed = (state.rflags & flags::CF) | flags::RESERVED;
    if overflow {
        computed |= flags::OF;
    }
    if (result & 0xff).count_ones().is_multiple_of(2) {
        computed |= flags::PF;
    }
    if result == 0 {
        computed |= flags::ZF;
    }
    if result & sign != 0 {
        computed |= flags::SF;
    }
    state.rflags = (state.rflags & !flags::ARITHMETIC) | computed;
    result
}

fn logical_flags(result: u64, size: u8, state: &mut GuestState) {
    let width = mask(size);
    let bits = bit_count(size);
    state.rflags &= !flags::ARITHMETIC;
    set_flags(state, result & width, width, bits, false, false);
}

#[inline]
fn set_flags(
    state: &mut GuestState,
    result: u64,
    width: u64,
    bits: u32,
    carry: bool,
    overflow: bool,
) {
    let sign = 1_u64 << (bits - 1);
    let parity = (result & 0xff).count_ones().is_multiple_of(2);
    let mut computed = flags::RESERVED;
    if carry {
        computed |= flags::CF;
    }
    if overflow {
        computed |= flags::OF;
    }
    if parity {
        computed |= flags::PF;
    }
    if result & width == 0 {
        computed |= flags::ZF;
    }
    if result & sign != 0 {
        computed |= flags::SF;
    }
    state.rflags = (state.rflags & !flags::ARITHMETIC) | computed;
}

#[inline]
fn condition(code: u8, state: &GuestState) -> bool {
    match code {
        0x0 => state.flag(flags::OF),
        0x1 => !state.flag(flags::OF),
        0x2 => state.flag(flags::CF),
        0x3 => !state.flag(flags::CF),
        0x4 => state.flag(flags::ZF),
        0x5 => !state.flag(flags::ZF),
        0x6 => state.flag(flags::CF) || state.flag(flags::ZF),
        0x7 => !state.flag(flags::CF) && !state.flag(flags::ZF),
        0x8 => state.flag(flags::SF),
        0x9 => !state.flag(flags::SF),
        0xa => state.flag(flags::PF),
        0xb => !state.flag(flags::PF),
        0xc => state.flag(flags::SF) != state.flag(flags::OF),
        0xd => state.flag(flags::SF) == state.flag(flags::OF),
        0xe => state.flag(flags::ZF) || state.flag(flags::SF) != state.flag(flags::OF),
        0xf => !state.flag(flags::ZF) && state.flag(flags::SF) == state.flag(flags::OF),
        _ => false,
    }
}

/// `operation` is the group-2 sub-opcode: 4/5 shift left, 6/7 logical right, 7 arithmetic right.
fn shift(operation: u8, value: u64, count: u64, size: u8, state: &mut GuestState) -> u64 {
    let width = mask(size);
    let bits = bit_count(size);
    let value = value & width;
    // x86 masks the count to five bits for 8/16/32-bit operands and six for 64-bit; rotates are
    // then taken modulo the operand width. A zero effective count leaves every flag unchanged.
    let count = count & if bits == 64 { 0x3f } else { 0x1f };
    let count = if operation <= 1 {
        count % u64::from(bits)
    } else {
        count
    };
    if count == 0 {
        return value;
    }
    if operation <= 1 {
        // ROL/ROR define only CF (and OF for a count of one); ZF/SF/PF keep their old values.
        state.rflags &= !(flags::CF | flags::OF);
    } else {
        state.rflags &= !(flags::CF | flags::OF | flags::ZF | flags::SF | flags::PF);
    }
    let (result, carry) = match operation {
        // ROL: rotate left within the operand width. The last bit rotated into the low bit is
        // the carry; ROR symmetrically carries the last bit rotated into the high bit.
        0 => {
            let result = ((value << count) | (value >> (u64::from(bits) - count))) & width;
            let carry = result & 1 != 0;
            (result & width, carry)
        }
        1 => {
            let result = ((value >> count) | (value << (u64::from(bits) - count))) & width;
            let carry = (result >> (bits - 1)) & 1 != 0;
            (result & width, carry)
        }
        // SHL and SAL.
        4 | 6 => {
            let effective = count.min(u64::from(bits) + 1);
            let wide = u128::from(value) << effective;
            let result = (wide as u64) & width;
            let carry = (wide >> u128::from(bits)) & 1 != 0;
            (result, carry)
        }
        // SHR: logical right.
        5 => {
            let effective = count.min(u64::from(bits) + 1);
            let carry = (u128::from(value) >> u128::from(effective - 1)) & 1 != 0;
            (value >> effective.min(63), carry)
        }
        // SAR: arithmetic right.
        7 => {
            let shift_by = count.min(u64::from(bits) - 1);
            let signed = if bits == 64 {
                (value as i64) >> shift_by
            } else if bits == 32 {
                ((value as u32 as i32) >> shift_by) as i64
            } else if bits == 16 {
                ((value as u16 as i16) >> shift_by) as i64
            } else {
                ((value as u8 as i8) >> shift_by) as i64
            } as u64;
            let carry = (u128::from(value) >> u128::from(shift_by)) & 1 != 0;
            (signed & width, carry)
        }
        _ => (value, false),
    };
    if operation <= 1 {
        if carry {
            state.rflags |= flags::CF;
        }
        if count == 1 {
            let msb = (result >> (bits - 1)) & 1 != 0;
            let next = (result >> (bits - 2)) & 1 != 0;
            let overflow = if operation == 0 {
                msb ^ carry
            } else {
                msb ^ next
            };
            if overflow {
                state.rflags |= flags::OF;
            }
        }
        return result & width;
    }
    set_flags(state, result & width, width, bits, carry, false);
    state.rflags &= !flags::OF;
    result & width
}

/// SHLD/SHRD: the result takes bits from both registers and keeps the last bit shifted out in
/// CF. A count at or beyond the operand size yields the source register, and past that zero;
/// the architecture leaves those cases undefined, so the choice is documented rather than
/// guessed per title.
fn shift_double(
    destination: u64,
    source: u64,
    count: u64,
    size: u8,
    left: bool,
    state: &mut GuestState,
) -> u64 {
    let width = mask(size);
    let bits = u64::from(bit_count(size));
    let destination = destination & width;
    let source = source & width;
    let count = count & 0x3f;
    if count == 0 {
        return destination;
    }
    let (result, carry) = if left {
        let carry = (destination >> (bits - count.min(bits))) & 1 != 0;
        let result = if count < bits {
            ((destination << count) | (source >> (bits - count))) & width
        } else if count == bits {
            source
        } else {
            0
        };
        (result, carry)
    } else {
        let carry = (destination >> (count.min(bits) - 1)) & 1 != 0;
        let result = if count < bits {
            ((destination >> count) | (source << (bits - count))) & width
        } else if count == bits {
            source
        } else {
            0
        };
        (result, carry)
    };
    set_flags(state, result, width, bit_count(size), carry, false);
    state.rflags &= !flags::OF;
    if count == 1 {
        let sign = 1_u64 << (bit_count(size) - 1);
        if (destination & sign != 0) != (result & sign != 0) {
            state.rflags |= flags::OF;
        }
    }
    result
}

fn multiply(value: u64, size: u8, signed: bool, state: &mut GuestState) -> Result<(), CpuError> {
    if size < 4 {
        let width = mask(size);
        let right = value & width;
        let left = state.registers[GuestState::RAX] & width;
        let product = if signed {
            if size == 1 {
                (left as u8 as i8 as i16).wrapping_mul(right as u8 as i8 as i16) as u16 as u64
            } else {
                (left as u16 as i16 as i32).wrapping_mul(right as u16 as i16 as i32) as u32 as u64
            }
        } else {
            left.wrapping_mul(right)
        };
        let high = (product >> bit_count(size)) & width;
        state.registers[GuestState::RAX] =
            (state.registers[GuestState::RAX] & !width) | (product & width);
        if size != 1 {
            state.registers[GuestState::RDX] = (state.registers[GuestState::RDX] & !width) | high;
        }
        if size == 1 {
            state.registers[GuestState::RAX] =
                (state.registers[GuestState::RAX] & !0xffff) | (product & 0xffff);
        }
        let overflow = if signed {
            let sign = if product & (1 << (bit_count(size) - 1)) != 0 {
                width
            } else {
                0
            };
            high != sign
        } else {
            high != 0
        };
        state.rflags &= !(flags::CF | flags::OF);
        if overflow {
            state.rflags |= flags::CF | flags::OF;
        }
        return Ok(());
    }
    let width = mask(size);
    let left = state.registers[GuestState::RAX] & width;
    let value = value & width;
    let (low, high, overflow) = if signed {
        let (left, right) = if size == 8 {
            (left as i64 as i128, value as i64 as i128)
        } else {
            (left as u32 as i32 as i128, value as u32 as i32 as i128)
        };
        let product = left.wrapping_mul(right);
        let low = product as u64 & width;
        let high = ((product >> bit_count(size)) as u64) & width;
        let sign_extension = if product < 0 { width } else { 0 };
        (low, high, high != sign_extension)
    } else {
        let product = u128::from(left) * u128::from(value);
        let low = product as u64 & width;
        let high = ((product >> bit_count(size)) as u64) & width;
        (low, high, high != 0)
    };
    write_register(state, GuestState::RAX as u8, size, low, true);
    write_register(state, GuestState::RDX as u8, size, high, true);
    state.rflags &= !(flags::CF | flags::OF);
    if overflow {
        state.rflags |= flags::CF | flags::OF;
    }
    Ok(())
}

/// CF and OF are the only architectural flags defined after a two-operand or immediate IMUL.
/// They are set when the signed product does not fit the destination width.
fn set_imul_flags(state: &mut GuestState, size: u8, left: u64, right: u64) {
    let fits = match size {
        1 => {
            let product = i16::from(left as u8 as i8) * i16::from(right as u8 as i8);
            i8::try_from(product).is_ok()
        }
        2 => {
            let product = i32::from(left as u16 as i16) * i32::from(right as u16 as i16);
            i16::try_from(product).is_ok()
        }
        4 => {
            let product = i64::from(left as u32 as i32) * i64::from(right as u32 as i32);
            i32::try_from(product).is_ok()
        }
        _ => {
            let product = i128::from(left as i64) * i128::from(right as i64);
            i64::try_from(product).is_ok()
        }
    };
    state.rflags &= !(flags::CF | flags::OF);
    if !fits {
        state.rflags |= flags::CF | flags::OF;
    }
}

fn divide(value: u64, size: u8, signed: bool, state: &mut GuestState) -> Result<(), CpuError> {
    let rip = state.rip;
    if size < 4 {
        let width = mask(size);
        let divisor = value & width;
        if divisor == 0 {
            return Err(CpuError::DivisionByZero { rip });
        }
        let low = state.registers[GuestState::RAX] & width;
        let high = if size == 1 {
            0
        } else {
            state.registers[GuestState::RDX] & width
        };
        let dividend = (high << bit_count(size)) | low;
        let (quotient, remainder) = if signed {
            let dividend = if size == 1 {
                dividend as u16 as i16 as i128
            } else {
                dividend as u32 as i32 as i128
            };
            let divisor = if size == 1 {
                divisor as u8 as i8 as i128
            } else {
                divisor as u16 as i16 as i128
            };
            let quotient = dividend / divisor;
            let remainder = dividend % divisor;
            let minimum = -(1_i128 << (bit_count(size) - 1));
            let maximum = (1_i128 << (bit_count(size) - 1)) - 1;
            if quotient < minimum || quotient > maximum {
                return Err(CpuError::DivisionOverflow { rip });
            }
            (quotient as u64 & width, remainder as u64 & width)
        } else {
            let quotient = dividend / divisor;
            let remainder = dividend % divisor;
            if quotient > width {
                return Err(CpuError::DivisionOverflow { rip });
            }
            (quotient, remainder)
        };
        if size == 1 {
            state.registers[GuestState::RAX] = (state.registers[GuestState::RAX] & !0xffff)
                | (quotient & 0xff)
                | ((remainder & 0xff) << 8);
        } else {
            write_register(state, GuestState::RAX as u8, size, quotient, true);
            write_register(state, GuestState::RDX as u8, size, remainder, true);
        }
        return Ok(());
    }
    let width = mask(size);
    let divisor = value & width;
    if divisor == 0 {
        return Err(CpuError::DivisionByZero { rip });
    }
    let high = read_register(state, GuestState::RDX as u8, size, true) & width;
    let low = state.registers[GuestState::RAX] & width;
    let (quotient, remainder) = if signed {
        let dividend = if size == 8 {
            (i128::from(high as i64) << 64) | i128::from(low)
        } else {
            i128::from((high << 32 | low) as i64)
        };
        let divisor = if size == 8 {
            divisor as i64 as i128
        } else {
            divisor as u32 as i32 as i128
        };
        let quotient = dividend / divisor;
        let remainder = dividend % divisor;
        let fits = if size == 8 {
            quotient >= i128::from(i64::MIN) && quotient <= i128::from(i64::MAX)
        } else {
            quotient >= i128::from(i32::MIN) && quotient <= i128::from(i32::MAX)
        };
        if !fits {
            return Err(CpuError::DivisionOverflow { rip });
        }
        (quotient as u64, remainder as u64)
    } else {
        let dividend = (u128::from(high) << bit_count(size)) | u128::from(low);
        let quotient = dividend / u128::from(divisor);
        let remainder = dividend % u128::from(divisor);
        if quotient > u128::from(width) {
            return Err(CpuError::DivisionOverflow { rip });
        }
        (quotient as u64, remainder as u64)
    };
    write_register(state, GuestState::RAX as u8, size, quotient & width, true);
    write_register(state, GuestState::RDX as u8, size, remainder & width, true);
    Ok(())
}

fn push_u64(memory: &mut dyn Memory, state: &mut GuestState, value: u64) -> Result<(), CpuError> {
    let stack = state.rsp().wrapping_sub(8);
    write_value(memory, stack, 8, value)?;
    state.registers[GuestState::RSP] = stack;
    Ok(())
}

fn pop_u64(memory: &dyn Memory, state: &mut GuestState) -> Result<u64, CpuError> {
    let stack = state.rsp();
    let value = read_value(memory, stack, 8)?;
    state.registers[GuestState::RSP] = stack.wrapping_add(8);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    fn synthetic(code: &[u8], data: &[(usize, u64)]) -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x300];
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
        put(&mut bytes, header + 32, &0x200_u64.to_le_bytes());
        put(&mut bytes, header + 40, &0x200_u64.to_le_bytes());
        put(&mut bytes, 0x100, code);
        // Data addresses are guest virtual addresses in the one segment, whose file offset is
        // 0x100 and whose virtual address is 0x1000.
        for (address, value) in data {
            // Data above 0x1000 is addressed in the mapped segment; low addresses are raw file
            // offsets used by the import-dispatch fixtures.
            let offset = if *address >= 0x1000 {
                0x100 + (*address - 0x1000)
            } else {
                *address
            };
            put(&mut bytes, offset, &value.to_le_bytes());
        }
        bytes
    }

    struct SetResult(u64);

    impl HostCall for SetResult {
        fn call(&mut self, _token: u64, state: &mut GuestState) -> Result<(), CpuError> {
            state.registers[0] = self.0;
            Ok(())
        }
    }

    struct FailHost;

    impl HostCall for FailHost {
        fn call(&mut self, _token: u64, _state: &mut GuestState) -> Result<(), CpuError> {
            Err(CpuError::Host("provider refused".to_owned()))
        }
    }

    fn run(code: &[u8], data: &[(usize, u64)]) -> RunResult {
        try_run(code, data).expect("run")
    }

    fn try_run(code: &[u8], data: &[(usize, u64)]) -> Result<RunResult, CpuError> {
        let mut image = arcane_loader::load(&synthetic(code, data)).expect("load");
        Interpreter::new().run(&mut image)
    }

    fn try_run_image(
        code: &[u8],
        data: &[(usize, u64)],
    ) -> Result<(RunResult, arcane_loader::LoadedImage), CpuError> {
        let mut image = arcane_loader::load(&synthetic(code, data)).expect("load");
        let result = Interpreter::new().run(&mut image)?;
        Ok((result, image))
    }

    fn run_image(code: &[u8], data: &[(usize, u64)]) -> (RunResult, arcane_loader::LoadedImage) {
        try_run_image(code, data).expect("run")
    }

    fn float_bits(value: f32) -> u64 {
        u64::from(value.to_bits())
    }

    fn pair(low: f32, high: f32) -> u64 {
        (float_bits(high) << 32) | float_bits(low)
    }

    /// Counts instruction fetches and can make a wide fetch fail at an executable boundary while
    /// still allowing an exact-width fetch that fits.
    struct CountedMemory {
        bytes: Vec<u8>,
        fetch_calls: std::cell::Cell<usize>,
        fetch_limit: Option<u64>,
    }

    impl CountedMemory {
        fn new(bytes: &[u8], fetch_limit: Option<u64>) -> Self {
            Self {
                bytes: bytes.to_vec(),
                fetch_calls: std::cell::Cell::new(0),
                fetch_limit,
            }
        }
    }

    impl Memory for CountedMemory {
        fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
            let end = address
                .checked_add(out.len() as u64)
                .ok_or(CpuError::Memory {
                    rip: address,
                    length: out.len(),
                })?;
            if end > self.bytes.len() as u64 {
                return Err(CpuError::Memory {
                    rip: address,
                    length: out.len(),
                });
            }
            out.copy_from_slice(&self.bytes[address as usize..end as usize]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
            let end = address
                .checked_add(bytes.len() as u64)
                .ok_or(CpuError::Memory {
                    rip: address,
                    length: bytes.len(),
                })?;
            if end > self.bytes.len() as u64 {
                return Err(CpuError::Memory {
                    rip: address,
                    length: bytes.len(),
                });
            }
            self.bytes[address as usize..end as usize].copy_from_slice(bytes);
            Ok(())
        }

        fn fetch(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
            self.fetch_calls.set(self.fetch_calls.get() + 1);
            let end = address
                .checked_add(out.len() as u64)
                .ok_or(CpuError::Memory {
                    rip: address,
                    length: out.len(),
                })?;
            if self.fetch_limit.is_some_and(|limit| end > limit) {
                return Err(CpuError::Memory {
                    rip: address,
                    length: out.len(),
                });
            }
            self.read(address, out)
        }
    }

    /// Executable-epoch memory used to exercise the persistent instruction window directly.
    struct EpochMemory {
        bytes: std::cell::RefCell<Vec<u8>>,
        epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
        fetch_calls: std::cell::Cell<usize>,
    }

    impl EpochMemory {
        fn from_code(code: &[u8]) -> Self {
            let mut bytes = vec![0xf4; 2048];
            bytes[..code.len()].copy_from_slice(code);
            Self {
                bytes: std::cell::RefCell::new(bytes),
                epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
                fetch_calls: std::cell::Cell::new(0),
            }
        }
    }

    impl Memory for EpochMemory {
        fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
            let bytes = self.bytes.borrow();
            let end = address
                .checked_add(out.len() as u64)
                .ok_or(CpuError::Memory {
                    rip: address,
                    length: out.len(),
                })?;
            if end > bytes.len() as u64 {
                return Err(CpuError::Memory {
                    rip: address,
                    length: out.len(),
                });
            }
            out.copy_from_slice(&bytes[address as usize..end as usize]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
            let mut target = self.bytes.borrow_mut();
            let end = address
                .checked_add(bytes.len() as u64)
                .ok_or(CpuError::Memory {
                    rip: address,
                    length: bytes.len(),
                })?;
            if end > target.len() as u64 {
                return Err(CpuError::Memory {
                    rip: address,
                    length: bytes.len(),
                });
            }
            target[address as usize..end as usize].copy_from_slice(bytes);
            drop(target);
            self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        fn fetch(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
            self.fetch_calls.set(self.fetch_calls.get() + 1);
            self.read(address, out)
        }

        fn executable_epoch_handle(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicU64>> {
            Some(std::sync::Arc::clone(&self.epoch))
        }
    }

    #[test]
    fn cursor_prefetches_one_instruction_window() {
        let memory = CountedMemory::new(
            &[
                0x48, 0x8b, 0x44, 0x24, 0x08, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
            None,
        );
        let mut cache = InstructionCache::new();
        let mut cursor = Cursor::new(&mut cache, 0, None);
        assert_eq!(cursor.u8(&memory).expect("opcode"), 0x48);
        assert_eq!(cursor.u8(&memory).expect("opcode"), 0x8b);
        assert_eq!(cursor.u8(&memory).expect("modrm"), 0x44);
        assert_eq!(cursor.u8(&memory).expect("sib"), 0x24);
        assert_eq!(cursor.u8(&memory).expect("disp"), 0x08);
        assert_eq!(memory.fetch_calls.get(), 1);
    }

    #[test]
    fn cursor_falls_back_to_an_exact_fetch_at_an_executable_boundary() {
        let mut bytes = vec![0_u8; 0x20];
        bytes[0x0e..0x10].copy_from_slice(&0x1234_u16.to_le_bytes());
        let memory = CountedMemory::new(&bytes, Some(0x10));
        let mut cache = InstructionCache::new();
        let mut cursor = Cursor::new(&mut cache, 0x0e, None);
        assert_eq!(cursor.u16(&memory).expect("boundary word"), 0x1234);
        assert_eq!(memory.fetch_calls.get(), 2, "wide miss then exact retry");

        let memory = CountedMemory::new(&bytes, Some(0x0e));
        let mut cache = InstructionCache::new();
        let mut cursor = Cursor::new(&mut cache, 0x0e, None);
        assert!(cursor.u16(&memory).is_err(), "the exact fetch still checks");
    }

    #[test]
    fn cmp_with_a_disp32_memory_operand_reads_the_addressed_value() {
        // mov rdi, 0x1000; mov rbx, 0xa0; cmp rbx, [rdi+0x140]; hlt
        // The operand at 0x1140 is far larger than 0xa0, so an unsigned compare sets CF.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0x48, 0xbb, 0xa0, 0, 0, 0, 0, 0, 0, 0, // mov rbx, 0xa0
            0x48, 0x3b, 0x9f, 0x40, 0x01, 0, 0, // cmp rbx, [rdi+0x140]
            0xf4,
        ];
        let result = run(&code, &[(0x1140, 0x489f_ffe0)]);
        assert!(result.state.flag(flags::CF), "0xa0 is below the operand");
        assert!(!result.state.flag(flags::ZF));
        assert!(result.state.flag(flags::SF), "the subtraction is negative");
    }

    #[test]
    fn a_sixteen_bit_conditional_move_copies_only_the_low_word() {
        // mov rax, 0x123456789abcdef0; mov rcx, 1; test rcx, rcx; cmovne ax, cx;
        // xor ecx, ecx; test rcx, rcx; cmovne ax, cx; hlt
        let code = [
            0x48, 0xb8, 0xf0, 0xde, 0xbc, 0x9a, 0x78, 0x56, 0x34, 0x12, // mov rax, imm64
            0x48, 0xc7, 0xc1, 0x01, 0, 0, 0, // mov rcx, 1
            0x48, 0x85, 0xc9, // test rcx, rcx
            0x66, 0x0f, 0x45, 0xc1, // cmovne ax, cx
            0x48, 0x31, 0xc9, // xor rcx, rcx
            0x48, 0x85, 0xc9, // test rcx, rcx
            0x66, 0x0f, 0x45, 0xc1, // cmovne ax, cx (not taken)
            0xf4,
        ];
        let result = run(&code, &[]);
        // The first move takes the low word; the second leaves it because ZF is set. The upper
        // 48 bits of RAX must survive both.
        assert_eq!(result.state.rax(), 0x1234_5678_9abc_0001);
    }

    #[test]
    fn a_sixteen_bit_conditional_move_reads_a_memory_source() {
        // mov rax, 0x123456789abcdef0; mov rdi, 0x1000; mov rcx, 1; test rcx, rcx;
        // cmovne ax, [rdi+0x140]; hlt
        let code = [
            0x48, 0xb8, 0xf0, 0xde, 0xbc, 0x9a, 0x78, 0x56, 0x34, 0x12, // mov rax, imm64
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0x48, 0xc7, 0xc1, 0x01, 0, 0, 0, // mov rcx, 1
            0x48, 0x85, 0xc9, // test rcx, rcx
            0x66, 0x0f, 0x45, 0x87, 0x40, 0x01, 0, 0, // cmovne ax, [rdi+0x140]
            0xf4,
        ];
        let result = run(&code, &[(0x1140, 0xbeef)]);
        assert_eq!(result.state.rax(), 0x1234_5678_9abc_beef);
    }

    #[test]
    fn legacy_movq_transfers_between_an_xmm_register_and_a_general_register() {
        // The real `vcruntime140!memset` prologue uses `66 49 0F 6E C1` (movq xmm0, r9) and
        // returns the value through xmm. Both directions must follow the legacy encoding, not
        // only the VEX form.
        let code = [
            0x49, 0xb9, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // mov r9, imm64
            0x66, 0x49, 0x0f, 0x6e, 0xc1, // movq xmm0, r9
            0x48, 0x31, 0xc9, // xor rcx, rcx
            0x66, 0x48, 0x0f, 0x7e, 0xc1, // movq rcx, xmm0
            0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(
            result.state.registers[GuestState::RCX],
            0x1122_3344_5566_7788
        );
        assert_eq!(result.state.xmm[0], 0x1122_3344_5566_7788);
    }

    #[test]
    fn legacy_pcmpeqb_and_pmovmskb_report_equal_bytes() {
        // mov rax, 0x0102030405060708; movq xmm0, rax; movq xmm1, rax;
        // pcmpeqb xmm1, xmm0; pmovmskb ecx, xmm1; hlt
        let code = [
            0x48, 0xb8, 0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // mov rax, imm64
            0x66, 0x48, 0x0f, 0x6e, 0xc0, // movq xmm0, rax
            0x66, 0x48, 0x0f, 0x6e, 0xc8, // movq xmm1, rax
            0x66, 0x0f, 0x74, 0xc8, // pcmpeqb xmm1, xmm0
            0x66, 0x0f, 0xd7, 0xc9, // pmovmskb ecx, xmm1
            0xf4,
        ];
        let result = run(&code, &[]);
        // The low eight bytes are equal and have their high bit set; the rest are zero.
        assert_eq!(
            result.state.xmm[1],
            0xffff_ffff_ffff_ffff_ffff_ffff_ffff_ffff
        );
        assert_eq!(
            result.state.registers[GuestState::RCX] & 0xffff_ffff,
            0xffff
        );
    }

    #[test]
    fn plain_bsf_and_bsr_find_the_bit_index() {
        // mov edx, 0x18; bsf ecx, edx; bsr esi, edx; hlt
        let code = [
            0xba, 0x18, 0x00, 0x00, 0x00, // mov edx, 0x18
            0x0f, 0xbc, 0xca, // bsf ecx, edx
            0x0f, 0xbd, 0xf2, // bsr esi, edx
            0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.registers[GuestState::RCX] & 0xffff_ffff, 3);
        assert_eq!(result.state.registers[GuestState::RSI] & 0xffff_ffff, 4);
    }

    #[test]
    fn legacy_por_ors_the_whole_register() {
        // mov rax, 0x0f0f0f0f0f0f0f0f; movq xmm0, rax; mov rdx, 0xf0f0f0f0f0f0f0f0;
        // movq xmm1, rdx; por xmm0, xmm1; hlt
        let code = [
            0x48, 0xb8, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, // mov rax, imm64
            0x66, 0x48, 0x0f, 0x6e, 0xc0, // movq xmm0, rax
            0x48, 0xba, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, // mov rdx, imm64
            0x66, 0x48, 0x0f, 0x6e, 0xca, // movq xmm1, rdx
            0x66, 0x0f, 0xeb, 0xc1, // por xmm0, xmm1
            0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.xmm[0], u128::from(u64::MAX));
    }

    #[test]
    fn legacy_pshuflw_repeats_the_low_word() {
        // mov rax, 0x0102030405060708; movq xmm0, rax; pshuflw xmm1, xmm0, 0; hlt
        let code = [
            0x48, 0xb8, 0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // mov rax, imm64
            0x66, 0x48, 0x0f, 0x6e, 0xc0, // movq xmm0, rax
            0xf2, 0x0f, 0x70, 0xc8, 0x00, // pshuflw xmm1, xmm0, 0
            0xf4,
        ];
        let result = run(&code, &[]);
        // `movq` zeroes the upper half, so only the four low words are shuffled.
        assert_eq!(result.state.xmm[1], 0x0708_0708_0708_0708);
    }

    #[test]
    fn legacy_pshufd_broadcasts_a_dword() {
        // mov rax, 0x1122334455667788; movq xmm0, rax; pshufd xmm1, xmm0, 0; movq rcx, xmm1; hlt
        let code = [
            0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // mov rax, imm64
            0x66, 0x48, 0x0f, 0x6e, 0xc0, // movq xmm0, rax
            0x66, 0x0f, 0x70, 0xc8, 0x00, // pshufd xmm1, xmm0, 0
            0x66, 0x48, 0x0f, 0x7e, 0xc9, // movq rcx, xmm1
            0xf4,
        ];
        let result = run(&code, &[]);
        let lane = 0x5566_7788_u128;
        assert_eq!(
            result.state.xmm[1],
            lane | (lane << 32) | (lane << 64) | (lane << 96)
        );
        assert_eq!(
            result.state.registers[GuestState::RCX],
            0x5566_7788_5566_7788
        );
    }

    #[test]
    fn legacy_movapd_and_movupd_move_the_whole_register() {
        // mov rax, imm; movq xmm0, rax; movapd [rdi], xmm0; movupd xmm1, [rdi];
        // movq rcx, xmm1; hlt
        let code = [
            0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // mov rax, imm64
            0x66, 0x48, 0x0f, 0x6e, 0xc0, // movq xmm0, rax
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0x66, 0x0f, 0x29, 0x07, // movapd [rdi], xmm0
            0x66, 0x0f, 0x10, 0x0f, // movupd xmm1, [rdi]
            0x66, 0x48, 0x0f, 0x7e, 0xc9, // movq rcx, xmm1
            0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(
            result.state.registers[GuestState::RCX],
            0x1122_3344_5566_7788
        );
        assert_eq!(result.state.xmm[1], 0x1122_3344_5566_7788);
    }

    #[test]
    fn a_misaligned_movapd_is_reported() {
        // movaps/movapd require 16-byte alignment; the unaligned form is a different encoding.
        let code = [
            0x48, 0xbf, 0x08, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1008
            0x66, 0x0f, 0x29, 0x07, // movapd [rdi], xmm0
            0xf4,
        ];
        let error = try_run(&code, &[]).expect_err("misaligned movapd must be refused");
        assert!(matches!(error, CpuError::Misaligned { .. }), "{error:?}");
    }

    #[test]
    fn legacy_punpcklbw_broadcasts_the_low_bytes() {
        // mov rax, 0x0102030405060708; movq xmm0, rax; punpcklbw xmm0, xmm0; hlt
        let code = [
            0x48, 0xb8, 0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // mov rax, imm64
            0x66, 0x48, 0x0f, 0x6e, 0xc0, // movq xmm0, rax
            0x66, 0x0f, 0x60, 0xc0, // punpcklbw xmm0, xmm0
            0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(
            result.state.xmm[0],
            u128::from_le_bytes([8, 8, 7, 7, 6, 6, 5, 5, 4, 4, 3, 3, 2, 2, 1, 1])
        );
    }

    #[test]
    fn legacy_movd_zero_extends_the_low_lane_and_stores_to_memory() {
        // mov eax, 0x12345678; movd xmm2, eax; movd [rdi], xmm2; hlt
        let code = [
            0xb8, 0x78, 0x56, 0x34, 0x12, // mov eax, 0x12345678
            0x66, 0x0f, 0x6e, 0xd0, // movd xmm2, eax
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0x66, 0x0f, 0x7e, 0x17, // movd [rdi], xmm2
            0xf4,
        ];
        let (result, image) = run_image(&code, &[]);
        assert_eq!(
            image.arena.read(0x1000, 4).expect("stored"),
            &[0x78, 0x56, 0x34, 0x12]
        );
        assert_eq!(result.state.xmm[2], 0x1234_5678);
    }

    #[test]
    fn a_legacy_mmx_form_of_the_move_is_refused() {
        // Without the 66 prefix, 0F 6E is the MMX encoding, which this interpreter does not model.
        let code = [0x0f, 0x6e, 0xc0, 0xf4];
        let error = try_run(&code, &[]).expect_err("the MMX form must be refused");
        assert!(matches!(error, CpuError::Unsupported { .. }), "{error:?}");
    }

    #[test]
    fn vmovq_stores_the_low_xmm_lane_into_a_general_register() {
        // mov rax, 0x1122334455667788; vmovq xmm0, rax; mov rcx, 0;
        // vmovq rcx, xmm0; hlt
        let code = [
            0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // mov rax, imm64
            0xc4, 0xe1, 0xf9, 0x6e, 0xc0, // vmovq xmm0, rax
            0x48, 0x31, 0xc9, // xor rcx, rcx
            0xc4, 0xe1, 0xf9, 0x7e, 0xc1, // vmovq rcx, xmm0
            0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(
            result.state.registers[GuestState::RCX],
            0x1122_3344_5566_7788
        );
    }

    #[test]
    fn vmovq_stores_the_low_xmm_lane_to_memory() {
        // mov rax, 0x1122334455667788; vmovq xmm0, rax; mov rdi, 0x1000;
        // vmovq [rdi+0x140], xmm0; hlt
        let code = [
            0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // mov rax, imm64
            0xc4, 0xe1, 0xf9, 0x6e, 0xc0, // vmovq xmm0, rax
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0xc4, 0xe1, 0xf9, 0x7e, 0x87, 0x40, 0x01, 0, 0, // vmovq [rdi+0x140], xmm0
            0xf4,
        ];
        let (_, image) = run_image(&code, &[]);
        assert_eq!(
            image.arena.read(0x1140, 8).expect("stored"),
            &0x1122_3344_5566_7788_u64.to_le_bytes()
        );
    }

    #[test]
    fn the_allocator_epilogue_updates_the_cursor_and_free_counters() {
        // The allocator at 0x140069d80 loads its cursor and remaining-free counters as one
        // 16-byte SSE value, advances the cursor with the low lane, and subtracts the request
        // from the high lane extracted by vpextrq. Both stores must reach guest memory.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0x48, 0xb8, 0xf0, 0x3f, 0, 0, 0, 0, 0, 0, // mov rax, 0x3ff0
            0xc5, 0xfa, 0x6f, 0x87, 0x40, 0x01, 0, 0, // vmovdqu xmm0, [rdi+0x140]
            0xc4, 0xe1, 0xf9, 0x7e, 0xc1, // vmovq rcx, xmm0
            0x48, 0x01, 0xc1, // add rcx, rax
            0x48, 0x89, 0x8f, 0x40, 0x01, 0, 0, // mov [rdi+0x140], rcx
            0xc4, 0xe3, 0xf9, 0x16, 0xc1, 0x01, // vpextrq rcx, xmm0, 1
            0x48, 0x29, 0xc1, // sub rcx, rax
            0x48, 0x89, 0x8f, 0x48, 0x01, 0, 0, // mov [rdi+0x148], rcx
            0x48, 0x3b, 0x8f, 0x50, 0x01, 0, 0, // cmp rcx, [rdi+0x150]
            0x73, 0x07, // jae +7
            0x48, 0x89, 0x8f, 0x50, 0x01, 0, 0, // mov [rdi+0x150], rcx
            0xf4,
        ];
        let (result, image) = run_image(
            &code,
            &[
                (0x1140, 0x1471_c1540),
                (0x1148, 0x20),
                (0x1150, 0x489f_ffe0),
            ],
        );
        assert_eq!(result.state.rax(), 0x3ff0);
        let read = |address: usize| {
            let bytes: [u8; 8] = image
                .arena
                .read(address, 8)
                .expect("read")
                .try_into()
                .unwrap();
            u64::from_le_bytes(bytes)
        };
        assert_eq!(read(0x1140), 0x1471_c1540 + 0x3ff0, "cursor advances");
        assert_eq!(read(0x1148), 0x20_u64.wrapping_sub(0x3ff0), "free shrinks");
        assert_eq!(read(0x1150), 0x489f_ffe0, "peak only moves down");
    }

    #[test]
    fn mov_stores_to_a_disp32_memory_operand() {
        // mov rdi, 0x1000; mov rcx, 0x1234; mov [rdi+0x140], rcx; mov rax, [rdi+0x140]; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0x48, 0xb9, 0x34, 0x12, 0, 0, 0, 0, 0, 0, // mov rcx, 0x1234
            0x48, 0x89, 0x8f, 0x40, 0x01, 0, 0, // mov [rdi+0x140], rcx
            0x48, 0x8b, 0x87, 0x40, 0x01, 0, 0, // mov rax, [rdi+0x140]
            0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 0x1234);
    }

    #[test]
    fn executes_mov_imm32_and_hlt() {
        let result = run(&[0x90, 0xb8, 42, 0, 0, 0, 0xf4], &[]);
        assert_eq!(result.state.rax(), 42);
        assert_eq!(result.instructions, 3);
        assert_eq!(result.state.rip, 0x1006);
    }

    #[test]
    fn ret_imm16_pops_the_return_and_adjusts_the_stack() {
        // mov rax, 0x1100; push rax; ret 8; then hlt at 0x1100.
        let code = [
            0x48, 0xb8, 0x00, 0x11, 0, 0, 0, 0, 0, 0, 0x50, 0xc2, 0x08, 0x00,
        ];
        let mut image = arcane_loader::load(&synthetic(&code, &[(0x1100, 0xf4)])).expect("load");
        let result = Interpreter::new()
            .with_stack_top(0x1180)
            .run(&mut image)
            .expect("run");
        assert_eq!(result.state.rip, 0x1100);
        assert_eq!(result.state.rsp(), 0x1188);
    }

    #[test]
    fn byte_alu_operations_keep_the_upper_register_bits() {
        // mov rdi, 0x1234; xor dil, dil; mov rax, rdi; hlt
        let code = [
            0x48, 0xbf, 0x34, 0x12, 0, 0, 0, 0, 0, 0, 0x40, 0x32, 0xff, 0x48, 0x89, 0xf8, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0x1200);
    }

    #[test]
    fn gs_segment_reads_the_supplied_teb_base() {
        // mov rax, gs:[0x30]; hlt -- the TEB self pointer at offset 0x30.
        let code = [0x65, 0x48, 0x8b, 0x04, 0x25, 0x30, 0, 0, 0, 0xf4];
        let mut image = arcane_loader::load(&synthetic(&code, &[(0x1030, 0x1234)])).expect("load");
        let mut interpreter = Interpreter::new().with_gs_base(0x1000);
        let result = interpreter.run(&mut image).expect("run");
        assert_eq!(result.state.rax(), 0x1234);
    }

    #[test]
    fn fs_segment_reads_the_supplied_base() {
        // mov rax, fs:[0x30]; hlt
        let code = [0x64, 0x48, 0x8b, 0x04, 0x25, 0x30, 0, 0, 0, 0xf4];
        let mut image = arcane_loader::load(&synthetic(&code, &[(0x1030, 0x5678)])).expect("load");
        let mut interpreter = Interpreter::new().with_fs_base(0x1000);
        let result = interpreter.run(&mut image).expect("run");
        assert_eq!(result.state.rax(), 0x5678);
    }

    #[test]
    fn lea_ignores_the_segment_base() {
        // lea rax, fs:[0x30]; hlt -- LEA must yield 0x30, not fs_base + 0x30.
        let code = [0x64, 0x48, 0x8d, 0x04, 0x25, 0x30, 0, 0, 0, 0xf4];
        let mut image = arcane_loader::load(&synthetic(&code, &[])).expect("load");
        let mut interpreter = Interpreter::new().with_fs_base(0x1000);
        let result = interpreter.run(&mut image).expect("run");
        assert_eq!(result.state.rax(), 0x30);
    }

    #[test]
    fn a_locked_byte_and_updates_memory_atomically() {
        // mov rdx, 0x1100; mov cl, 0x0f; lock and byte [rdx], cl; mov al, [rdx]; hlt
        let code = [
            0x48, 0xba, 0, 0x11, 0, 0, 0, 0, 0, 0, 0xb1, 0x0f, 0xf0, 0x20, 0x0a, 0x8a, 0x02, 0xf4,
        ];
        let result = run(&code, &[(0x1100, 0xff)]);
        assert_eq!(result.state.rax() & 0xff, 0x0f);
    }

    #[test]
    fn lock_cmpxchg_updates_only_on_equality() {
        // mov rax, 1; mov rcx, 2; mov rdx, 0x1100; lock cmpxchg [rdx], rcx;
        // mov rax, [rdx]; hlt
        let mut code = vec![
            0x48, 0xb8, 1, 0, 0, 0, 0, 0, 0, 0, 0x48, 0xb9, 2, 0, 0, 0, 0, 0, 0, 0, 0x48, 0xba, 0,
            0x11, 0, 0, 0, 0, 0, 0, 0xf0, 0x48, 0x0f, 0xb1, 0x0a, 0x48, 0x8b, 0x02, 0xf4,
        ];
        let result = run(&code, &[(0x1100, 1)]);
        assert_eq!(result.state.rax(), 2);
        assert!(result.state.flag(flags::ZF));

        // The same sequence with a mismatched accumulator leaves memory unchanged and loads it
        // back into RAX.
        code[2] = 3;
        let result = run(&code, &[(0x1100, 1)]);
        assert_eq!(result.state.rax(), 1);
        assert!(!result.state.flag(flags::ZF));
    }

    #[test]
    fn vroundps_256_rounds_all_eight_lanes_with_the_immediate_mode() {
        // ymm0 = [1.9, -1.1, 2.5, -2.5, +inf, -inf, 0.5, -0.5].
        // vroundps ymm1, ymm0, 9 selects floor (imm8 bits 1:0 = 1); bit 3 is reserved.
        let values = [
            1.9_f32,
            -1.1_f32,
            2.5_f32,
            -2.5_f32,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.5_f32,
            -0.5_f32,
        ];
        let expected = [
            1.0_f32,
            -2.0_f32,
            2.0_f32,
            -3.0_f32,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0_f32,
            -1.0_f32,
        ];
        let mut source = [0_u8; 32];
        for (lane, value) in values.into_iter().enumerate() {
            source[lane * 4..lane * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1100
            0x48, 0xbe, 0x00, 0x12, 0, 0, 0, 0, 0, 0, // mov rsi, 0x1200
            0xc5, 0xfe, 0x6f, 0x07, // vmovdqu ymm0, [rdi]
            0xc4, 0xe3, 0x7d, 0x08, 0xc8, 0x09, // vroundps ymm1, ymm0, 9
            0xc5, 0xfe, 0x7f, 0x0e, // vmovdqu [rsi], ymm1
            0x48, 0x8b, 0x06, // mov rax, [rsi]
            0x48, 0x8b, 0x5e, 0x08, // mov rbx, [rsi+8]
            0x48, 0x8b, 0x4e, 0x10, // mov rcx, [rsi+16]
            0x48, 0x8b, 0x7e, 0x18, // mov rdi, [rsi+24]
            0xf4,
        ];
        let pairs = [
            (
                0x1100,
                u64::from_le_bytes(source[0..8].try_into().expect("low")),
            ),
            (
                0x1108,
                u64::from_le_bytes(source[8..16].try_into().expect("mid")),
            ),
            (
                0x1110,
                u64::from_le_bytes(source[16..24].try_into().expect("next")),
            ),
            (
                0x1118,
                u64::from_le_bytes(source[24..32].try_into().expect("high")),
            ),
        ];
        let result = run(&code, &pairs);
        let bits: [u32; 8] = expected.map(f32::to_bits);
        let pair = |a: u32, b: u32| (u64::from(b) << 32) | u64::from(a);
        assert_eq!(result.state.rax(), pair(bits[0], bits[1]));
        assert_eq!(result.state.registers[3], pair(bits[2], bits[3]));
        assert_eq!(result.state.registers[1], pair(bits[4], bits[5]));
        assert_eq!(result.state.registers[7], pair(bits[6], bits[7]));
    }

    #[test]
    fn vcvttps2dq_converts_256_bits_with_indefinite_for_out_of_range() {
        // ymm0 = [-1.9, 2.9, +inf, NaN, 2147483648.0, -2147483648.0, 0.0, -0.0];
        // ymm1 = vcvttps2dq ymm0. Results: -1, 2, 0x80000000, 0x80000000,
        // 0x80000000, 0x80000000, 0, 0.
        let mut source = [0_u8; 32];
        let values = [
            -1.9_f32,
            2.9_f32,
            f32::INFINITY,
            f32::NAN,
            2_147_483_648.0_f32,
            -2_147_483_648.0_f32,
            0.0_f32,
            -0.0_f32,
        ];
        for (lane, value) in values.into_iter().enumerate() {
            source[lane * 4..lane * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1100
            0x48, 0xbe, 0x00, 0x12, 0, 0, 0, 0, 0, 0, // mov rsi, 0x1200
            0xc5, 0xfe, 0x6f, 0x07, // vmovdqu ymm0, [rdi]
            0xc5, 0xfe, 0x5b, 0xc8, // vcvttps2dq ymm1, ymm0
            0xc5, 0xfe, 0x7f, 0x0e, // vmovdqu [rsi], ymm1
            0x48, 0x8b, 0x06, // mov rax, [rsi]
            0x48, 0x8b, 0x5e, 0x08, // mov rbx, [rsi+8]
            0x48, 0x8b, 0x4e, 0x10, // mov rcx, [rsi+16]
            0x48, 0x8b, 0x7e, 0x18, // mov rdi, [rsi+24]
            0xf4,
        ];
        let pairs = [
            (
                0x1100,
                u64::from_le_bytes(source[0..8].try_into().expect("low")),
            ),
            (
                0x1108,
                u64::from_le_bytes(source[8..16].try_into().expect("mid")),
            ),
            (
                0x1110,
                u64::from_le_bytes(source[16..24].try_into().expect("next")),
            ),
            (
                0x1118,
                u64::from_le_bytes(source[24..32].try_into().expect("high")),
            ),
        ];
        let result = run(&code, &pairs);
        let expected: [u32; 8] = [
            (-1_i32) as u32,
            2,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0,
            0,
        ];
        let pair = |a: u32, b: u32| (u64::from(b) << 32) | u64::from(a);
        assert_eq!(result.state.rax(), pair(expected[0], expected[1]));
        assert_eq!(result.state.registers[3], pair(expected[2], expected[3]));
        assert_eq!(result.state.registers[1], pair(expected[4], expected[5]));
        assert_eq!(result.state.registers[7], pair(expected[6], expected[7]));
    }

    #[test]
    fn lock_cmpxchg16b_swaps_on_equality_and_loads_on_mismatch() {
        // RAX=0x1111, RDX=0x2222, RBX=0x3333, RCX=0x4444, RDI=0x1100; memory matches
        // RDX:RAX, so lock cmpxchg16b stores RCX:RBX into [RDI] and sets ZF. Reload the
        // memory pair to verify the store.
        let mut code = vec![
            0x48, 0xb8, 0x11, 0x11, 0, 0, 0, 0, 0, 0, // mov rax, 0x1111
            0x48, 0xba, 0x22, 0x22, 0, 0, 0, 0, 0, 0, // mov rdx, 0x2222
            0x48, 0xbb, 0x33, 0x33, 0, 0, 0, 0, 0, 0, // mov rbx, 0x3333
            0x48, 0xb9, 0x44, 0x44, 0, 0, 0, 0, 0, 0, // mov rcx, 0x4444
            0x48, 0xbf, 0x00, 0x11, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1100
            0xf0, 0x48, 0x0f, 0xc7, 0x0f, // lock cmpxchg16b [rdi]
            0x48, 0x8b, 0x07, // mov rax, [rdi]
            0x48, 0x8b, 0x57, 0x08, // mov rdx, [rdi+8]
            0xf4,
        ];
        let result = run(&code, &[(0x1100, 0x1111), (0x1108, 0x2222)]);
        assert!(result.state.flag(flags::ZF));
        assert_eq!(result.state.rax(), 0x3333);
        assert_eq!(result.state.registers[2], 0x4444);

        // Change RAX to 0x9999: the comparison fails, memory stays unchanged and RDX:RAX
        // receives the 0x2222:0x1111 pair.
        code[2] = 0x99;
        code[3] = 0x99;
        let result = run(&code, &[(0x1100, 0x1111), (0x1108, 0x2222)]);
        assert!(!result.state.flag(flags::ZF));
        assert_eq!(result.state.rax(), 0x1111);
        assert_eq!(result.state.registers[2], 0x2222);
    }

    #[test]
    fn lock_cmpxchg8b_uses_the_32_bit_accumulator_pair() {
        // EAX=1, EDX=2, EBX=3, ECX=4, EDI=0x1100; memory is 2:1, so lock cmpxchg8b stores
        // ECX:EBX = 4:3 and sets ZF. Reload EAX/EDX from memory.
        let code = [
            0xb8, 1, 0, 0, 0, // mov eax, 1
            0xba, 2, 0, 0, 0, // mov edx, 2
            0xbb, 3, 0, 0, 0, // mov ebx, 3
            0xb9, 4, 0, 0, 0, // mov ecx, 4
            0xbf, 0x00, 0x11, 0, 0, // mov edi, 0x1100
            0xf0, 0x0f, 0xc7, 0x07, // lock cmpxchg8b [rdi]
            0x8b, 0x07, // mov eax, [rdi]
            0x8b, 0x57, 0x04, // mov edx, [rdi+4]
            0xf4,
        ];
        let result = run(&code, &[(0x1100, 0x0000_0002_0000_0001)]);
        assert!(result.state.flag(flags::ZF));
        assert_eq!(result.state.rax() as u32, 3);
        assert_eq!(result.state.registers[2] as u32, 4);
    }

    #[test]
    fn a_word_cmpxchg_reads_the_word_accumulator_and_writes_on_equality() {
        // mov rax, 1; mov rcx, 2; mov rdx, 0x1100; lock cmpxchg [rdx], cx;
        // mov ax, [rdx]; hlt
        let mut code = vec![
            0xb8, 1, 0, 0, 0, 0xb9, 2, 0, 0, 0, 0xba, 0, 0x11, 0, 0, 0x66, 0xf0, 0x0f, 0xb1, 0x0a,
            0x8b, 0x02, 0xf4,
        ];
        let result = run(&code, &[(0x1100, 1)]);
        assert_eq!(result.state.rax(), 2);
        assert!(result.state.flag(flags::ZF));

        code[2] = 3;
        let result = run(&code, &[(0x1100, 1)]);
        assert_eq!(result.state.rax(), 1);
        assert!(!result.state.flag(flags::ZF));
    }

    #[test]
    fn pause_is_a_no_op_and_does_not_snapshot_the_prefix_as_an_instruction() {
        // pause; mov eax, 1; hlt
        let result = run(&[0xf3, 0x90, 0xb8, 1, 0, 0, 0, 0xf4], &[]);
        assert_eq!(result.state.rax(), 1);
        assert_eq!(result.instructions, 3);
    }

    #[test]
    fn vex_mxcsr_load_and_store_round_trip_the_guest_state() {
        // mov rdi, 0x1100; vldmxcsr [rdi]; vstmxcsr [rdi]; hlt
        let code = [
            0x48, 0xbf, 0, 0x11, 0, 0, 0, 0, 0, 0, 0xc5, 0xf8, 0xae, 0x17, 0xc5, 0xf8, 0xae, 0x1f,
            0xf4,
        ];
        let result = run(&code, &[(0x1100, 0x7f80)]);
        assert_eq!(result.state.mxcsr, 0x7f80);
    }

    #[test]
    fn vex_byte_shifts_operate_on_complete_128_bit_lanes() {
        // mov rdi, 0x1100; vmovdqu (%rdi), %xmm0; vpsrldq $8, %xmm0, %xmm0;
        // vmovd %xmm0, %eax; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc5, 0xfa, 0x6f, 0x07,
            0xc5, 0xf9, 0x73, 0xd8, 0x08, 0xc5, 0xf9, 0x7e, 0xc0, 0xf4,
        ];
        let data = [
            (0x1100, 0x0706_0504_0302_0100),
            (0x1108, 0x0f0e_0d0c_0b0a_0908),
        ];
        assert_eq!(run(&code, &data).state.rax() & 0xffff_ffff, 0x0b0a_0908);

        // mov rdi, 0x1100; vmovdqu (%rdi), %xmm0; vpslldq $4, %xmm0, %xmm0;
        // vpsrldq $4, %xmm0, %xmm0; vmovd %xmm0, %eax; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc5, 0xfa, 0x6f, 0x07,
            0xc5, 0xf9, 0x73, 0xf8, 0x04, 0xc5, 0xf9, 0x73, 0xd8, 0x04, 0xc5, 0xf9, 0x7e, 0xc0,
            0xf4,
        ];
        assert_eq!(run(&code, &data).state.rax() & 0xffff_ffff, 0x0302_0100);
    }

    #[test]
    fn andn_accepts_the_64_bit_form() {
        // mov rcx, 0x00000000ffffffff; mov rdx, 0x123456789abcdef0;
        // andn rax, rcx, rdx; hlt
        let code = [
            0x48, 0xb9, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x48, 0xba, 0xf0, 0xde,
            0xbc, 0x9a, 0x78, 0x56, 0x34, 0x12, 0xc4, 0xe2, 0xf0, 0xf2, 0xc2, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0x1234_5678_0000_0000);
    }

    #[test]
    fn movbe_swaps_bytes_on_memory_load_and_store() {
        // mov rsi, 0x1122334455667788; mov rdi, 0x1100; movbe [rdi], rsi;
        // movbe rax, [rdi]; hlt
        let code = [
            0x48, 0xbe, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x48, 0xbf, 0x00, 0x11,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x48, 0x0f, 0x38, 0xf1, 0x37, 0x48, 0x0f, 0x38,
            0xf0, 0x07, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 0x1122_3344_5566_7788);

        // The register/register spelling is not a valid MOVBE form.
        let error = try_run(&[0x0f, 0x38, 0xf0, 0xc0, 0xf4], &[]).unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0xf0, .. }));
    }

    #[test]
    fn legacy_fences_execute_without_touching_registers() {
        // lfence; mfence; sfence; mov eax, 7; hlt
        let code = [
            0x0f, 0xae, 0xe8, 0x0f, 0xae, 0xf0, 0x0f, 0xae, 0xf8, 0xb8, 7, 0, 0, 0, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 7);
        assert_eq!(result.instructions, 5);

        // 0f ae c0 is not a fence encoding (/0 with a register operand).
        let error = try_run(&[0x0f, 0xae, 0xc0, 0xf4], &[]).unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0xae, .. }));
    }

    #[test]
    fn vbroadcasti128_duplicates_one_128_bit_value_into_both_lanes() {
        // mov rdi, 0x1100; vbroadcasti128 (%rdi), %ymm0; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc4, 0xe2, 0x7d, 0x5a,
            0x07, 0xf4,
        ];
        let data = [
            (0x1100, 0x0706_0504_0302_0100),
            (0x1108, 0x0f0e_0d0c_0b0a_0908),
        ];
        let expected =
            ((0x0f0e_0d0c_0b0a_0908_u64 as u128) << 64) | (0x0706_0504_0302_0100_u64 as u128);
        let result = run(&code, &data);
        assert_eq!(result.state.xmm[0], expected);
        assert_eq!(result.state.ymm_high[0], expected);
    }

    #[test]
    fn vex_dword_shift_immediate_handles_256_bit_lanes() {
        // mov rdi, 0x1100; vmovdqu (%rdi), %ymm0; vpsrld $2, %ymm0, %ymm0;
        // vmovd %xmm0, %eax; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc5, 0xfe, 0x6f, 0x07,
            0xc5, 0xfd, 0x73, 0xd0, 0x02, 0xc5, 0xf9, 0x7e, 0xc0, 0xf4,
        ];
        let data = [
            (0x1100, 0x0000_0003_0000_0007),
            (0x1108, 0x0000_001f_0000_000f),
            (0x1110, 0x0000_003f_0000_002f),
            (0x1118, 0x0000_007f_0000_005f),
        ];
        assert_eq!(run(&code, &data).state.rax() & 0xffff_ffff, 1);
    }

    #[test]
    fn the_key_schedule_magic_sequence_decodes_to_the_expected_word() {
        // The guest's key-schedule validator expands four magic bytes to dwords, shifts each
        // lane by [0, 8, 16, 24], and horizontally ORs the halves. A byte-shift emulation
        // error here rejects every RPF key schedule before its contents are examined.
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov rdi, 0x1100
            0x48, 0xbe, 0x10, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov rsi, 0x1110
            0xc4, 0xe2, 0x79, 0x31, 0x0f, // vpmovzxbd (%rdi), %xmm1
            0xc4, 0xe2, 0x71, 0x47, 0x16, // vpsllvd (%rsi), %xmm1, %xmm2
            0xc5, 0xf9, 0x73, 0xda, 0x08, // vpsrldq $8, %xmm2, %xmm0
            0xc5, 0xe9, 0xeb, 0xc8, // vpor %xmm0, %xmm2, %xmm1
            0xc5, 0xf9, 0x73, 0xd9, 0x04, // vpsrldq $4, %xmm1, %xmm0
            0xc5, 0xf1, 0xeb, 0xc0, // vpor %xmm0, %xmm1, %xmm0
            0xc5, 0xf9, 0x7e, 0xc0, // vmovd %xmm0, %eax
            0xf4, // hlt
        ];
        let data = [
            (0x1100, 0x0000_0000_4e3b_9b8e),
            (0x1110, 0x0000_0008_0000_0000),
            (0x1118, 0x0000_0018_0000_0010),
        ];
        assert_eq!(run(&code, &data).state.rax() & 0xffff_ffff, 0x4e3b_9b8e);
    }

    #[test]
    fn bit_tests_read_and_modify_registers_and_set_carry() {
        // mov rax, 8; bt rax, 3; setc cl; movzx eax, cl; hlt
        let code = [
            0x48, 0xb8, 8, 0, 0, 0, 0, 0, 0, 0, 0x48, 0x0f, 0xba, 0xe0, 3, 0x0f, 0x92, 0xc1, 0x0f,
            0xb6, 0xc1, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 1);
        // bts rax, 4
        assert_eq!(
            run(&[0x48, 0x0f, 0xba, 0xe8, 4, 0xf4], &[]).state.rax(),
            0x10
        );
        // btr rax, 0 after setting it
        assert_eq!(
            run(
                &[0x48, 0xb8, 1, 0, 0, 0, 0, 0, 0, 0, 0x48, 0x0f, 0xba, 0xf0, 0, 0xf4],
                &[]
            )
            .state
            .rax(),
            0
        );
        // btc rax, 1
        assert_eq!(
            run(
                &[0x48, 0xb8, 2, 0, 0, 0, 0, 0, 0, 0, 0x48, 0x0f, 0xba, 0xf8, 1, 0xf4],
                &[]
            )
            .state
            .rax(),
            0
        );
    }

    #[test]
    fn bit_tests_address_beyond_one_memory_word() {
        // mov rax, 0x1100; bt qword ptr [rax], 70; setc cl; movzx eax, cl; hlt
        let code = [
            0x48, 0xb8, 0, 0x11, 0, 0, 0, 0, 0, 0, 0x48, 0x0f, 0xba, 0x20, 70, 0x0f, 0x92, 0xc1,
            0x0f, 0xb6, 0xc1, 0xf4,
        ];
        assert_eq!(run(&code, &[(0x1100, 0), (0x1108, 0x40)]).state.rax(), 1);
    }

    #[test]
    fn sets_a_byte_from_a_condition_code() {
        // mov eax, 5; cmp eax, 5; sete cl; movzx eax, cl; hlt
        let code = [
            0xb8, 5, 0, 0, 0, 0x83, 0xf8, 5, 0x0f, 0x94, 0xc1, 0x0f, 0xb6, 0xc1, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 1);
    }

    #[test]
    fn compares_a_rip_relative_dword_with_a_sign_extended_immediate() {
        // cmp dword ptr [rip+0xf9], -1; jne +6; mov eax, 1; hlt; mov eax, 2; hlt
        let code = [
            0x83, 0x3d, 0xf9, 0x00, 0x00, 0x00, 0xff, 0x75, 0x06, 0xb8, 1, 0, 0, 0, 0xf4, 0xb8, 2,
            0, 0, 0, 0xf4,
        ];
        let result = run(&code, &[(0x1100, 0xffff_ffff)]);
        assert_eq!(result.state.rax(), 1);
        assert!(result.state.flag(flags::ZF));

        let result = run(&code, &[(0x1100, 0)]);
        assert_eq!(result.state.rax(), 2);
        assert!(!result.state.flag(flags::ZF));
    }

    #[test]
    fn compares_a_rip_relative_dword_and_sets_zf() {
        // cmp dword ptr [rip+0xf9], -1; sete al; movzx eax, al; hlt
        let code = [
            0x83, 0x3d, 0xf9, 0x00, 0x00, 0x00, 0xff, 0x0f, 0x94, 0xc0, 0x0f, 0xb6, 0xc0, 0xf4,
        ];
        let result = run(&code, &[(0x1100, 0xffff_ffff)]);
        assert_eq!(result.state.rax(), 1);
        assert!(result.state.flag(flags::ZF));
    }

    #[test]
    fn conditionally_moves_a_register() {
        // mov eax, 7; xor ecx, ecx; cmp ecx, ecx; cmove eax, ecx; hlt
        let code = [
            0xb8, 7, 0, 0, 0, 0x31, 0xc9, 0x39, 0xc9, 0x0f, 0x44, 0xc1, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0);
        // The opposite condition leaves the destination alone.
        let code = [
            0xb8, 7, 0, 0, 0, 0x31, 0xc9, 0x39, 0xc9, 0x0f, 0x45, 0xc1, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 7);
    }

    #[test]
    fn movsxd_sign_extends_a_32_bit_source() {
        // mov rcx, 0xfa6cce53; movsxd rax, ecx; hlt
        let code = [
            0x48, 0xb9, 0x53, 0xce, 0x6c, 0xfa, 0, 0, 0, 0, 0x48, 0x63, 0xc1, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0xffff_ffff_fa6c_ce53);

        // mov ecx, 0x1234; movsxd rax, ecx; hlt
        let code = [0xb9, 0x34, 0x12, 0, 0, 0x48, 0x63, 0xc1, 0xf4];
        assert_eq!(run(&code, &[]).state.rax(), 0x1234);
    }

    #[test]
    fn a_negative_jump_table_offset_lands_before_the_table() {
        // mov r14, 0x14667c270; mov ecx, 0xfa6cce53; movsxd rax, ecx;
        // add rax, r14; hlt. This is the dispatch in the title's initializer.
        let code = [
            0x49, 0xbe, 0x70, 0xc2, 0x67, 0x46, 0x01, 0, 0, 0, 0xb9, 0x53, 0xce, 0x6c, 0xfa, 0x48,
            0x63, 0xc1, 0x4c, 0x01, 0xf0, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0x140d490c3);
    }

    #[test]
    fn vex_masked_store_fills_only_the_slots_below_the_count() {
        // The title's job-table initializer (0x14247b033..0x14247b0d5) builds a mask for
        // `count` dwords, stores them with vpmaskmovd, and later writes a -1 sentinel at
        // `count - 1`. With count 4, only slots 0, 1 and 2 may be written.
        let code = [
            0x48, 0xbf, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x48, 0xbe, 0xf8, 0xff,
            0xff, 0xff, 0x01, 0x00, 0x00, 0x00, 0x48, 0xb8, 0x40, 0x11, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x48, 0x8d, 0x57, 0xfe, 0xc4, 0xe2, 0x7d, 0x59, 0x15, 0xd5, 0x00, 0x00,
            0x00, 0xc4, 0xe2, 0x7d, 0x22, 0x0d, 0xdc, 0x00, 0x00, 0x00, 0xc4, 0xe2, 0x7d, 0x59,
            0x2d, 0xe3, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x4f, 0x06, 0xc5, 0xdd, 0x76, 0xe4, 0xc4,
            0xe1, 0xf9, 0x6e, 0xc2, 0x48, 0x21, 0xf1, 0x31, 0xd2, 0xc4, 0xe2, 0x7d, 0x59, 0xd8,
            0xc4, 0xe2, 0x7d, 0x22, 0x05, 0xb7, 0x00, 0x00, 0x00, 0xc5, 0xe5, 0xef, 0xda, 0xc5,
            0xf5, 0xef, 0xf2, 0xc5, 0xfd, 0xef, 0xfa, 0xc4, 0x63, 0x75, 0x38, 0xc0, 0x01, 0xc4,
            0xe2, 0x4d, 0x37, 0xf3, 0xc4, 0xe2, 0x45, 0x37, 0xfb, 0xc5, 0xcd, 0x6b, 0xf7, 0xc5,
            0xcd, 0xef, 0xf4, 0xc4, 0xe3, 0x7d, 0x39, 0xf7, 0x01, 0xc5, 0xc9, 0x6b, 0xf7, 0xc4,
            0xe3, 0x75, 0x46, 0xf8, 0x31, 0xc5, 0xf5, 0xd4, 0xcd, 0xc5, 0xfd, 0xd4, 0xc5, 0xc5,
            0xf9, 0x70, 0xf6, 0xd8, 0xc4, 0xe2, 0x7d, 0x33, 0xf6, 0xc5, 0xcd, 0x72, 0xf6, 0x1f,
            0xc5, 0xbc, 0xc6, 0xff, 0x88, 0xc5, 0xc5, 0xfa, 0xfc, 0xc4, 0xe2, 0x4d, 0x8e, 0x3c,
            0x90, 0x48, 0x83, 0xc2, 0x08, 0x48, 0x39, 0xd1, 0x75, 0xa1, 0xf4,
        ];
        let fill = 0xa5a5_a5a5_a5a5_a5a5_u64;
        let mut data = vec![
            (0x1100, 0x8000_0000_0000_0000_u64),
            (0x1110, 0x0706_0504_0302_0100),
            (0x1120, 8),
        ];
        for address in (0x1140..0x1180).step_by(8) {
            data.push((address, fill));
        }
        let (_result, image) = run_image(&code, &data);
        let buffer = image.arena.read(0x1140, 0x40).expect("table buffer");
        assert_ne!(
            u32::from_le_bytes(buffer[0..4].try_into().expect("slot 0")),
            0xa5a5_a5a5
        );
        for slot in 3..16 {
            let bytes = &buffer[slot * 4..slot * 4 + 4];
            assert_eq!(
                u32::from_le_bytes(bytes.try_into().expect("slot")),
                0xa5a5_a5a5,
                "slot {slot} is outside the count"
            );
        }
    }

    #[test]
    fn vex_bmi1_blsi_uses_the_vvvv_destination_and_selects_opcode_from_reg() {
        // mov eax, -1; blsil eax, r15d; hlt
        let code = [
            0xb8, 0xff, 0xff, 0xff, 0xff, 0xc4, 0xe2, 0x00, 0xf3, 0xd8, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.registers[15] & 0xffff_ffff, 1);
        assert!(result.state.flag(flags::CF));
        assert!(!result.state.flag(flags::ZF));
    }

    #[test]
    fn lzcnt_counts_the_leading_zeros_of_the_full_operand_width() {
        // mov rdi, 0x10; lzcnt rax, rdi; hlt
        let code = [
            0x48, 0xbf, 0x10, 0, 0, 0, 0, 0, 0, 0, 0xf3, 0x48, 0x0f, 0xbd, 0xc7, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 59);
        assert!(!result.state.flag(flags::ZF));
        assert!(!result.state.flag(flags::CF));

        // Zero has 64 leading zeros and sets both CF and ZF.
        let code = [0x31, 0xff, 0xf3, 0x48, 0x0f, 0xbd, 0xc7, 0xf4];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 64);
        assert!(!result.state.flag(flags::ZF));
        assert!(result.state.flag(flags::CF));
    }

    #[test]
    fn word_moves_preserve_the_upper_half_of_the_register() {
        // mov ax, 0x1234; mov [0x1100], ax; xor eax, eax; mov ax, [0x1100]; hlt
        let code = [
            0x66, 0xb8, 0x34, 0x12, 0x66, 0x89, 0x04, 0x25, 0x00, 0x11, 0, 0, 0x31, 0xc0, 0x66,
            0x8b, 0x04, 0x25, 0x00, 0x11, 0, 0, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0x1234);
    }

    #[test]
    fn shifts_across_two_registers() {
        // mov eax, 0x12345678; mov ecx, 0x9abcdef0; shld eax, ecx, 4; hlt
        let code = [
            0xb8, 0x78, 0x56, 0x34, 0x12, 0xb9, 0xf0, 0xde, 0xbc, 0x9a, 0x0f, 0xa4, 0xc8, 0x04,
            0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0x2345_6789);

        // The same registers with shrd eax, ecx, 4.
        let mut code = code.to_vec();
        code[11] = 0xac;
        assert_eq!(run(&code, &[]).state.rax(), 0x0123_4567);
    }

    #[test]
    fn byte_swaps_a_register() {
        // mov eax, 0x11223344; bswap eax; hlt
        let code = [0xb8, 0x44, 0x33, 0x22, 0x11, 0x0f, 0xc8, 0xf4];
        assert_eq!(run(&code, &[]).state.rax(), 0x4433_2211);
    }

    #[test]
    fn executes_mov_imm64() {
        let code = [
            0x48, 0xb8, 0x34, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0x1234);
    }

    #[test]
    fn calls_a_bound_host_import_and_returns() {
        // mov rsp, 0x11f0; call qword ptr [rip+0xf0]; hlt
        let mut code = vec![0x48, 0xbc];
        code.extend_from_slice(&0x11f0_u64.to_le_bytes());
        code.extend_from_slice(&[0xff, 0x15, 0xf0, 0x00, 0x00, 0x00, 0xf4]);
        let token = 0xe1fa_0000_0000_0001;
        let mut image = arcane_loader::load(&synthetic(&code, &[(0x200, token)])).expect("load");
        let mut interpreter = Interpreter::new().with_stack_top(0x11f0);
        interpreter.register_host(token, Box::new(SetResult(42)));
        let result = interpreter.run(&mut image).expect("run");
        assert_eq!(result.state.rax(), 42);
        assert_eq!(result.state.rip, 0x1010);
        assert_eq!(interpreter.last_state().expect("snapshot").rip, 0x1010);
    }

    #[test]
    fn last_state_is_captured_at_the_instruction_limit() {
        let code = [0x90, 0x90, 0x90, 0xf4];
        let mut image = arcane_loader::load(&synthetic(&code, &[])).expect("load");
        let mut interpreter = Interpreter::new().with_instruction_limit(2);
        assert_eq!(
            interpreter.run(&mut image).unwrap_err(),
            CpuError::InstructionLimit(2)
        );
        let state = interpreter.last_state().expect("state at the limit");
        assert_eq!(state.rip, 0x1002, "the next unexecuted instruction");
        assert_eq!(interpreter.last_instructions(), 2);
    }

    #[test]
    fn resumed_execution_continues_from_the_instruction_limit() {
        let code = [0x90, 0x90, 0x90, 0xf4];
        let mut image = arcane_loader::load(&synthetic(&code, &[])).expect("load");
        let mut interpreter = Interpreter::new().with_instruction_limit(2);
        assert_eq!(
            interpreter
                .execute(&mut ImageMemory(&mut image), 0x1000)
                .unwrap_err(),
            CpuError::InstructionLimit(2)
        );
        let state = interpreter
            .last_state()
            .cloned()
            .expect("state at the limit");
        assert_eq!(state.rip, 0x1002, "the next unexecuted instruction");
        let run = interpreter
            .execute_state(&mut ImageMemory(&mut image), state)
            .expect("resume completes the remaining instructions");
        assert_eq!(
            run.instructions, 2,
            "the revived slice runs the NOP and HLT"
        );
        assert_eq!(
            run.state.rip, 0x1003,
            "HLT stop keeps the instruction address"
        );
    }

    #[test]
    fn last_state_is_captured_after_a_host_failure() {
        // mov rsp, 0x11f0; call qword ptr [rip+0xf0]
        let mut code = vec![0x48, 0xbc];
        code.extend_from_slice(&0x11f0_u64.to_le_bytes());
        code.extend_from_slice(&[0xff, 0x15, 0xf0, 0x00, 0x00, 0x00, 0xf4]);
        let token = 0xe1fa_0000_0000_0002;
        let mut image = arcane_loader::load(&synthetic(&code, &[(0x200, token)])).expect("load");
        let mut interpreter = Interpreter::new().with_stack_top(0x11f0);
        interpreter.register_host(token, Box::new(FailHost));
        let error = interpreter.run(&mut image).unwrap_err();
        assert!(matches!(error, CpuError::Host(message) if message == "provider refused"));
        let state = interpreter.last_state().expect("state at the host failure");
        assert_eq!(state.rip, 0x1010, "the call's return address");
        assert_eq!(state.rsp(), 0x11f0, "the return address was popped");
    }

    #[test]
    fn host_token_range_expands_for_each_registered_token() {
        let first: u64 = 0xe1fa_0000_0000_0010;
        let second: u64 = 0xe1fa_0000_0000_0020;
        let mut code = vec![0x48, 0xbc];
        code.extend_from_slice(&0x11f0_u64.to_le_bytes());
        for token in [first, second] {
            code.extend_from_slice(&[0x48, 0xb8]);
            code.extend_from_slice(&token.to_le_bytes());
            code.extend_from_slice(&[0xff, 0xd0]);
        }
        code.push(0xf4);
        let mut image = arcane_loader::load(&synthetic(&code, &[])).expect("load");
        let mut interpreter = Interpreter::new().with_stack_top(0x11f0);
        interpreter.register_host(first, Box::new(SetResult(42)));
        interpreter.register_host(second, Box::new(SetResult(99)));
        let result = interpreter.run(&mut image).expect("run");
        assert_eq!(result.state.rax(), 99, "both token addresses dispatch");
    }

    #[test]
    fn computes_arithmetic_and_flags() {
        // mov eax, 5; add eax, 7; cmp eax, 12; hlt
        let code = [0xb8, 5, 0, 0, 0, 0x83, 0xc0, 7, 0x83, 0xf8, 12, 0xf4];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 12);
        assert!(result.state.flag(flags::ZF), "cmp equal must set ZF");
        assert!(!result.state.flag(flags::CF));
    }

    #[test]
    fn inc_and_dec_preserve_carry_and_set_the_other_arithmetic_flags() {
        let mut state = GuestState::at(0);
        state.rflags = flags::RESERVED | flags::CF;

        assert_eq!(inc_dec(0x7fff_ffff, 4, &mut state, true), 0x8000_0000);
        assert!(state.flag(flags::CF), "INC must leave CF untouched");
        assert!(state.flag(flags::OF), "INC 0x7fffffff overflows");
        assert!(state.flag(flags::SF));
        assert!(!state.flag(flags::ZF));
        assert!(state.flag(flags::PF), "the low byte is zero");

        assert_eq!(inc_dec(1, 4, &mut state, false), 0);
        assert!(state.flag(flags::CF));
        assert!(!state.flag(flags::OF));
        assert!(!state.flag(flags::SF));
        assert!(state.flag(flags::ZF));
        assert!(state.flag(flags::PF));
    }

    #[test]
    fn inc_dec_handles_byte_and_qword_widths() {
        let mut state = GuestState::at(0);
        assert_eq!(inc_dec(0x7f, 1, &mut state, true), 0x80);
        assert!(state.flag(flags::OF));
        assert!(state.flag(flags::SF));
        assert!(!state.flag(flags::ZF));

        assert_eq!(inc_dec(0x80, 1, &mut state, false), 0x7f);
        assert!(state.flag(flags::OF));
        assert!(!state.flag(flags::SF));

        let mut state = GuestState::at(0);
        assert_eq!(inc_dec(u64::MAX, 8, &mut state, true), 0);
        assert!(state.flag(flags::ZF));
        assert!(state.flag(flags::PF));
        assert!(!state.flag(flags::OF));
    }

    #[test]
    fn unprefixed_inc_dec_register_fast_path_zero_extends_32_bit_writes() {
        // mov eax, 0xffffffff; inc eax; dec eax; hlt
        let code = [0xb8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xc0, 0xff, 0xc8, 0xf4];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 0xffff_ffff);
        assert!(result.state.flag(flags::SF));
        assert!(result.state.flag(flags::PF));
        assert!(!result.state.flag(flags::ZF));
    }

    #[test]
    fn unprefixed_dec_and_jnz_fast_path_runs_a_counted_loop() {
        // mov ecx, 3; loop: dec ecx; jnz loop; hlt
        let code = [0xb9, 3, 0, 0, 0, 0xff, 0xc9, 0x75, 0xfc, 0xf4];
        let result = run(&code, &[]);
        assert_eq!(result.state.registers[GuestState::RCX], 0);
        assert_eq!(result.instructions, 8);
    }

    #[test]
    fn rex_inc_keeps_64_bit_width() {
        // mov rax, 0x7fffffffffffffff; inc rax; hlt
        let mut code = vec![0x48, 0xb8];
        code.extend_from_slice(&0x7fff_ffff_ffff_ffff_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xff, 0xc0, 0xf4]);
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 0x8000_0000_0000_0000);
        assert!(result.state.flag(flags::OF));
    }

    #[test]
    fn unprefixed_byte_inc_dec_fast_path_updates_al() {
        // mov eax, 0x1200; inc al; hlt
        let code = [0xb8, 0x00, 0x12, 0, 0, 0xfe, 0xc0, 0xf4];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 0x1201);

        // mov eax, 0x1200; dec al; hlt
        let code = [0xb8, 0x00, 0x12, 0, 0, 0xfe, 0xc8, 0xf4];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 0x12ff);
    }

    #[test]
    fn segment_prefixed_short_jcc_falls_back_to_the_generic_decoder() {
        // mov eax, 3; cmp eax, 3; cs jne +1; hlt; int3
        // ZF is set, so the prefixed JNZ must fall through to hlt. The fast path must not
        // consume the 0x2e prefix; the generic decoder accepts the ignored CS override.
        let code = [
            0xb8, 3, 0, 0, 0, 0x83, 0xf8, 3, 0x2e, 0x75, 0x01, 0xf4, 0xcc,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 3);
    }

    #[test]
    fn operand_size_prefix_does_not_enter_the_fast_path() {
        // mov ecx, 0xffff; inc cx; hlt
        let code = [0xb9, 0xff, 0xff, 0, 0, 0x66, 0xff, 0xc1, 0xf4];
        let result = run(&code, &[]);
        assert_eq!(result.state.registers[GuestState::RCX], 0);
        assert!(result.state.flag(flags::ZF));
    }

    #[test]
    fn memory_inc_and_dec_update_memory_and_flags() {
        // mov dword [0x1100], 1; dec dword [0x1100]; mov eax, [0x1100]; hlt
        let code = [
            0xc7, 0x04, 0x25, 0x00, 0x11, 0, 0, 1, 0, 0, 0, 0xff, 0x0c, 0x25, 0x00, 0x11, 0, 0,
            0x8b, 0x04, 0x25, 0x00, 0x11, 0, 0, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 0);
        assert!(result.state.flag(flags::ZF));
    }

    #[test]
    fn fast_path_handles_rex_moves_lea_alu_and_shifts() {
        // mov rbx, 0x100000001; mov rax, rbx; lea rcx, [rbx+8]; add rax, rcx; shl rax, 2; hlt
        let mut code = vec![0x48, 0xbb];
        code.extend_from_slice(&0x1_0000_0001_u64.to_le_bytes());
        code.extend_from_slice(&[
            0x48, 0x89, 0xd8, 0x48, 0x8d, 0x4b, 0x08, 0x48, 0x01, 0xc8, 0x48, 0xc1, 0xe0, 0x02,
            0xf4,
        ]);
        let result = run(&code, &[]);
        assert_eq!(result.state.registers[GuestState::RCX], 0x1_0000_0009);
        assert_eq!(result.state.rax(), 0x8_0000_0028);
    }

    #[test]
    fn fast_path_handles_rip_relative_immediate_alu() {
        // add dword [rip+0x116], 5 (target 0x1120); mov eax, [0x1120]; hlt
        let code = [
            0x81, 0x05, 0x16, 0x01, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x8b, 0x04, 0x25, 0x20,
            0x11, 0x00, 0x00, 0xf4,
        ];
        let result = run(&code, &[(0x1120, 10)]);
        assert_eq!(result.state.rax(), 15);
    }

    #[test]
    fn fast_path_handles_memory_push_jmp_and_call() {
        // mov esp, 0x11f0; push qword [0x1120]; pop rax; hlt
        let code = [
            0xbc, 0xf0, 0x11, 0, 0, 0xff, 0x34, 0x25, 0x20, 0x11, 0, 0, 0x58, 0xf4,
        ];
        let result = run(&code, &[(0x1120, 0x1122_3344_5566_7788)]);
        assert_eq!(result.state.rax(), 0x1122_3344_5566_7788);
        assert_eq!(result.state.registers[GuestState::RSP], 0x11f0);

        // jmp qword [0x1120] to a routine at 0x1130: mov eax, 42; hlt
        let mut code = vec![0xff, 0x24, 0x25, 0x20, 0x11, 0, 0];
        code.resize(0x130, 0xcc);
        code.extend_from_slice(&[0xb8, 42, 0, 0, 0, 0xf4]);
        let result = run(&code, &[(0x1120, 0x1130)]);
        assert_eq!(result.state.rax(), 42);

        // mov esp, 0x11f0; call qword [0x1120]; hlt; then the routine at 0x1130
        let mut code = vec![
            0xbc, 0xf0, 0x11, 0, 0, 0xff, 0x14, 0x25, 0x20, 0x11, 0, 0, 0xcc,
        ];
        code.resize(0x130, 0xcc);
        code.extend_from_slice(&[0xb8, 42, 0, 0, 0, 0xf4]);
        let result = run(&code, &[(0x1120, 0x1130)]);
        assert_eq!(result.state.rax(), 42);
        assert_eq!(result.state.registers[GuestState::RSP], 0x11e8);
    }

    #[test]
    fn fast_path_handles_movzx_movsx_imul_and_cmov() {
        let code = [
            0xb8, 0x80, 0xff, 0xff, 0xff, // mov eax, 0xffffff80
            0x0f, 0xb6, 0xc8, // movzx ecx, al
            0x0f, 0xbe, 0xd0, // movsx edx, al
            0xb8, 3, 0, 0, 0, // mov eax, 3
            0xbb, 4, 0, 0, 0, // mov ebx, 4
            0x0f, 0xaf, 0xc3, // imul eax, ebx
            0x31, 0xc0, // xor eax, eax (sets ZF)
            0xbb, 7, 0, 0, 0, // mov ebx, 7
            0x0f, 0x44, 0xc3, // cmove eax, ebx
            0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.registers[GuestState::RCX], 0x80);
        assert_eq!(result.state.registers[GuestState::RDX], 0xffff_ff80);
        assert_eq!(result.state.rax(), 7);
    }

    #[test]
    fn invalid_fe_group_reads_a_faulting_operand_before_unsupported() {
        // fe /2 with an absolute unmapped operand: the generic decoder reads first and reports
        // Memory; the fast path must keep the same error precedence.
        let code = [0xfe, 0x14, 0x25, 0x00, 0x00, 0x00, 0x70, 0xf4];
        let error = try_run(&code, &[]).expect_err("faulting operand must fail");
        assert!(
            matches!(error, CpuError::Memory { .. }),
            "expected Memory, got {error:?}"
        );
    }

    #[test]
    fn unsupported_two_byte_opcode_falls_through_without_consuming_the_second_byte() {
        let mut image = arcane_loader::load(&synthetic(&[0x0f, 0x0b], &[])).expect("load");
        let entry = image.entry;
        let error = Interpreter::new()
            .run(&mut image)
            .expect_err("ud2 is unsupported");
        match error {
            CpuError::Unsupported { rip, opcode } => {
                assert_eq!(rip, entry);
                assert_eq!(opcode, 0x0b);
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn epoch_backed_window_is_reused_across_instructions() {
        let mut memory = EpochMemory::from_code(&[0x90, 0x90, 0xf4]);
        let run = Interpreter::new()
            .execute(&mut memory, 0)
            .expect("run nop, nop, hlt");
        assert_eq!(run.instructions, 3);
        assert_eq!(
            memory.fetch_calls.get(),
            1,
            "all three instructions must share one fetched window"
        );
    }

    #[test]
    fn epoch_bump_invalidates_the_window_before_the_next_instruction() {
        // mov byte [rip+0], 0xcc writes over the nop after the store.
        let mut memory = EpochMemory::from_code(&[0xc6, 0x05, 0, 0, 0, 0, 0xcc, 0x90, 0xf4]);
        let error = Interpreter::new()
            .execute(&mut memory, 0)
            .expect_err("the modified instruction must trap");
        match error {
            CpuError::Breakpoint { rip, .. } => assert_eq!(rip, 7),
            other => panic!("expected Breakpoint, got {other:?}"),
        }
        assert!(memory.fetch_calls.get() >= 2);
    }

    #[test]
    fn condition_covers_all_sixteen_encodings() {
        let mut state = GuestState::at(0);
        state.rflags = flags::RESERVED | flags::CF | flags::ZF | flags::SF;
        let expected = [
            false, true, true, false, true, false, true, false, true, false, false, true, true,
            false, true, false,
        ];
        for (code, expected) in expected.into_iter().enumerate() {
            assert_eq!(
                condition(code as u8, &state),
                expected,
                "condition {code:#x}"
            );
        }
    }

    #[test]
    fn branches_on_comparison() {
        // mov eax, 3; cmp eax, 3; jne +5; mov eax, 1; hlt
        // The values are equal, so `jne` falls through into `mov eax, 1`.
        let code = [
            0xb8, 3, 0, 0, 0, 0x83, 0xf8, 3, 0x75, 0x05, 0xb8, 1, 0, 0, 0, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 1);

        // The same shape with `je` skips the overwrite and halts with the compared value.
        let code = [
            0xb8, 3, 0, 0, 0, 0x83, 0xf8, 3, 0x74, 0x05, 0xb8, 1, 0, 0, 0, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 3);
    }

    #[test]
    fn runs_a_counted_loop_over_memory() {
        // xor ecx, ecx; mov dword [0x1200], 0; loop: add dword [0x1200], 2; inc ecx;
        // cmp ecx, 3; jne loop; mov eax, [0x1200]; hlt
        let code = [
            0x31, 0xc9, // xor ecx, ecx
            0xc7, 0x04, 0x25, 0x00, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, // mov dword [0x1200], 0
            0x83, 0x04, 0x25, 0x00, 0x12, 0x00, 0x00, 0x02, // add dword [0x1200], 2
            0xff, 0xc1, // inc ecx
            0x83, 0xf9, 0x03, // cmp ecx, 3
            0x75, 0xf1, // jne back to the add
            0x8b, 0x04, 0x25, 0x00, 0x12, 0x00, 0x00, // mov eax, [0x1200]
            0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 6);
    }

    #[test]
    fn calls_and_returns_through_the_guest_stack() {
        // mov rsp, 0x11f0; call +6; hlt; (callee) mov eax, 9; ret
        let mut code = vec![0x48, 0xbc];
        code.extend_from_slice(&0x11f0_u64.to_le_bytes());
        code.extend_from_slice(&[0xe8, 0x01, 0x00, 0x00, 0x00, 0xf4]); // call 0x1011
        code.extend_from_slice(&[0xb8, 9, 0, 0, 0, 0xc3]); // mov eax, 9; ret
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 9);
        // Ret returns to the hlt at 0x100f.
        assert_eq!(result.state.rip, 0x100f);
    }

    #[test]
    fn lea_computes_a_rip_relative_address_without_loading_it() {
        // lea rax, [rip+0x1f9]; hlt  -- the displacement targets 0x1200.
        let mut code = vec![0x48, 0x8d, 0x05, 0, 0, 0, 0, 0xf4];
        code[3..7].copy_from_slice(&(0x1200_i32 - 0x1007).to_le_bytes());
        assert_eq!(run(&code, &[]).state.rax(), 0x1200);
    }

    #[test]
    fn rejects_unknown_instructions() {
        // 0xD6 (SALC) is not encodable in 64-bit mode; 0xCC is a defined breakpoint and is
        // covered by `int3_reports_a_guest_breakpoint_with_the_register_state`.
        let mut image =
            arcane_loader::load(&synthetic(&[0xb8, 7, 0, 0, 0, 0xd6], &[])).expect("load");
        let mut interpreter = Interpreter::new();
        let error = interpreter.run(&mut image).unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0xd6, .. }));
        let diagnostic = interpreter
            .last_unsupported()
            .expect("unsupported context must be retained");
        assert_eq!(diagnostic.rip, 0x1005);
        assert_eq!(diagnostic.opcode, 0xd6);
        assert_eq!(diagnostic.bytes.first(), Some(&0xd6));
        assert_eq!(diagnostic.instructions, 1);
        assert_eq!(diagnostic.state.rip, 0x1005);
        assert_eq!(diagnostic.state.rax(), 7);
    }

    #[test]
    fn int3_reports_a_guest_breakpoint_with_the_register_state() {
        // mov eax, 7; int3; hlt  -- the breakpoint stops before the hlt with RIP unchanged.
        let code = [0xb8, 7, 0, 0, 0, 0xcc, 0xf4];
        let error = try_run(&code, &[]).expect_err("breakpoint");
        match error {
            CpuError::Breakpoint { rip, registers, .. } => {
                assert_eq!(rip, 0x1005);
                assert_eq!(registers.rip, 0x1005, "RIP must not advance past int3");
                assert_eq!(registers.rax(), 7, "the state before int3 is preserved");
            }
            other => panic!("expected a breakpoint, got {other}"),
        }
    }

    #[test]
    fn a_virtual_call_returns_and_a_trap_slot_reports_a_breakpoint() {
        // mov rsp, 0x11f0; mov rcx, 0x1120; mov rax, [rcx]; call [rax+0x30]; hlt
        // The object at 0x1120 points at vtable 0x1140; slot +0x30 (0x1170) selects the method.
        let mut code = vec![
            0x48, 0xbc, 0xf0, 0x11, 0, 0, 0, 0, 0, 0, // mov rsp, 0x11f0
            0x48, 0xb9, 0x20, 0x11, 0, 0, 0, 0, 0, 0, // mov rcx, 0x1120
            0x48, 0x8b, 0x01, // mov rax, [rcx]  (vtable pointer)
            0xff, 0x50, 0x30, // call [rax+0x30]
            0xf4, // hlt
        ];
        code.resize(0x180, 0);
        // A normal virtual method at 0x1180: mov eax, 42; ret.
        code.extend_from_slice(&[0xb8, 42, 0, 0, 0, 0xc3]);
        let data = [(0x1120_usize, 0x1140_u64), (0x1170, 0x1180)];
        let result = run(&code, &data);
        assert_eq!(result.state.rax(), 42);
        assert_eq!(result.state.rip, 0x101a, "the call returns to the hlt");

        // The same dispatch with a trap slot: the call pushes its return address, then int3 at
        // 0x1180 stops the run with `this`, the vtable and RSP still in the register file.
        let mut trap = code.clone();
        trap[0x180..0x182].copy_from_slice(&[0xcc, 0xc3]);
        let error = try_run(&trap, &data).expect_err("trap");
        match error {
            CpuError::Breakpoint { rip, registers, .. } => {
                assert_eq!(rip, 0x1180);
                assert_eq!(registers.rip, 0x1180);
                assert_eq!(registers.registers[GuestState::RCX], 0x1120, "this");
                assert_eq!(registers.rax(), 0x1140, "vtable pointer");
                assert_eq!(
                    registers.rsp(),
                    0x11e8,
                    "the call pushed one eight-byte return address"
                );
            }
            other => panic!("expected a breakpoint, got {other}"),
        }
    }

    #[test]
    fn rejects_division_by_zero() {
        // mov eax, 4; xor ecx, ecx; div ecx; hlt
        let code = [0xb8, 4, 0, 0, 0, 0x31, 0xc9, 0xf7, 0xf1, 0xf4];
        let error = try_run(&code, &[]).unwrap_err();
        assert!(matches!(error, CpuError::DivisionByZero { .. }), "{error}");
    }

    #[test]
    fn divides_and_keeps_the_remainder() {
        // mov eax, 17; xor edx, edx; mov ecx, 5; div ecx; hlt  -> eax = 3, edx = 2
        let code = [
            0xb8, 17, 0, 0, 0, 0x31, 0xd2, 0xb9, 5, 0, 0, 0, 0xf7, 0xf1, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax(), 3);
        assert_eq!(result.state.registers[GuestState::RDX], 2);
    }

    #[test]
    fn shift_and_multiply_are_exact() {
        // mov eax, 3; shl eax, 4; imul eax, eax, 2; hlt
        let code = [0xb8, 3, 0, 0, 0, 0xc1, 0xe0, 4, 0x6b, 0xc0, 2, 0xf4];
        assert_eq!(run(&code, &[]).state.rax(), 96);
    }

    #[test]
    fn thirty_two_bit_writes_zero_extend() {
        // mov rax, -1; mov eax, 7; hlt
        let mut code = vec![0x48, 0xb8];
        code.extend_from_slice(&u64::MAX.to_le_bytes());
        code.extend_from_slice(&[0xb8, 7, 0, 0, 0, 0xf4]);
        assert_eq!(run(&code, &[]).state.rax(), 7);
    }

    #[test]
    fn sse_loads_adds_and_stores_sixteen_byte_vectors() {
        // movaps xmm0, [rip+0xf9]; addps xmm0, [rip+0x102];
        // movaps [rip+0x10b], xmm0; mov rax, [rip+0x104]; hlt
        let code = [
            0x0f, 0x28, 0x05, 0xf9, 0x00, 0x00, 0x00, 0x0f, 0x58, 0x05, 0x02, 0x01, 0x00, 0x00,
            0x0f, 0x29, 0x05, 0x0b, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x05, 0x04, 0x01, 0x00, 0x00,
            0xf4,
        ];
        let data = [
            (0x1100, pair(1.5, 2.5)),
            (0x1108, pair(3.5, 4.5)),
            (0x1110, pair(10.0, 20.0)),
            (0x1118, pair(30.0, 40.0)),
        ];
        let (run, _image) = run_image(&code, &data);
        let low = f32::from_bits(run.state.rax() as u32);
        let high = f32::from_bits((run.state.rax() >> 32) as u32);
        assert_eq!((low, high), (11.5, 22.5));
    }

    #[test]
    fn pxor_zeroes_a_vector_and_movdqa_round_trips_it() {
        // movdqa xmm0, [rip+0xf9]; pxor xmm0, xmm0; movdqa [rip+0x10c], xmm0;
        // mov rax, [rip+0x105]; hlt
        let code = [
            0x66, 0x0f, 0x6f, 0x05, 0xf8, 0x00, 0x00, 0x00, 0x66, 0x0f, 0xef, 0xc0, 0x66, 0x0f,
            0x7f, 0x05, 0x0c, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x05, 0x05, 0x01, 0x00, 0x00, 0xf4,
        ];
        let data = [(0x1100, u64::MAX), (0x1108, u64::MAX)];
        let result = run(&code, &data);
        assert_eq!(result.state.rax(), 0);
    }

    #[test]
    fn a_misaligned_movaps_is_an_explicit_fault() {
        // movaps xmm0, [rip+0xfd] -- 0x1104 is not 16-byte aligned.
        let code = [0x0f, 0x28, 0x05, 0xfd, 0x00, 0x00, 0x00, 0xf4];
        let error = try_run(&code, &[]).unwrap_err();
        assert_eq!(
            error,
            CpuError::Misaligned {
                rip: 0x1000,
                address: 0x1104,
                needed: 16,
            }
        );
        assert!(error.to_string().contains("0x1104"), "{error}");
    }

    #[test]
    fn movdqu_accepts_unaligned_memory_but_movdqa_does_not() {
        // mov rdx, 0x1101; movdqu xmm0, [rdx]; movdqu [rdx], xmm0; hlt
        let movdqu = [
            0x48, 0xba, 0x01, 0x11, 0, 0, 0, 0, 0, 0, 0xf3, 0x0f, 0x6f, 0x02, 0xf3, 0x0f, 0x7f,
            0x02, 0xf4,
        ];
        assert!(try_run(&movdqu, &[]).is_ok());
        // The aligned movdqa form has the same address and must fault with the exact address.
        let movdqa = [
            0x48, 0xba, 0x01, 0x11, 0, 0, 0, 0, 0, 0, 0x66, 0x0f, 0x6f, 0x02, 0xf4,
        ];
        assert!(matches!(
            try_run(&movdqa, &[]),
            Err(CpuError::Misaligned { .. })
        ));
    }

    #[test]
    fn ucomiss_sets_the_unordered_comparison_flags() {
        // movaps xmm0, [rip+0xf9]; movaps xmm1, [rip+0x102];
        // ucomiss xmm0, xmm1; setb al; movzx eax, al; hlt
        let code = [
            0x0f, 0x28, 0x05, 0xf9, 0x00, 0x00, 0x00, 0x0f, 0x28, 0x0d, 0x02, 0x01, 0x00, 0x00,
            0x0f, 0x2e, 0xc1, 0x0f, 0x92, 0xc0, 0x0f, 0xb6, 0xc0, 0xf4,
        ];
        let data = [(0x1100, float_bits(1.0)), (0x1110, float_bits(2.0))];
        assert_eq!(run(&code, &data).state.rax(), 1);
        // Equal operands set ZF and clear CF: sete al -> 1, setb al -> 0.
        let data = [(0x1100, float_bits(2.0)), (0x1110, float_bits(2.0))];
        let code = [
            0x0f, 0x28, 0x05, 0xf9, 0x00, 0x00, 0x00, 0x0f, 0x28, 0x0d, 0x02, 0x01, 0x00, 0x00,
            0x0f, 0x2e, 0xc1, 0x0f, 0x94, 0xc0, 0x0f, 0xb6, 0xc0, 0xf4,
        ];
        assert_eq!(run(&code, &data).state.rax(), 1);
    }

    #[test]
    fn cpuid_reports_the_virtual_vendor_and_only_implemented_features() {
        // mov eax, 0; cpuid; hlt
        let result = run(&[0xb8, 0, 0, 0, 0, 0x0f, 0xa2, 0xf4], &[]);
        assert_eq!(result.state.rax(), 1, "maximum basic leaf");
        assert_eq!(
            result.state.registers[3] as u32,
            u32::from_le_bytes(*b"Elvo")
        );
        assert_eq!(
            result.state.registers[GuestState::RDX] as u32,
            u32::from_le_bytes(*b"raVC")
        );
        assert_eq!(
            result.state.registers[GuestState::RCX] as u32,
            u32::from_le_bytes(*b"PU\0\0")
        );

        // mov eax, 1; cpuid; hlt
        let result = run(&[0xb8, 1, 0, 0, 0, 0x0f, 0xa2, 0xf4], &[]);
        let features = result.state.registers[GuestState::RDX] as u32;
        assert_ne!(features & (1 << 4), 0, "TSC");
        assert_ne!(features & (1 << 25), 0, "SSE");
        assert_ne!(features & (1 << 26), 0, "SSE2");
        assert_eq!(features & (1 << 28), 0, "AVX is not implemented");
        assert_eq!(features & (1 << 0), 0, "x87 is not implemented");

        // mov eax, 0x80000000; cpuid; hlt
        let result = run(&[0xb8, 0, 0, 0, 0x80, 0x0f, 0xa2, 0xf4], &[]);
        assert_eq!(result.state.rax(), 0x8000_0001);
    }

    #[test]
    fn rdtsc_is_monotonic_and_returns_edx_eax() {
        // rdtsc; mov rcx, rax; rdtsc; hlt
        let code = [0x0f, 0x31, 0x48, 0x89, 0xc1, 0x0f, 0x31, 0xf4];
        let result = run(&code, &[]);
        assert!(
            result.state.rax() > result.state.registers[GuestState::RCX],
            "the second sample is later"
        );
        assert_eq!(
            result.state.registers[GuestState::RDX],
            0,
            "the counter is small"
        );
    }

    #[test]
    fn rep_movsb_copies_rcx_bytes_and_advances_both_indices() {
        // mov rsi, 0x1100; mov rdi, 0x1140; mov ecx, 4; rep movsb; hlt
        let mut code = vec![0x48, 0xbe];
        code.extend_from_slice(&0x1100_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xbf]);
        code.extend_from_slice(&0x1140_u64.to_le_bytes());
        code.extend_from_slice(&[0xb9, 4, 0, 0, 0, 0xf3, 0xa4, 0xf4]);
        let (result, image) = run_image(&code, &[(0x1100, 0x4443_4241)]);
        assert_eq!(image.arena.read(0x1140, 4).expect("copy"), b"ABCD");
        assert_eq!(result.state.registers[GuestState::RSI], 0x1104);
        assert_eq!(result.state.registers[GuestState::RDI], 0x1144);
        assert_eq!(result.state.registers[GuestState::RCX], 0);
    }

    #[test]
    fn std_makes_stosb_walk_backwards_and_cld_restores_it() {
        // mov rdi, 0x1143; mov al, 0x5a; mov ecx, 3; std; rep stosb; cld; hlt
        let mut code = vec![0x48, 0xbf];
        code.extend_from_slice(&0x1143_u64.to_le_bytes());
        code.extend_from_slice(&[0xb0, 0x5a, 0xb9, 3, 0, 0, 0, 0xfd, 0xf3, 0xaa, 0xfc, 0xf4]);
        let (result, image) = run_image(&code, &[]);
        assert_eq!(image.arena.read(0x1141, 3).expect("stos"), &[0x5a; 3]);
        assert_eq!(result.state.registers[GuestState::RDI], 0x1140);
        assert!(
            !result.state.flag(flags::DF),
            "cld cleared the direction flag"
        );
    }

    #[test]
    fn repe_cmpsb_stops_at_the_first_mismatch() {
        // mov rsi, 0x1100; mov rdi, 0x1140; mov ecx, 6; repe cmpsb; hlt
        let mut code = vec![0x48, 0xbe];
        code.extend_from_slice(&0x1100_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xbf]);
        code.extend_from_slice(&0x1140_u64.to_le_bytes());
        code.extend_from_slice(&[0xb9, 6, 0, 0, 0, 0xf3, 0xa6, 0xf4]);
        // Source: AAAAAAAA. Destination: AAABAAAA -> fourth byte differs.
        let data = [
            (0x1100, 0x4141_4141_4141_4141),
            (0x1140, 0x4141_4141_4241_4141),
        ];
        let result = run(&code, &data);
        assert_eq!(result.state.registers[GuestState::RCX], 2);
        assert!(!result.state.flag(flags::ZF));
    }

    #[test]
    fn segment_address_and_lock_prefixes_are_rejected_not_ignored() {
        // mov eax, [eax] with a 32-bit address-size override.
        let error = try_run(&[0x67, 0x8b, 0x00, 0xf4], &[]).unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0x67, .. }));
        // The same with an FS prefix first: the address-size override must still be rejected,
        // not silently dropped because the segment prefix was seen first.
        let error = try_run(&[0x64, 0x67, 0x8b, 0x00, 0xf4], &[]).unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0x67, .. }));
        // lock mov qword ptr [0x2000], rax -- MOV has no atomic form, so the prefix must be
        // rejected rather than silently ignored.
        let error = try_run(
            &[0xf0, 0x48, 0x89, 0x04, 0x25, 0x00, 0x20, 0x00, 0x00, 0xf4],
            &[],
        )
        .unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0xf0, .. }));
    }

    #[test]
    fn unsupported_sse_and_vector_forms_name_the_rejected_encoding() {
        // UD2: 0f 0b
        let error = try_run(&[0x0f, 0x0b], &[]).unwrap_err();
        assert_eq!(
            error,
            CpuError::Unsupported {
                rip: 0x1000,
                opcode: 0x0b
            }
        );
        assert!(error.to_string().contains("0x0b"), "{error}");
        // movss xmm0, xmm1 is F3 0F 10 C1; this subset implements only movups.
        let error = try_run(&[0xf3, 0x0f, 0x10, 0xc1], &[]).unwrap_err();
        assert_eq!(
            error,
            CpuError::Unsupported {
                rip: 0x1000,
                opcode: 0x10
            }
        );
        // 66 0F B6 would be movzx r16, r/m8; the 16-bit destination is not implemented.
        let error = try_run(&[0x66, 0x0f, 0xb6, 0xc0], &[]).unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0xb6, .. }));
        // F3 0F B6 is not a valid alternative spelling of movzx.
        let error = try_run(&[0xf3, 0x0f, 0xb6, 0xc0], &[]).unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0xb6, .. }));
        // addpd xmm0, xmm1 is 66 0F 58 C1; double-precision arithmetic is not implemented (the
        // pure 128-bit moves MOVUPD/MOVAPD are, because they carry no arithmetic).
        let error = try_run(&[0x66, 0x0f, 0x58, 0xc1], &[]).unwrap_err();
        assert_eq!(
            error,
            CpuError::Unsupported {
                rip: 0x1000,
                opcode: 0x58
            }
        );
        // VEX-encoded 128-bit AVX is decoded explicitly; an opcode outside the subset must still
        // be refused (VCVTDQ2PS, 256-bit form).
        let result = try_run(&[0xc5, 0xf8, 0x57, 0xc0, 0xf4], &[]).expect("vxorps");
        assert_eq!(result.state.xmm[0], 0);
        let error = try_run(&[0xc5, 0xfc, 0x5b, 0xc0, 0xf4], &[]).unwrap_err();
        assert!(matches!(error, CpuError::Unsupported { opcode: 0x5b, .. }));
    }

    #[test]
    fn byte_division_uses_ax_and_writes_the_remainder_to_ah() {
        // mov ax, 0x0014; mov r8b, 4; div r8b; hlt
        let code = [
            0x66, 0xb8, 0x14, 0x00, 0x41, 0xb0, 0x04, 0x41, 0xf6, 0xf0, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax() & 0xffff, 0x0005, "AL=5, AH=0");
    }

    #[test]
    fn sixteen_bit_test_reads_a_word_immediate_and_sets_zf() {
        // mov ax, 0x1234; test ax, 0; hlt
        let code = [0x66, 0xb8, 0x34, 0x12, 0x66, 0xf7, 0xc0, 0x00, 0x00, 0xf4];
        let result = run(&code, &[]);
        assert!(result.state.flag(flags::ZF));
        assert_eq!(result.state.rax() & 0xffff, 0x1234);
    }

    #[test]
    fn bmi2_32_bit_destinations_clear_the_upper_half() {
        // mov rdx, 0x7_00000004; mov ecx, 0x303; mov r8, 0x28;
        // bextr edx, r8d, ecx; hlt. The low result is 5, but a 32-bit write must also clear
        // the stale 0x7 in the upper half of RDX.
        let code = [
            0x48, 0xba, 0x04, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0xb9, 0x03, 0x03, 0x00,
            0x00, 0x49, 0xb8, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc4, 0xc2, 0x70,
            0xf7, 0xd0, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.registers[GuestState::RDX], 5);

        // mov rdx, 0x7_00000028; mov ecx, 5; bzhi edx, edx, ecx; hlt
        let code = [
            0x48, 0xba, 0x28, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0xb9, 0x05, 0x00, 0x00,
            0x00, 0xc4, 0xe2, 0x70, 0xf5, 0xd2, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.registers[GuestState::RDX], 8);
    }

    #[test]
    fn bzhi_keeps_only_the_low_index_bits() {
        // mov ecx, 5; mov edx, -1; bzhi edx, edx, ecx; hlt
        let code = [
            0xb9, 0x05, 0x00, 0x00, 0x00, 0xba, 0xff, 0xff, 0xff, 0xff, 0xc4, 0xe2, 0x70, 0xf5,
            0xd2, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.registers[GuestState::RDX], 0x1f);
    }

    #[test]
    fn pool_bucket_lookup_sequence_finds_the_lowest_set_bit() {
        // mov rdx, 6; dec rdx; mov r8d, 0x3f; cmp rdx, 0x3f; cmovb r8, rdx;
        // mov rdx, 0x8000000000008000; shrx rax, rdx, r8; mov rcx, rax;
        // movzx eax, ah; mov rbx, 0x1100; movzx eax, byte [rbx+rax]; add al, 8;
        // movzx eax, al; add r8, rax; hlt. The data word holds the guest's ctz table bytes
        // 8,0,1,0,2,... so table[4] is 2 and the bucket index is 5 + 2 + 8 = 15.
        let code = [
            0x48, 0xba, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x48, 0xff, 0xca, 0x41,
            0xb8, 0x3f, 0x00, 0x00, 0x00, 0x48, 0x83, 0xfa, 0x3f, 0x4c, 0x0f, 0x42, 0xc2, 0x48,
            0xba, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xc4, 0xe2, 0xbb, 0xf7, 0xc2,
            0x48, 0x89, 0xc1, 0x0f, 0xb6, 0xc4, 0x48, 0xbb, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x0f, 0xb6, 0x04, 0x03, 0x04, 0x08, 0x0f, 0xb6, 0xc0, 0x49, 0x01, 0xc0,
            0xf4,
        ];
        let result = run(&code, &[(0x1100, 0x0000_0002_0001_0008)]);
        assert_eq!(
            result.state.registers[GuestState::RCX],
            0x0400_0000_0000_0400
        );
        assert_eq!(result.state.registers[GuestState::RAX], 10);
        assert_eq!(result.state.registers[GuestState::R8], 15);
    }

    #[test]
    fn high_byte_registers_read_and_write_their_parent_registers() {
        // mov rax, 0x1122334455667788; mov rcx, 0xaabbccddeeff0011;
        // mov rsp, 0x123456789abcdef0; mov ah, 0x42; mov ch, 0x43; mov dh, 0x44; mov bh, 0x45;
        // movzx eax, ah; movzx ecx, ch; movzx edx, dh; movzx ebx, bh; hlt
        let code = [
            0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x48, 0xb9, 0x11, 0x00,
            0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x48, 0xbc, 0xf0, 0xde, 0xbc, 0x9a, 0x78, 0x56,
            0x34, 0x12, 0xb4, 0x42, 0xb5, 0x43, 0xb6, 0x44, 0xb7, 0x45, 0x0f, 0xb6, 0xc4, 0x0f,
            0xb6, 0xcd, 0x0f, 0xb6, 0xd6, 0x0f, 0xb6, 0xdf, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.registers[GuestState::RAX], 0x42);
        assert_eq!(result.state.registers[GuestState::RCX], 0x43);
        assert_eq!(result.state.registers[GuestState::RDX], 0x44);
        assert_eq!(result.state.registers[GuestState::RBX], 0x45);
        // RSP must keep its value; high-byte writes must not land on the stack pointer.
        assert_eq!(
            result.state.registers[GuestState::RSP],
            0x1234_5678_9abc_def0
        );
    }

    #[test]
    fn vpinsrw_and_vpextrw_round_trip_one_word_lane() {
        // vpxor xmm0, xmm0, xmm0; mov eax, 0x1234; vpinsrw xmm0, xmm0, eax, 1;
        // vpextrw eax, xmm0, 1; hlt
        let code = [
            0xc5, 0xf9, 0xef, 0xc0, 0xb8, 0x34, 0x12, 0x00, 0x00, 0xc5, 0xf9, 0xc4, 0xc0, 0x01,
            0xc4, 0xe3, 0x79, 0x15, 0xc0, 0x01, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax() & 0xffff, 0x1234);
    }

    #[test]
    fn vpinsrb_inserts_a_memory_byte_into_the_selected_lane() {
        // mov eax, 0x11223344; vmovd xmm0, eax; mov rbx, 0x1100;
        // vpinsrb xmm0, xmm0, byte ptr [rbx], 1; vpextrb eax, xmm0, 1; hlt
        let code = [
            0xb8, 0x44, 0x33, 0x22, 0x11, 0xc5, 0xf9, 0x6e, 0xc0, 0x48, 0xbb, 0x00, 0x11, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0xc4, 0xe3, 0x79, 0x20, 0x03, 0x01, 0xc4, 0xe3, 0x79,
            0x14, 0xc0, 0x01, 0xf4,
        ];
        let run = run(&code, &[(0x1100, 0xab)]);
        assert_eq!(run.state.rax() & 0xff, 0xab, "the inserted byte is index 1");
        assert_eq!(
            run.state.xmm[0] & 0xffff_ffff,
            0x1122_ab44,
            "the other lanes and the source-vector copy are preserved"
        );
    }

    #[test]
    fn prefetch_hints_do_not_read_or_fault_on_the_effective_address() {
        // xor eax, eax; prefetchnta [rax]; prefetcht0 [rax+8]; prefetcht1 [rax+16];
        // prefetcht2 [rax+24]; mov eax, 7; hlt
        let code = [
            0x31, 0xc0, 0x0f, 0x18, 0x00, 0x0f, 0x18, 0x48, 0x08, 0x0f, 0x18, 0x50, 0x10, 0x0f,
            0x18, 0x58, 0x18, 0xb8, 0x07, 0x00, 0x00, 0x00, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 7);
    }

    #[test]
    fn clwb_is_a_noop_that_does_not_touch_the_effective_address() {
        // xor eax, eax; xor r9d, r9d; clwb [r9]; mov eax, 7; hlt
        let code = [
            0x31, 0xc0, 0x45, 0x31, 0xc9, 0x66, 0x41, 0x0f, 0xae, 0x31, 0xb8, 0x07, 0x00, 0x00,
            0x00, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 7);
    }

    #[test]
    fn vblendps_256_maps_each_mask_bit_to_its_dword() {
        let base = [
            0x48, 0xbb, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov rbx, 0x1100
            0x48, 0xb9, 0x20, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov rcx, 0x1120
            0xc5, 0xfe, 0x6f, 0x03, // vmovdqu ymm0, [rbx]
            0xc5, 0xfe, 0x6f, 0x09, // vmovdqu ymm1, [rcx]
        ];
        let data = [
            (0x1100, 0x1111_1111_1111_1111),
            (0x1108, 0x1111_1111_1111_1111),
            (0x1110, 0x1111_1111_1111_1111),
            (0x1118, 0x1111_1111_1111_1111),
            (0x1120, 0x2222_2222_2222_2222),
            (0x1128, 0x2222_2222_2222_2222),
            (0x1130, 0x2222_2222_2222_2222),
            (0x1138, 0x2222_2222_2222_2222),
        ];
        for (mask, low, high) in [
            (
                0x0f_u8,
                0x2222_2222_2222_2222_2222_2222_2222_2222_u128,
                0x1111_1111_1111_1111_1111_1111_1111_1111_u128,
            ),
            (
                0x05,
                0x1111_1111_2222_2222_1111_1111_2222_2222_u128,
                0x1111_1111_1111_1111_1111_1111_1111_1111_u128,
            ),
        ] {
            let mut code = base.to_vec();
            code.extend_from_slice(&[0xc4, 0xe3, 0x7d, 0x0c, 0xc1, mask, 0xf4]);
            let (run, _) = run_image(&code, &data);
            assert_eq!(run.state.xmm[0], low, "mask 0x{mask:02x} low lane");
            assert_eq!(run.state.ymm_high[0], high, "mask 0x{mask:02x} high lane");
        }
    }

    #[test]
    fn vpblendw_selects_words_with_the_imm8_mask() {
        // mov rbx, 0x1100; mov rcx, 0x1120; vmovdqu xmm0, [rbx]; vmovdqu xmm1, [rcx];
        // vpblendw xmm6, xmm0, xmm1, 0x11; hlt. Bits 0 and 4 select xmm1 words.
        let code = [
            0x48, 0xbb, 0x00, 0x11, 0, 0, 0, 0, 0, 0, // mov rbx, 0x1100
            0x48, 0xb9, 0x20, 0x11, 0, 0, 0, 0, 0, 0, // mov rcx, 0x1120
            0xc5, 0xfa, 0x6f, 0x03, // vmovdqu xmm0, [rbx]
            0xc5, 0xfa, 0x6f, 0x09, // vmovdqu xmm1, [rcx]
            0xc4, 0xe3, 0x79, 0x0e, 0xf1, 0x11, // vpblendw xmm6, xmm0, xmm1, 0x11
            0xf4,
        ];
        let data = [
            (0x1100, 0x0003_0002_0001_0000),
            (0x1108, 0x0007_0006_0005_0004),
            (0x1120, 0x0013_0012_0011_0010),
            (0x1128, 0x0017_0016_0015_0014),
        ];
        let result = run(&code, &data);
        assert_eq!(
            result.state.xmm[6],
            (u128::from(0x0007_0006_0005_0014_u64) << 64) | u128::from(0x0003_0002_0001_0010_u64)
        );
        assert_eq!(result.state.ymm_high[6], 0);
    }

    #[test]
    fn vpblendw_256_and_memory_operands_handle_wig_encoding() {
        // 256-bit form with W=1 (W is ignored): the same imm8 mask selects words in each lane.
        let mut code = vec![
            0x48, 0xbb, 0x00, 0x11, 0, 0, 0, 0, 0, 0, // mov rbx, 0x1100
            0x48, 0xb9, 0x20, 0x11, 0, 0, 0, 0, 0, 0, // mov rcx, 0x1120
            0xc5, 0xfe, 0x6f, 0x03, // vmovdqu ymm0, [rbx]
            0xc5, 0xfe, 0x6f, 0x09, // vmovdqu ymm1, [rcx]
            0xc4, 0xe3, 0xfd, 0x0e, 0xf1, 0x11, // vpblendw ymm6, ymm0, ymm1, 0x11
        ];
        code.push(0xf4);
        let data = [
            (0x1100, 0x0003_0002_0001_0000),
            (0x1108, 0x0007_0006_0005_0004),
            (0x1110, 0x000b_000a_0009_0008),
            (0x1118, 0x000f_000e_000d_000c),
            (0x1120, 0x0013_0012_0011_0010),
            (0x1128, 0x0017_0016_0015_0014),
            (0x1130, 0x001b_001a_0019_0018),
            (0x1138, 0x001f_001e_001d_001c),
        ];
        let result = run(&code, &data);
        assert_eq!(
            result.state.xmm[6],
            (u128::from(0x0007_0006_0005_0014_u64) << 64) | u128::from(0x0003_0002_0001_0010_u64)
        );
        assert_eq!(
            result.state.ymm_high[6],
            (u128::from(0x000f_000e_000d_001c_u64) << 64) | u128::from(0x000b_000a_0009_0018_u64)
        );

        // Memory right operand: vpblendw xmm6, xmm0, [rcx], 0x11.
        let code = [
            0x48, 0xbb, 0x00, 0x11, 0, 0, 0, 0, 0, 0, // mov rbx, 0x1100
            0x48, 0xb9, 0x20, 0x11, 0, 0, 0, 0, 0, 0, // mov rcx, 0x1120
            0xc5, 0xfa, 0x6f, 0x03, // vmovdqu xmm0, [rbx]
            0xc4, 0xe3, 0x79, 0x0e, 0x31, 0x11, // vpblendw xmm6, xmm0, [rcx], 0x11
            0xf4,
        ];
        let result = run(&code, &data);
        assert_eq!(
            result.state.xmm[6],
            (u128::from(0x0007_0006_0005_0014_u64) << 64) | u128::from(0x0003_0002_0001_0010_u64)
        );
        assert_eq!(result.state.ymm_high[6], 0);
    }

    #[test]
    fn vextractf128_selects_low_and_high_128_bit_lanes() {
        // mov rbx, 0x1100; vmovdqu ymm0, [rbx];
        // vextractf128 xmm10, ymm0, 1; vextractf128 xmm11, ymm0, 0; hlt.
        let code = [
            0x48, 0xbb, 0x00, 0x11, 0, 0, 0, 0, 0, 0, // mov rbx, 0x1100
            0xc5, 0xfe, 0x6f, 0x03, // vmovdqu ymm0, [rbx]
            0xc4, 0xc3, 0x7d, 0x19, 0xc2, 0x01, // vextractf128 xmm10, ymm0, 1
            0xc4, 0xc3, 0x7d, 0x19, 0xc3, 0x00, // vextractf128 xmm10, ymm0, 0
            0xf4,
        ];
        let data = [
            (0x1100, 0x0003_0002_0001_0000),
            (0x1108, 0x0007_0006_0005_0004),
            (0x1110, 0x000b_000a_0009_0008),
            (0x1118, 0x000f_000e_000d_000c),
        ];
        let result = run(&code, &data);
        assert_eq!(
            result.state.xmm[10],
            (u128::from(0x000f_000e_000d_000c_u64) << 64) | u128::from(0x000b_000a_0009_0008_u64)
        );
        assert_eq!(result.state.ymm_high[10], 0);
        assert_eq!(
            result.state.xmm[11],
            (u128::from(0x0007_0006_0005_0004_u64) << 64) | u128::from(0x0003_0002_0001_0000_u64)
        );
        assert_eq!(result.state.ymm_high[11], 0);
    }

    #[test]
    fn vroundss_rounds_the_low_scalar_and_preserves_the_selected_vector() {
        // mov eax, 1.5; vmovd xmm2, eax; vroundss xmm1, xmm2, xmm2, 1;
        // vmovd eax, xmm1; hlt. Immediate 1 is round toward negative infinity.
        let code = [
            0xb8, 0x00, 0x00, 0xc0, 0x3f, 0xc5, 0xf9, 0x6e, 0xd0, 0xc4, 0xe3, 0x69, 0x0a, 0xca,
            0x01, 0xc5, 0xf9, 0x7e, 0xc8, 0xf4,
        ];
        let run = run(&code, &[]);
        assert_eq!(run.state.rax() as u32, 1.0_f32.to_bits());
    }

    #[test]
    fn vblendvps_256_uses_the_mask_register_in_both_lanes() {
        let code = [
            0x48, 0xbb, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov rbx, 0x1100
            0x48, 0xb9, 0x20, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov rcx, 0x1120
            0x48, 0xba, 0x40, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov rdx, 0x1140
            0xc5, 0xfe, 0x6f, 0x03, // vmovdqu ymm0, [rbx]
            0xc5, 0xfe, 0x6f, 0x09, // vmovdqu ymm1, [rcx]
            0xc5, 0xfe, 0x6f, 0x12, // vmovdqu ymm2, [rdx]
            0xc4, 0xe3, 0x7d, 0x4a, 0xc1, 0x20, // vblendvps ymm0, ymm0, ymm1, ymm2
            0xf4,
        ];
        let data = [
            (0x1100, 0x1111_1111_1111_1111),
            (0x1108, 0x1111_1111_1111_1111),
            (0x1110, 0x1111_1111_1111_1111),
            (0x1118, 0x1111_1111_1111_1111),
            (0x1120, 0x2222_2222_2222_2222),
            (0x1128, 0x2222_2222_2222_2222),
            (0x1130, 0x2222_2222_2222_2222),
            (0x1138, 0x2222_2222_2222_2222),
            (0x1140, u64::MAX),
            (0x1148, u64::MAX),
            (0x1150, u64::MAX),
            (0x1158, u64::MAX),
        ];
        let (run, _) = run_image(&code, &data);
        assert_eq!(run.state.xmm[0], 0x2222_2222_2222_2222_2222_2222_2222_2222);
        assert_eq!(
            run.state.ymm_high[0],
            0x2222_2222_2222_2222_2222_2222_2222_2222
        );
    }

    #[test]
    fn scalar_fma_orders_132_213_and_231_distinctly() {
        // xmm0=2.0, xmm1=3.0, xmm2=4.0 through vmovd, then one FMA form and vmovd back.
        let setup = [
            0xb8, 0x00, 0x00, 0x00, 0x40, // mov eax, 2.0
            0xb9, 0x00, 0x00, 0x40, 0x40, // mov ecx, 3.0
            0xba, 0x00, 0x00, 0x80, 0x40, // mov edx, 4.0
            0xc5, 0xf9, 0x6e, 0xc0, // vmovd xmm0, eax
            0xc5, 0xf9, 0x6e, 0xc9, // vmovd xmm1, ecx
            0xc5, 0xf9, 0x6e, 0xd2, // vmovd xmm2, edx
        ];
        let read_back = [0xc5, 0xf9, 0x7e, 0xc0, 0xf4]; // vmovd eax, xmm0; hlt
        let cases = [
            // VFMADD132SS xmm0, xmm1, xmm2 => 2*4 + 3 = 11.0
            (0x99_u8, 0x4130_0000_u32),
            // VFMADD213SS xmm0, xmm1, xmm2 => 3*2 + 4 = 10.0
            (0xa9, 0x4120_0000),
            // VFMADD231SS xmm0, xmm1, xmm2 => 3*4 + 2 = 14.0
            (0xb9, 0x4160_0000),
        ];
        for (opcode, expected) in cases {
            let mut code = setup.to_vec();
            code.extend_from_slice(&[0xc4, 0xe2, 0x71, opcode, 0xc2]);
            code.extend_from_slice(&read_back);
            assert_eq!(
                run(&code, &[]).state.rax() as u32,
                expected,
                "opcode 0x{opcode:02x}"
            );
        }
    }

    #[test]
    fn packed_fma_orders_match_the_operand_tuple() {
        let setup = [
            0xb8, 0x00, 0x00, 0x00, 0x40, 0xb9, 0x00, 0x00, 0x40, 0x40, 0xba, 0x00, 0x00, 0x80,
            0x40, 0xc5, 0xf9, 0x6e, 0xc0, 0xc5, 0xf9, 0x6e, 0xc9, 0xc5, 0xf9, 0x6e, 0xd2,
        ];
        let read_back = [0xc5, 0xf9, 0x7e, 0xc0, 0xf4];
        let cases = [
            // 132: dest * rm + vvvv = 2 * 4 + 3 = 11
            (0x98_u8, 0x4130_0000_u32),
            // 213: vvvv * dest + rm = 3 * 2 + 4 = 10
            (0xa8, 0x4120_0000),
            // 231: vvvv * rm + dest = 3 * 4 + 2 = 14
            (0xb8, 0x4160_0000),
        ];
        for (opcode, expected) in cases {
            let mut code = setup.to_vec();
            code.extend_from_slice(&[0xc4, 0xe2, 0x71, opcode, 0xc2]);
            code.extend_from_slice(&read_back);
            assert_eq!(
                run(&code, &[]).state.rax() as u32,
                expected,
                "opcode 0x{opcode:02x}"
            );
        }
    }

    #[test]
    fn wide_fma_uses_the_same_operand_tuple() {
        // Broadcast 2.0/3.0/4.0 into ymm0/1/2, then one 256-bit FMA form.
        let setup = [
            0xb8, 0x00, 0x00, 0x00, 0x40, 0xb9, 0x00, 0x00, 0x40, 0x40, 0xba, 0x00, 0x00, 0x80,
            0x40, 0xc5, 0xf9, 0x6e, 0xc0, 0xc5, 0xf9, 0x6e, 0xc9, 0xc5, 0xf9, 0x6e, 0xd2, 0xc4,
            0xe2, 0x7d, 0x18, 0xc0, 0xc4, 0xe2, 0x7d, 0x18, 0xc9, 0xc4, 0xe2, 0x7d, 0x18, 0xd2,
        ];
        let read_back = [0xc5, 0xf9, 0x7e, 0xc0, 0xf4];
        for (opcode, expected) in [
            (0x98_u8, 0x4130_0000_u32),
            (0xa8, 0x4120_0000),
            (0xb8, 0x4160_0000),
        ] {
            let mut code = setup.to_vec();
            code.extend_from_slice(&[0xc4, 0xe2, 0x75, opcode, 0xc2]);
            code.extend_from_slice(&read_back);
            assert_eq!(
                run(&code, &[]).state.rax() as u32,
                expected,
                "opcode 0x{opcode:02x}"
            );
        }
    }

    #[test]
    fn vptest_tests_the_modrm_operand_not_vvvv() {
        // xmm0 = xmm1 = 0x1234; vptest xmm0, xmm1 has a nonzero intersection and no
        // bits outside it.
        let code = [
            0xb8, 0x34, 0x12, 0x00, 0x00, 0xb9, 0x34, 0x12, 0x00, 0x00, 0xc5, 0xf9, 0x6e, 0xc0,
            0xc5, 0xf9, 0x6e, 0xc9, 0xc4, 0xe2, 0x79, 0x17, 0xc1, 0xf4,
        ];
        let result = run(&code, &[]);
        assert!(!result.state.flag(flags::ZF));
        assert!(result.state.flag(flags::CF));

        // vptest xmm0, xmm1 is disjoint: ZF set, CF clear.
        let code = [
            0xb8, 0x34, 0x12, 0x00, 0x00, 0x31, 0xc9, 0xc5, 0xf9, 0x6e, 0xc0, 0xc5, 0xf9, 0x6e,
            0xc9, 0xc4, 0xe2, 0x79, 0x17, 0xc1, 0xf4,
        ];
        let result = run(&code, &[]);
        assert!(result.state.flag(flags::ZF));
        assert!(!result.state.flag(flags::CF));
    }

    #[test]
    fn vtestps_tests_only_the_sign_bits() {
        // xmm0 = 1 (bit 0 set, sign clear); xmm1 = 0x80000000 (sign set).
        // VTESTPS sees no sign intersection (ZF=1) and no left sign to lose (CF=1).
        // VPTEST would look at bit 0 and clear CF.
        let code = [
            0xb8, 0x00, 0x00, 0x00, 0x80, 0xc5, 0xf9, 0x6e, 0xc8, 0xb9, 0x01, 0x00, 0x00, 0x00,
            0xc5, 0xf9, 0x6e, 0xc1, 0xc4, 0xe2, 0x79, 0x0e, 0xc1, 0xf4,
        ];
        let result = run(&code, &[]);
        assert!(result.state.flag(flags::ZF));
        assert!(result.state.flag(flags::CF));

        // Both signs set: the intersection is nonzero (ZF=0), and left has no sign
        // missing from right (CF=1).
        let code = [
            0xb8, 0x00, 0x00, 0x00, 0x80, 0xc5, 0xf9, 0x6e, 0xc8, 0xb9, 0x00, 0x00, 0x00, 0x80,
            0xc5, 0xf9, 0x6e, 0xc1, 0xc4, 0xe2, 0x79, 0x0e, 0xc1, 0xf4,
        ];
        let result = run(&code, &[]);
        assert!(!result.state.flag(flags::ZF));
        assert!(result.state.flag(flags::CF));
    }

    #[test]
    fn vtestpd_tests_only_the_qword_sign_bits() {
        // Left has 0x80000000 in the low qword: bit 31 is not a VTESTPD sign bit, so with
        // a zero right operand both ZF and CF are set.
        let code = [
            0xb8, 0x00, 0x00, 0x00, 0x80, 0xc4, 0xe1, 0xf9, 0x6e, 0xc0, 0x31, 0xc9, 0xc4, 0xe1,
            0xf9, 0x6e, 0xc9, 0xc4, 0xe2, 0x79, 0x0f, 0xc1, 0xf4,
        ];
        let result = run(&code, &[]);
        assert!(result.state.flag(flags::ZF));
        assert!(result.state.flag(flags::CF));

        // Bit 63 in both operands: ZF clears and CF stays set.
        let code = [
            0x48, 0xb8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xc4, 0xe1, 0xf9, 0x6e,
            0xc8, 0xc4, 0xe1, 0xf9, 0x6e, 0xc0, 0xc4, 0xe2, 0x79, 0x0f, 0xc1, 0xf4,
        ];
        let result = run(&code, &[]);
        assert!(!result.state.flag(flags::ZF));
        assert!(result.state.flag(flags::CF));
    }

    #[test]
    fn vtestps_ymm_checks_the_high_half_sign_bits() {
        // Set bit 127 in ymm0 only. With a zero ymm1, VTESTPS must see the high-half
        // sign bit (ZF=1, CF=0); dropping the high half would wrongly set CF.
        let code = [
            0xb8, 0x00, 0x11, 0, 0, 0xf3, 0x0f, 0x6f, 0x10, 0xc5, 0xf9, 0xef, 0xc0, 0xc5, 0xf1,
            0xef, 0xc9, 0xc4, 0xe3, 0x7d, 0x18, 0xc2, 0x01, 0xc4, 0xe2, 0x7d, 0x0e, 0xc1, 0xf4,
        ];
        let result = run(&code, &[(0x1100, 0), (0x1108, 1_u64 << 63)]);
        assert!(result.state.flag(flags::ZF));
        assert!(!result.state.flag(flags::CF));
    }

    #[test]
    fn rotate_left_and_right_are_inverse_on_64_bits() {
        // mov rcx, 0x824d059bd36c; rol rcx, 16; ror rcx, 16; mov rax, rcx; hlt
        let code = [
            0x48, 0xb9, 0x6c, 0xd3, 0x9b, 0x05, 0x4d, 0x82, 0x00, 0x00, 0x48, 0xc1, 0xc1, 0x10,
            0x48, 0xc1, 0xc9, 0x10, 0x48, 0x89, 0xc8, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), 0x824d059bd36c);
    }

    #[test]
    fn rotate_by_the_operand_width_leaves_flags_unchanged() {
        // mov eax, 1; cmp eax, 2; rol eax, 32; hlt -- the compare sets CF and the masked
        // rotate count is zero, so CF must stay set.
        let result = run(
            &[0xb8, 1, 0, 0, 0, 0x83, 0xf8, 2, 0xc1, 0xc0, 0x20, 0xf4],
            &[],
        );
        assert!(result.state.flag(flags::CF));

        // mov eax, 0x80000000; rol eax, 1; hlt -- CF is the wrapped bit and OF is MSB ^ CF.
        let result = run(&[0xb8, 0x00, 0x00, 0x00, 0x80, 0xc1, 0xc0, 0x01, 0xf4], &[]);
        assert_eq!(result.state.rax() as u32, 1);
        assert!(result.state.flag(flags::CF));
        assert!(result.state.flag(flags::OF));

        // mov eax, 1; test eax, eax; rol eax, 31; hlt -- SF must keep the value from TEST,
        // which cleared it, even though the rotated result has its top bit set.
        let result = run(&[0xb8, 1, 0, 0, 0, 0x85, 0xc0, 0xc1, 0xc0, 0x1f, 0xf4], &[]);
        assert!(!result.state.flag(flags::SF));

        // 8-bit and 16-bit rotate forms wrap inside their own width.
        let result = run(&[0xb8, 0x81, 0, 0, 0, 0xc0, 0xc0, 0x01, 0xf4], &[]);
        assert_eq!(result.state.rax() & 0xff, 0x03);
        assert!(result.state.flag(flags::CF));
        let result = run(&[0xb8, 0x01, 0x80, 0, 0, 0x66, 0xc1, 0xc0, 0x01, 0xf4], &[]);
        assert_eq!(result.state.rax() & 0xffff, 0x0003);
        assert!(result.state.flag(flags::CF));
    }

    #[test]
    fn lock_with_a_register_destination_is_rejected() {
        for code in [
            // lock inc eax
            &[0xf0, 0xff, 0xc0][..],
            // lock xadd eax, ecx
            &[0xf0, 0x0f, 0xc1, 0xc8][..],
            // lock call qword ptr [rip]
            &[0xf0, 0xff, 0x15, 0, 0, 0, 0][..],
            // lock push qword ptr [rip]
            &[0xf0, 0xff, 0x35, 0, 0, 0, 0][..],
            // lock xchg al, cl
            &[0xf0, 0x86, 0xc8][..],
        ] {
            let error = try_run(code, &[]).unwrap_err();
            assert!(
                matches!(error, CpuError::Unsupported { opcode: 0xf0, .. }),
                "{error}"
            );
        }
    }

    #[test]
    fn sar_sign_extends_8_and_16_bit_operands() {
        // mov eax, 0x80; sar al, 1; hlt
        let result = run(&[0xb8, 0x80, 0, 0, 0, 0xc0, 0xf8, 0x01, 0xf4], &[]);
        assert_eq!(result.state.rax() & 0xff, 0xc0);

        // mov eax, 0x8000; sar ax, 15; hlt
        let result = run(&[0xb8, 0x00, 0x80, 0, 0, 0x66, 0xc1, 0xf8, 0x0f, 0xf4], &[]);
        assert_eq!(result.state.rax() & 0xffff, 0xffff);
    }

    #[test]
    fn mul_r8_writes_only_ax() {
        // mov rdx, 0x1122334455667788; mov eax, 0x10; mov ecx, 0x10; mul cl; hlt
        let code = [
            0x48, 0xba, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0xb8, 0x10, 0, 0, 0, 0xb9,
            0x10, 0, 0, 0, 0xf6, 0xe1, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax() & 0xffff, 0x0100);
        assert_eq!(result.state.registers[2], 0x1122_3344_5566_7788);
    }

    #[test]
    fn scalar_fma_reads_register_source_from_xmm_not_rdx() {
        // xmm2=4, xmm0=2, xmm1=3, RDX=0; vfmadd132ss xmm0,xmm1,xmm2 -> 2*4+3.
        // The old decoder read EDX as the r/m source and produced 3.
        let code = [
            0xb8, 0x00, 0x00, 0x80, 0x40, 0xc5, 0xf9, 0x6e, 0xd0, 0xb8, 0x00, 0x00, 0x00, 0x40,
            0xc5, 0xf9, 0x6e, 0xc0, 0xb8, 0x00, 0x00, 0x40, 0x40, 0xc5, 0xf9, 0x6e, 0xc8, 0x31,
            0xd2, 0xc4, 0xe2, 0x71, 0x99, 0xc2, 0xc5, 0xf9, 0x7e, 0xc0, 0xf4,
        ];
        let result = run(&code, &[]);
        assert_eq!(result.state.rax() as u32, 11.0_f32.to_bits());
        assert_eq!(result.state.registers[GuestState::RDX], 0);
    }

    #[test]
    fn scalar_fma_preserves_the_old_destination_upper_lanes() {
        // xmm0 low=2.0 and upper=0xaaaa..., xmm1 low=3.0 and upper=0xbbbb...,
        // xmm2 low=4.0; vfmadd132ss must leave xmm0's upper lanes at 0xaaaa...
        let code = [
            0x48, 0xb8, 0x00, 0x11, 0, 0, 0, 0, 0, 0, 0xf3, 0x0f, 0x6f, 0x00, 0x48, 0xb8, 0x10,
            0x11, 0, 0, 0, 0, 0, 0, 0xf3, 0x0f, 0x6f, 0x08, 0x48, 0xb8, 0x20, 0x11, 0, 0, 0, 0, 0,
            0, 0xf3, 0x0f, 0x6f, 0x10, 0xc4, 0xe2, 0x71, 0x99, 0xc2, 0xc4, 0xe3, 0x79, 0x16, 0xc0,
            0x03, 0xf4,
        ];
        let data = [
            (0x1100, pair(2.0, f32::from_bits(0xaaaa_aaaa))),
            (0x1108, 0xaaaa_aaaa_aaaa_aaaa),
            (0x1110, pair(3.0, f32::from_bits(0xbbbb_bbbb))),
            (0x1118, 0xbbbb_bbbb_bbbb_bbbb),
            (0x1120, pair(4.0, 0.0)),
            (0x1128, 0),
        ];
        let (result, _) = run_image(&code, &data);
        assert_eq!(result.state.rax() as u32, 0xaaaa_aaaa);
    }

    #[test]
    fn scalar_fma_rounds_once() {
        // (1+2^-23) * (1-2^-23) - 1 is -2^-46 when fused; a separate multiply rounds to 0.
        let code = [
            0xb8, 0x01, 0x00, 0x80, 0x3f, 0xc5, 0xf9, 0x6e, 0xc0, 0xb8, 0x00, 0x00, 0x80, 0xbf,
            0xc5, 0xf9, 0x6e, 0xc8, 0xb8, 0xff, 0xff, 0x7f, 0x3f, 0xc5, 0xf9, 0x6e, 0xd0, 0xc4,
            0xe2, 0x71, 0x99, 0xc2, 0xc5, 0xf9, 0x7e, 0xc0, 0xf4,
        ];
        let expected = f32::from_bits(0x3f80_0001)
            .mul_add(f32::from_bits(0x3f7f_ffff), -1.0)
            .to_bits();
        assert_ne!(expected, 0);
        assert_eq!(run(&code, &[]).state.rax() as u32, expected);
    }

    #[test]
    fn vptest_ymm_checks_the_high_half() {
        // Set bit 127 of the high YMM half in both operands. Packing the high halves into a
        // u128 through a 64-bit shift loses that bit and would incorrectly set ZF.
        let code = [
            0xb8, 0x00, 0x11, 0, 0, 0xf3, 0x0f, 0x6f, 0x10, 0xc5, 0xf9, 0xef, 0xc0, 0xc5, 0xf1,
            0xef, 0xc9, 0xc4, 0xe3, 0x7d, 0x18, 0xc2, 0x01, 0xc4, 0xe3, 0x75, 0x18, 0xca, 0x01,
            0xc4, 0xe2, 0x7d, 0x17, 0xc1, 0xf4,
        ];
        let result = run(&code, &[(0x1100, 0), (0x1108, 1_u64 << 63)]);
        assert!(!result.state.flag(flags::ZF));
        assert!(result.state.flag(flags::CF));
    }

    #[test]
    fn rdfsbase_returns_fs_base_and_wrfsbase_round_trips() {
        // mov rbx, 0x1122334455667788; wrfsbase rbx; rdfsbase rax; hlt
        let code = [
            0x48, 0xbb, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0xf3, 0x48, 0x0f, 0xae,
            0xd3, 0xf3, 0x48, 0x0f, 0xae, 0xc0, 0xf4,
        ];
        assert_eq!(
            run(&code, &[]).state.rax(),
            0x1122_3344_5566_7788,
            "WRFSBASE/RDFSBASE must round-trip"
        );

        // The /0 form must read the interpreter's existing FS base, not zero.
        let code = [0xf3, 0x48, 0x0f, 0xae, 0xc0, 0xf4];
        let mut image = arcane_loader::load(&synthetic(&code, &[])).expect("load");
        let result = Interpreter::new()
            .with_fs_base(0x1234_5678_9abc_def0)
            .run(&mut image)
            .expect("run");
        assert_eq!(result.state.rax(), 0x1234_5678_9abc_def0);
    }

    #[test]
    fn push_imm32_sign_extends_to_64_bits() {
        // mov rsp, 0x1180; push -1; pop rax; hlt
        let code = [
            0x48, 0xbc, 0x80, 0x11, 0, 0, 0, 0, 0, 0, 0x68, 0xff, 0xff, 0xff, 0xff, 0x58, 0xf4,
        ];
        assert_eq!(run(&code, &[]).state.rax(), u64::MAX);
    }

    #[test]
    fn c7_word_rip_relative_address_includes_the_two_byte_immediate() {
        // 66 c7 05 f7 00 00 00 34 12; hlt at 0x1000, target 0x1100.
        let code = [0x66, 0xc7, 0x05, 0xf7, 0x00, 0x00, 0x00, 0x34, 0x12, 0xf4];
        let (_, image) = run_image(&code, &[(0x1100, 0)]);
        assert_eq!(
            image.arena.read(0x1100, 3).expect("store"),
            &[0x34, 0x12, 0]
        );
    }

    #[test]
    fn imul_immediate_and_two_operand_forms_set_cf_of_on_overflow() {
        // 0x40000000 * 4 overflows 32 bits; both defined flags must be set.
        let result = run(
            &[0xb8, 0x00, 0x00, 0x00, 0x40, 0x69, 0xc0, 4, 0, 0, 0, 0xf4],
            &[],
        );
        assert_eq!(result.state.rax() as u32, 0);
        assert!(result.state.flag(flags::CF));
        assert!(result.state.flag(flags::OF));

        let result = run(&[0xb8, 0x02, 0, 0, 0, 0x69, 0xc0, 3, 0, 0, 0, 0xf4], &[]);
        assert_eq!(result.state.rax() as u32, 6);
        assert!(!result.state.flag(flags::CF));
        assert!(!result.state.flag(flags::OF));

        // imul eax, eax (0F AF) is the two-operand form.
        let result = run(&[0xb8, 0x00, 0x00, 0x00, 0x40, 0x0f, 0xaf, 0xc0, 0xf4], &[]);
        assert!(result.state.flag(flags::CF));
        assert!(result.state.flag(flags::OF));

        let result = run(
            &[
                0xb8, 0x03, 0, 0, 0, 0xb9, 0x04, 0, 0, 0, 0x0f, 0xaf, 0xc1, 0xf4,
            ],
            &[],
        );
        assert_eq!(result.state.rax() as u32, 12);
        assert!(!result.state.flag(flags::CF));
        assert!(!result.state.flag(flags::OF));
    }

    #[test]
    fn vex_multiply_add_words_pairs_signed_16_bit_products() {
        // mov rdi, 0x1000; vmovdqu xmm0,[rdi+0x140]; vmovdqu xmm1,[rdi+0x150];
        // vpmaddwd xmm2, xmm0, xmm1; hlt. Words 1..8 times ones give 3,7,11,15.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc5, 0xfa, 0x6f, 0x87, 0x40, 0x01, 0, 0,
            0xc5, 0xfa, 0x6f, 0x8f, 0x50, 0x01, 0, 0, 0xc5, 0xf9, 0xf5, 0xd1, 0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x0004_0003_0002_0001),
                (0x1148, 0x0008_0007_0006_0005),
                (0x1150, 0x0001_0001_0001_0001),
                (0x1158, 0x0001_0001_0001_0001),
            ],
        );
        assert_eq!(
            result.state.xmm[2],
            0x0000_000f_0000_000b_0000_0007_0000_0003
        );
    }

    #[test]
    fn vex_horizontal_add_dwords_sums_adjacent_lanes() {
        // mov rdi, 0x1000; vmovdqu xmm0, [rdi+0x140]; vmovdqu xmm1, [rdi+0x150];
        // vphaddd xmm2, xmm0, xmm1; hlt. xmm0=[1,2,3,4], xmm1=[10,20,30,40].
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc5, 0xfa, 0x6f, 0x87, 0x40, 0x01, 0, 0,
            0xc5, 0xfa, 0x6f, 0x8f, 0x50, 0x01, 0, 0, 0xc4, 0xe2, 0x79, 0x02, 0xd1, 0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x0000_0002_0000_0001),
                (0x1148, 0x0000_0004_0000_0003),
                (0x1150, 0x0000_0014_0000_000a),
                (0x1158, 0x0000_0028_0000_001e),
            ],
        );
        assert_eq!(
            result.state.xmm[2],
            0x0000_0046_0000_001e_0000_0007_0000_0003
        );

        // The guest's double horizontal sum: two self-adds of [1,2,3,4] give four 10s.
        // vphaddd xmm0, xmm0, xmm0; vphaddd xmm0, xmm0, xmm0; vmovd eax, xmm0; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc5, 0xfa, 0x6f, 0x87, 0x40, 0x01, 0, 0,
            0xc4, 0xe2, 0x79, 0x02, 0xc0, 0xc4, 0xe2, 0x79, 0x02, 0xc0, 0xc5, 0xf9, 0x7e, 0xc0,
            0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x0000_0002_0000_0001),
                (0x1148, 0x0000_0004_0000_0003),
            ],
        );
        assert_eq!(result.state.rax() as u32, 10);
        assert_eq!(
            result.state.xmm[0],
            0x0000_000a_0000_000a_0000_000a_0000_000a
        );
    }

    #[test]
    fn vex_unsigned_min_and_max_dwords_use_unsigned_comparison() {
        // mov rdi, 0x1000; vmovdqu xmm0, [rdi+0x140]; vmovdqu xmm1, [rdi+0x150];
        // vpminud xmm2, xmm0, xmm1; vpmaxud xmm3, xmm0, xmm1; hlt
        // Lane pairs: (0x8000_0000, 0x7fff_ffff), (0x7fff_ffff, 0x8000_0000),
        // (0xffff_ffff, 1), (0, 0x8000_0000). Signed min/max would pick the opposite lane
        // for every pair, so these values distinguish unsigned from signed comparison.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc5, 0xfa, 0x6f, 0x87, 0x40, 0x01, 0, 0,
            0xc5, 0xfa, 0x6f, 0x8f, 0x50, 0x01, 0, 0, 0xc4, 0xe2, 0x79, 0x3b, 0xd1, 0xc4, 0xe2,
            0x79, 0x3f, 0xd9, 0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x7fff_ffff_8000_0000),
                (0x1148, 0x0000_0000_ffff_ffff),
                (0x1150, 0x8000_0000_7fff_ffff),
                (0x1158, 0x8000_0000_0000_0001),
            ],
        );
        assert_eq!(
            result.state.xmm[2],
            0x0000_0000_0000_0001_7fff_ffff_7fff_ffff
        );
        assert_eq!(
            result.state.xmm[3],
            0x8000_0000_ffff_ffff_8000_0000_8000_0000
        );

        // vmovdqu ymm0, [rdi+0x140]; vmovdqu ymm1, [rdi+0x160];
        // vpminud ymm2, ymm0, ymm1; hlt. The 256-bit form handles both halves.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc5, 0xfe, 0x6f, 0x87, 0x40, 0x01, 0, 0,
            0xc5, 0xfe, 0x6f, 0x8f, 0x60, 0x01, 0, 0, 0xc4, 0xe2, 0x7d, 0x3b, 0xd1, 0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x7fff_ffff_8000_0000),
                (0x1148, 0x0000_0000_ffff_ffff),
                (0x1150, 0x7fff_ffff_8000_0000),
                (0x1158, 0x0000_0000_ffff_ffff),
                (0x1160, 0x8000_0000_7fff_ffff),
                (0x1168, 0x8000_0000_0000_0001),
                (0x1170, 0x8000_0000_7fff_ffff),
                (0x1178, 0x8000_0000_0000_0001),
            ],
        );
        assert_eq!(
            result.state.xmm[2],
            0x0000_0000_0000_0001_7fff_ffff_7fff_ffff
        );
        assert_eq!(
            result.state.ymm_high[2],
            0x0000_0000_0000_0001_7fff_ffff_7fff_ffff
        );
    }

    #[test]
    fn vex_permute_doubles_selects_qword_lanes_from_register_and_memory() {
        // mov rdi, 0x1000; vpermpd ymm0, [rdi+0x40], 0x39; vpermpd ymm1, ymm0, 0x4e; hlt
        // 0x39 = 00 11 10 01 selects source lanes [1, 2, 3, 0];
        // 0x4e = 01 00 11 10 selects source lanes [2, 3, 0, 1].
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc4, 0xe3, 0xfd, 0x01, 0x47, 0x40, 0x39,
            0xc4, 0xe3, 0xfd, 0x01, 0xc8, 0x4e, 0xf4,
        ];
        let result = run(&code, &[(0x1040, 1), (0x1048, 2), (0x1050, 3), (0x1058, 4)]);
        assert_eq!(result.state.xmm[0], (2_u128) | (3_u128 << 64));
        assert_eq!(result.state.ymm_high[0], (4_u128) | (1_u128 << 64));
        assert_eq!(result.state.xmm[1], (4_u128) | (1_u128 << 64));
        assert_eq!(result.state.ymm_high[1], (2_u128) | (3_u128 << 64));
    }

    #[test]
    fn vex_horizontal_add_dwords_operates_per_256_bit_lane() {
        // mov rdi, 0x1000; vmovdqu ymm0, [rdi+0x140]; vmovdqu ymm1, [rdi+0x160];
        // vphaddd ymm2, ymm0, ymm1; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc5, 0xfe, 0x6f, 0x87, 0x40, 0x01, 0, 0,
            0xc5, 0xfe, 0x6f, 0x8f, 0x60, 0x01, 0, 0, 0xc4, 0xe2, 0x7d, 0x02, 0xd1, 0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x0000_0002_0000_0001),
                (0x1148, 0x0000_0004_0000_0003),
                (0x1150, 0x0000_0006_0000_0005),
                (0x1158, 0x0000_0008_0000_0007),
                (0x1160, 0x0000_0014_0000_000a),
                (0x1168, 0x0000_0028_0000_001e),
                (0x1170, 0x0000_003c_0000_0032),
                (0x1178, 0x0000_0050_0000_0046),
            ],
        );
        assert_eq!(
            result.state.xmm[2],
            0x0000_0046_0000_001e_0000_0007_0000_0003
        );
        assert_eq!(
            result.state.ymm_high[2],
            0x0000_0096_0000_006e_0000_000f_0000_000b
        );
    }

    #[test]
    fn vex_sum_of_absolute_byte_differences_sums_each_eight_byte_group() {
        // mov rdi, 0x1000; vpxor xmm0, xmm0, xmm0; vmovdqu xmm1, [rdi+0x140];
        // vpsadbw xmm2, xmm0, xmm1; hlt. Bytes 1..8 sum to 36; the second group is zero.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc5, 0xf9, 0xef, 0xc0, 0xc5, 0xfa, 0x6f,
            0x8f, 0x40, 0x01, 0, 0, 0xc5, 0xf9, 0xf6, 0xd1, 0xf4,
        ];
        let result = run(&code, &[(0x1140, 0x0807_0605_0403_0201), (0x1148, 0)]);
        assert_eq!(result.state.xmm[2], 36);
    }

    #[test]
    fn vex_byte_unpack_interleaves_low_and_high_lanes() {
        // mov rdi, 0x1000; vmovdqu xmm0, [rdi+0x140]; vmovdqu xmm1, [rdi+0x150];
        // vpunpcklbw xmm2, xmm1, xmm0; vpunpckhbw xmm3, xmm1, xmm0; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc5, 0xfa, 0x6f, 0x87, 0x40, 0x01, 0, 0,
            0xc5, 0xfa, 0x6f, 0x8f, 0x50, 0x01, 0, 0, 0xc5, 0xf1, 0x60, 0xd0, 0xc5, 0xf1, 0x68,
            0xd8, 0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x0706_0504_0302_0100),
                (0x1148, 0x0f0e_0d0c_0b0a_0908),
                (0x1150, 0x1716_1514_1312_1110),
                (0x1158, 0x1f1e_1d1c_1b1a_1918),
            ],
        );
        assert_eq!(
            result.state.xmm[2].to_le_bytes(),
            [
                0x10, 0x00, 0x11, 0x01, 0x12, 0x02, 0x13, 0x03, 0x14, 0x04, 0x15, 0x05, 0x16, 0x06,
                0x17, 0x07,
            ]
        );
        assert_eq!(
            result.state.xmm[3].to_le_bytes(),
            [
                0x18, 0x08, 0x19, 0x09, 0x1a, 0x0a, 0x1b, 0x0b, 0x1c, 0x0c, 0x1d, 0x0d, 0x1e, 0x0e,
                0x1f, 0x0f,
            ]
        );
    }

    #[test]
    fn vex_permil_immediate_forms_select_lanes_from_the_source() {
        // mov rdi, 0x1000; vpermilps xmm0, [rdi+0x140], 0x1b; hlt
        // imm 0x1b selects lanes 3,2,1,0, reversing all four dwords.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc4, 0xe3, 0x79, 0x04, 0x87, 0x40, 0x01, 0,
            0, 0x1b, 0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x2222_2222_1111_1111),
                (0x1148, 0x4444_4444_3333_3333),
            ],
        );
        assert_eq!(
            result.state.xmm[0],
            (0x1111_1111_2222_2222_u128 << 64) | 0x3333_3333_4444_4444
        );

        // vpermilpd xmm0, [rdi+0x140], 0x01 selects qword 1 then qword 0.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, 0xc4, 0xe3, 0x79, 0x05, 0x87, 0x40, 0x01, 0,
            0, 0x01, 0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x2222_2222_1111_1111),
                (0x1148, 0x4444_4444_3333_3333),
            ],
        );
        assert_eq!(
            result.state.xmm[0],
            (0x2222_2222_1111_1111_u128 << 64) | 0x4444_4444_3333_3333
        );
    }

    #[test]
    fn vex_perm2i128_selects_128_bit_halves_and_zeroes() {
        // mov rdi, 0x1000;
        // vmovdqu ymm1, [rdi+0x140]; vmovdqu ymm0, [rdi+0x160];
        // vperm2i128 ymm7, ymm1, ymm0, 0x31;  // low = ymm1 high, high = ymm0 high
        // vperm2i128 ymm2, ymm1, ymm0, 0x08;  // low = 0, high = ymm1 low
        // hlt
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0xc5, 0xfe, 0x6f, 0x8f, 0x40, 0x01, 0, 0, // vmovdqu ymm1, [rdi+0x140]
            0xc5, 0xfe, 0x6f, 0x87, 0x60, 0x01, 0, 0, // vmovdqu ymm0, [rdi+0x160]
            0xc4, 0xe3, 0x75, 0x46, 0xf8, 0x31, // vperm2i128 ymm7, ymm1, ymm0, 0x31
            0xc4, 0xe3, 0x75, 0x46, 0xd0, 0x08, // vperm2i128 ymm2, ymm1, ymm0, 0x08
            0xf4,
        ];
        let low1 = 0x1111_1111_1111_1111_0000_0000_0000_0001_u128;
        let high1 = 0x2222_2222_2222_2222_0000_0000_0000_0002_u128;
        let low0 = 0x3333_3333_3333_3333_0000_0000_0000_0003_u128;
        let high0 = 0x4444_4444_4444_4444_0000_0000_0000_0004_u128;
        let result = run(
            &code,
            &[
                (0x1140, low1 as u64),
                (0x1148, (low1 >> 64) as u64),
                (0x1150, high1 as u64),
                (0x1158, (high1 >> 64) as u64),
                (0x1160, low0 as u64),
                (0x1168, (low0 >> 64) as u64),
                (0x1170, high0 as u64),
                (0x1178, (high0 >> 64) as u64),
            ],
        );
        assert_eq!(result.state.xmm[7], high1);
        assert_eq!(result.state.ymm_high[7], high0);
        assert_eq!(result.state.xmm[2], 0);
        assert_eq!(result.state.ymm_high[2], low1);
    }

    #[test]
    fn vex_256_bit_shuffle_float_applies_the_mask_per_128_bit_lane() {
        // mov rdi, 0x1000;
        // vmovdqu ymm8, [rdi+0x140]; vmovdqu ymm7, [rdi+0x160];
        // vshufps ymm7, ymm8, ymm7, 0x88;  // per lane: [left.d0, right.d2, left.d0, right.d2]
        // hlt
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0xc5, 0x7e, 0x6f, 0x87, 0x40, 0x01, 0, 0, // vmovdqu ymm8, [rdi+0x140]
            0xc5, 0xfe, 0x6f, 0xbf, 0x60, 0x01, 0, 0, // vmovdqu ymm7, [rdi+0x160]
            0xc5, 0xbc, 0xc6, 0xff, 0x88, // vshufps ymm7, ymm8, ymm7, 0x88
            0xf4,
        ];
        let left_low = 0x4444_4444_3333_3333_2222_2222_1111_1111_u128;
        let left_high = 0x8888_8888_7777_7777_6666_6666_5555_5555_u128;
        let right_low = 0xdddd_dddd_cccc_cccc_bbbb_bbbb_aaaa_aaaa_u128;
        let right_high = 0x9999_9999_eeee_eeee_ffff_ffff_1234_5678_u128;
        let result = run(
            &code,
            &[
                (0x1140, left_low as u64),
                (0x1148, (left_low >> 64) as u64),
                (0x1150, left_high as u64),
                (0x1158, (left_high >> 64) as u64),
                (0x1160, right_low as u64),
                (0x1168, (right_low >> 64) as u64),
                (0x1170, right_high as u64),
                (0x1178, (right_high >> 64) as u64),
            ],
        );
        assert_eq!(
            result.state.xmm[7],
            0xcccc_cccc_aaaa_aaaa_3333_3333_1111_1111_u128
        );
        assert_eq!(
            result.state.ymm_high[7],
            0xeeee_eeee_1234_5678_7777_7777_5555_5555_u128
        );
    }

    #[test]
    fn cmp_ax_immediate_uses_sixteen_bit_width() {
        // mov rax, 0x1234567812340200; cmp ax, 0x100; hlt
        let greater = [
            0x48, 0xb8, 0x00, 0x02, 0x34, 0x12, 0x78, 0x56, 0x34, 0x12, 0x66, 0x3d, 0x00, 0x01,
            0xf4,
        ];
        let result = run(&greater, &[]);
        assert_eq!(result.state.rax(), 0x1234_5678_1234_0200);
        assert_eq!(result.state.rflags & flags::ZF, 0);
        assert_eq!(result.state.rflags & flags::CF, 0);

        // Same prefix and opcode with ax == 0x200 sets ZF.
        let equal = [
            0x48, 0xb8, 0x00, 0x02, 0x34, 0x12, 0x78, 0x56, 0x34, 0x12, 0x66, 0x3d, 0x00, 0x02,
            0xf4,
        ];
        let result = run(&equal, &[]);
        assert_ne!(result.state.rflags & flags::ZF, 0);

        // ax < imm16 sets CF and leaves the upper RAX bits untouched.
        let borrow = [
            0x48, 0xb8, 0x01, 0x00, 0x34, 0x12, 0x78, 0x56, 0x34, 0x12, 0x66, 0x3d, 0x02, 0x00,
            0xf4,
        ];
        let result = run(&borrow, &[]);
        assert_eq!(result.state.rax(), 0x1234_5678_1234_0001);
        assert_eq!(result.state.rflags & flags::ZF, 0);
        assert_ne!(result.state.rflags & flags::CF, 0);
    }

    #[test]
    fn vex_256_bit_dword_blend_maps_each_mask_bit_to_its_lane() {
        // mov rdi, 0x1000;
        // vmovdqu ymm5, [rdi+0x140]; vmovdqu ymm7, [rdi+0x160];
        // vpblendd ymm5, ymm5, ymm7, 0x92; hlt
        // 0x92 = 1001_0010 selects ymm7 for dwords 1, 4 and 7.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0xc5, 0xfe, 0x6f, 0xaf, 0x40, 0x01, 0, 0, // vmovdqu ymm5, [rdi+0x140]
            0xc5, 0xfe, 0x6f, 0xbf, 0x60, 0x01, 0, 0, // vmovdqu ymm7, [rdi+0x160]
            0xc4, 0xe3, 0x55, 0x02, 0xef, 0x92, // vpblendd ymm5, ymm5, ymm7, 0x92
            0xf4,
        ];
        let left_low = 0x4444_4444_3333_3333_2222_2222_1111_1111_u128;
        let left_high = 0x8888_8888_7777_7777_6666_6666_5555_5555_u128;
        let right_low = 0xdddd_dddd_cccc_cccc_bbbb_bbbb_aaaa_aaaa_u128;
        let right_high = 0x9999_9999_eeee_eeee_ffff_ffff_1234_5678_u128;
        let result = run(
            &code,
            &[
                (0x1140, left_low as u64),
                (0x1148, (left_low >> 64) as u64),
                (0x1150, left_high as u64),
                (0x1158, (left_high >> 64) as u64),
                (0x1160, right_low as u64),
                (0x1168, (right_low >> 64) as u64),
                (0x1170, right_high as u64),
                (0x1178, (right_high >> 64) as u64),
            ],
        );
        assert_eq!(
            result.state.xmm[5],
            0x4444_4444_3333_3333_bbbb_bbbb_1111_1111_u128
        );
        assert_eq!(
            result.state.ymm_high[5],
            0x9999_9999_7777_7777_6666_6666_1234_5678_u128
        );
    }

    #[test]
    fn vex_vpblendvb_selects_bytes_by_mask_sign_bits() {
        // mov rdi, 0x1100; vmovdqu xmm0,[rdi]; vmovdqu xmm1,[rdi+0x10];
        // vmovdqu xmm2,[rdi+0x20]; vpblendvb xmm3,xmm0,xmm1,xmm2;
        // vmovdqu [rdi+0x30],xmm3; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0, 0, 0, 0, 0, 0, 0xc5, 0xfa, 0x6f, 0x07, 0xc5, 0xfa, 0x6f,
            0x4f, 0x10, 0xc5, 0xfa, 0x6f, 0x57, 0x20, 0xc4, 0xe3, 0x79, 0x4c, 0xd9, 0x20, 0xc5,
            0xfa, 0x7f, 0x5f, 0x30, 0xf4,
        ];
        let (_result, image) = run_image(
            &code,
            &[
                (0x1100, 0x1010_1010_1010_1010),
                (0x1108, 0x1010_1010_1010_1010),
                (0x1110, 0x2020_2020_2020_2020),
                (0x1118, 0x2020_2020_2020_2020),
                (0x1120, 0x7f80_7f80_7f80_7f80),
                (0x1128, 0x7f80_7f80_7f80_7f80),
            ],
        );
        assert_eq!(
            image.arena.read(0x1130, 8).expect("blend result"),
            [0x20, 0x10, 0x20, 0x10, 0x20, 0x10, 0x20, 0x10]
        );
    }

    #[test]
    fn vex_packed_double_subtraction_and_conversion_use_both_lanes() {
        // mov rdi, 0x1100; vmovupd xmm0, [rdi]; vmovupd xmm1, [rdi+0x10];
        // vsubpd xmm2, xmm0, xmm1; vcvtpd2ps xmm3, xmm2;
        // vmovupd [rdi+0x20], xmm3; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x11, 0, 0, 0, 0, 0, 0, 0xc5, 0xf9, 0x10, 0x07, 0xc5, 0xf9, 0x10,
            0x4f, 0x10, 0xc5, 0xf9, 0x5c, 0xd1, 0xc5, 0xf9, 0x5a, 0xda, 0xc5, 0xf9, 0x11, 0x5f,
            0x20, 0xf4,
        ];
        let (_result, image) = run_image(
            &code,
            &[
                (0x1100, 1.5_f64.to_bits()),
                (0x1108, (-4.0_f64).to_bits()),
                (0x1110, 0.5_f64.to_bits()),
                (0x1118, (-1.0_f64).to_bits()),
                (0x1128, 0xdead_beef_u64),
            ],
        );
        assert_eq!(
            u64::from_le_bytes(
                image
                    .arena
                    .read(0x1120, 8)
                    .expect("result")
                    .try_into()
                    .expect("qword")
            ),
            0xc040_0000_3f80_0000
        );
        assert_eq!(
            u64::from_le_bytes(
                image
                    .arena
                    .read(0x1128, 8)
                    .expect("upper")
                    .try_into()
                    .expect("qword")
            ),
            0
        );
    }

    #[test]
    fn vex_move_mask_extracts_sign_bits_from_both_lanes() {
        // mov rdi, 0x1000; vmovdqu ymm0, [rdi+0x140];
        // vmovmskps eax, ymm0; vmovmskpd ecx, ymm0; hlt
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0xc5, 0xfe, 0x6f, 0x87, 0x40, 0x01, 0, 0, // vmovdqu ymm0, [rdi+0x140]
            0xc5, 0xfc, 0x50, 0xc0, // vmovmskps eax, ymm0
            0xc5, 0xfd, 0x50, 0xc8, // vmovmskpd ecx, ymm0
            0xf4,
        ];
        let low = 0x8000_0000_8000_0000_0000_0000_8000_0000_u128;
        let high = 0x8000_0000_0000_0000_8000_0000_0000_0000_u128;
        let result = run(
            &code,
            &[
                (0x1140, low as u64),
                (0x1148, (low >> 64) as u64),
                (0x1150, high as u64),
                (0x1158, (high >> 64) as u64),
            ],
        );
        assert_eq!(result.state.rax(), 0xad);
        assert_eq!(result.state.registers[GuestState::RCX], 0xe);
    }

    #[test]
    fn vex_extract_dword_uses_the_vex_b_extension() {
        // mov rdi, 0x1000; vmovdqu xmm0, [rdi+0x140];
        // vpextrd r11d, xmm0, 2; hlt. The destination is r11d, so a decoder that drops
        // VEX.B writes ebx instead and leaves r11d stale.
        let code = [
            0x48, 0xbf, 0x00, 0x10, 0, 0, 0, 0, 0, 0, // mov rdi, 0x1000
            0xc5, 0xfa, 0x6f, 0x87, 0x40, 0x01, 0, 0, // vmovdqu xmm0, [rdi+0x140]
            0xc4, 0xc3, 0x79, 0x16, 0xc3, 0x02, // vpextrd r11d, xmm0, 2
            0xf4,
        ];
        let result = run(
            &code,
            &[
                (0x1140, 0x1122_3344_5566_7788),
                (0x1148, 0x99aa_bbcc_ddee_ff00),
            ],
        );
        assert_eq!(result.state.registers[GuestState::R11], 0xddee_ff00);
        assert_eq!(result.state.registers[GuestState::RBX], 0);
    }

    #[test]
    fn vex_rip_relative_address_includes_the_following_immediate() {
        // vpxor xmm0,xmm0,xmm0; vshufps xmm0,xmm0,[rip+0xf3],0x40;
        // vpextrd eax,xmm0,2; hlt. The memory operand is at 0x1100, not 0x10ff.
        let code = [
            0xc5, 0xf9, 0xef, 0xc0, 0xc5, 0xf8, 0xc6, 0x05, 0xf3, 0x00, 0x00, 0x00, 0x40, 0xc4,
            0xe3, 0x79, 0x16, 0xc0, 0x02, 0xf4,
        ];
        let result = run(&code, &[(0x1100, pair(2.0, 3.0))]);
        assert_eq!(result.state.rax() as u32, 2.0_f32.to_bits());
    }

    #[test]
    fn cached_image_memory_invalidates_on_a_successful_write() {
        let bytes = synthetic(&[0x90, 0xf4], &[]);
        let mut image = arcane_loader::load(&bytes).expect("load");
        let entry = image.entry;
        let mut memory = CachedImageMemory::new(&mut image);
        let mut before = [0_u8; 1];
        memory.fetch(entry, &mut before).expect("first fetch");
        assert_eq!(before, [0x90]);

        memory.write(entry, &[0xcc]).expect("write");
        let mut after = [0_u8; 1];
        memory.fetch(entry, &mut after).expect("second fetch");
        assert_eq!(after, [0xcc], "the cached window must not survive a write");
    }

    #[test]
    fn a_guest_store_invalidates_the_window_before_the_next_instruction() {
        // mov byte ptr [rip+0], 0xcc; nop; hlt. The store changes the nop to INT3 after the
        // first 64-byte window was fetched. If the window survives the store, the interpreter
        // executes nop and reaches hlt instead of reporting a breakpoint at the changed byte.
        let code = [0xc6, 0x05, 0, 0, 0, 0, 0xcc, 0x90, 0xf4];
        let bytes = synthetic(&code, &[]);
        let mut image = arcane_loader::load(&bytes).expect("load");
        let entry = image.entry;
        let mut interpreter = Interpreter::new();
        let error = interpreter
            .run(&mut image)
            .expect_err("the changed instruction must fault");
        match error {
            CpuError::Breakpoint { rip, .. } => assert_eq!(rip, entry + 7),
            other => panic!("expected a breakpoint at the changed byte, got {other:?}"),
        }
    }

    #[test]
    fn cached_image_memory_falls_back_to_an_exact_fetch_at_a_segment_boundary() {
        let mut bytes = synthetic(&[0x90, 0xf4], &[]);
        // End the loadable segment on a host page boundary (0x4000) so priming at entry succeeds,
        // while a 64-byte read at its last byte really crosses the committed reservation. The
        // default synthetic helper ends at 0x1200, inside a committed page, and would never
        // exercise the fallback.
        put(&mut bytes, 0x40 + 32, &2_u64.to_le_bytes());
        put(&mut bytes, 0x40 + 40, &0x3000_u64.to_le_bytes());
        let mut image = arcane_loader::load(&bytes).expect("load");
        let entry = image.entry;
        let mut memory = CachedImageMemory::new(&mut image);
        let mut first = [0_u8; 1];
        memory.fetch(entry, &mut first).expect("prime the window");
        assert!(
            memory.window.borrow().is_some(),
            "the boundary test must start with a primed window"
        );
        memory.write(entry, &[0x90]).expect("invalidate the window");
        let mut last = [0_u8; 1];
        memory
            .fetch(entry + 0x2fff, &mut last)
            .expect("the exact width still fits at the boundary");
        assert_eq!(last, [0]);
        assert!(
            memory.window.borrow().is_none(),
            "the wide read must miss and the exact fallback must not be cached"
        );
    }

    #[test]
    #[ignore]
    fn benchmark_image_fetch_window() {
        use std::time::Instant;

        const LOOPS: u32 = 10_000_000;
        let mut code = vec![0xb9]; // mov ecx, LOOPS
        code.extend_from_slice(&LOOPS.to_le_bytes());
        code.extend_from_slice(&[0xff, 0xc9, 0x75, 0xfc, 0xf4]); // dec ecx; jnz loop; hlt
        let bytes = synthetic(&code, &[]);
        let expected = 20_000_002_u64;

        let measure = |cached: bool| -> std::time::Duration {
            let mut image = arcane_loader::load(&bytes).expect("load");
            let mut interpreter = Interpreter::new().with_instruction_limit(expected + 1_000);
            let started = Instant::now();
            let run = if cached {
                interpreter.run(&mut image).expect("cached run")
            } else {
                let entry = image.entry;
                interpreter
                    .execute(&mut ImageMemory(&mut image), entry)
                    .expect("uncached run")
            };
            let elapsed = started.elapsed();
            assert_eq!(run.instructions, expected);
            elapsed
        };
        // Warm both code paths before recording, then alternate their order so a frequency or
        // predictor warm-up cannot systematically favor the second run.
        let _ = measure(false);
        let _ = measure(true);
        let mut uncached_runs = Vec::new();
        let mut cached_runs = Vec::new();
        for pair in 0..5 {
            if pair % 2 == 0 {
                uncached_runs.push(measure(false));
                cached_runs.push(measure(true));
            } else {
                cached_runs.push(measure(true));
                uncached_runs.push(measure(false));
            }
        }
        let median = |mut runs: Vec<std::time::Duration>| {
            runs.sort();
            runs[runs.len() / 2]
        };
        let uncached = median(uncached_runs);
        let cached = median(cached_runs);
        let ns_per_instruction =
            |elapsed: std::time::Duration| elapsed.as_nanos() as f64 / expected as f64;
        println!(
            "image fetch benchmark: instructions={expected} pairs=5 uncached_median={uncached:?} ({:.2} ns/inst) cached_median={cached:?} ({:.2} ns/inst) change={:.1}%",
            ns_per_instruction(uncached),
            ns_per_instruction(cached),
            (uncached.as_secs_f64() - cached.as_secs_f64()) / uncached.as_secs_f64() * 100.0
        );
    }

    #[test]
    fn clzero_clears_the_cache_line_containing_rax() {
        // mov rax, 0x1130; clzero; hlt
        let code = [
            0x48, 0xb8, 0x30, 0x11, 0, 0, 0, 0, 0, 0, 0x0f, 0x01, 0xfc, 0xf4,
        ];
        let data: Vec<(usize, u64)> = (0..16)
            .map(|index| (0x1100 + index * 8, 0x0101_0101_0101_0101))
            .collect();
        let (result, image) = run_image(&code, &data);
        assert_eq!(result.state.rax(), 0x1130);
        assert_eq!(result.state.rip, 0x100d);
        assert_eq!(
            image.arena.read(0x1100, 0x40).expect("cleared line"),
            vec![0_u8; 0x40]
        );
        assert_eq!(
            image.arena.read(0x1140, 0x40).expect("next line"),
            vec![1_u8; 0x40]
        );
    }
}
