//! Host dispatch for the Xbox imports the loader bound.
//!
//! [`crate::imports::bind`] gives every resolved import one 16-byte stub token in a read-only
//! guest page and stores that token in the image's IAT slot. This module turns those tokens into
//! real host calls: each bound token is registered with the interpreter, which pops the return
//! address and hands the call to a [`GdkImport`] handler.
//!
//! The handler sees the guest register file and the same [`Memory`] the interpreter is executing
//! against, so out-parameters are written through the guest's own protections. The x64 Microsoft
//! calling convention is used: `RCX`, `RDX`, `R8` and `R9` carry the first four arguments, later
//! ones sit after the 32-byte shadow space, and the result returns in `RAX`.
//!
//! A handler is registered for a [`ImportStatus::Bound`] token or an explicitly classified
//! [`ImportStatus::Partial`] token; the latter exposes only its documented subset and never counts
//! as resolved. An unresolved import keeps its zero slot, so a guest call to it faults instead of
//! reaching an unrelated function. A bound export with no implementation fails explicitly
//! ([`CpuError::Host`]) with the module, function and reason; it never returns a silent success.

use crate::gdk::{self, Gdk, GdkStatus};
use crate::imports::{BindingKind, ImportReport, ImportStatus};
use crate::loader::LoadedXbox;
use crate::threads::ThreadMemory;
use crate::tls::TlsRegistry;
use arcane_cpu::{CpuError, GuestState, HostCall, Interpreter, Memory};
use arcane_mem::{Protection, Region, RegionKind};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Dynamic host-call tokens live above guest addresses and below no host pointer. The
/// interpreter checks this map before fetching an instruction, so a token need not be mapped.
const DYNAMIC_TOKEN_BASE: u64 = 0xe1fb_0000_0000_0000;
/// Dynamic exports with a real implementation. Modules are the API-set spellings the title
/// requests; `kernel32` is included as the conventional alias.
const DYNAMIC_MODULES: [&str; 3] = [
    "api-ms-win-core-synch-l1-2-0.dll",
    "api-ms-win-core-synch-l1-1-0.dll",
    "kernel32.dll",
];
const CONDITION_EXPORTS: [&str; 4] = [
    "InitializeConditionVariable",
    "SleepConditionVariableCS",
    "WakeConditionVariable",
    "WakeAllConditionVariable",
];
/// Vectored exception handlers and software exception raising. `RaiseException` builds a console
/// `EXCEPTION_RECORD` and a `CONTEXT` in guest memory and calls each registered handler in order
/// on the raising thread; a handler returns -1 (`EXCEPTION_CONTINUE_EXECUTION`) to resume from
/// the possibly edited context or 0 (`EXCEPTION_CONTINUE_SEARCH`) to let the next handler run.
const EXCEPTION_EXPORTS: [&str; 3] = [
    "AddVectoredExceptionHandler",
    "RemoveVectoredExceptionHandler",
    "RaiseException",
];
/// `EXCEPTION_MAXIMUM_PARAMETERS`: the number of `ExceptionInformation` slots in a record.
const EXCEPTION_MAXIMUM_PARAMETERS: usize = 15;
/// Upper bound on one vectored handler's guest instructions; a handler that never returns stops
/// the run instead of hanging its guest thread.
const VECTORED_HANDLER_INSTRUCTION_LIMIT: u64 = 100_000_000;

/// Registers that carry the first four Microsoft x64 arguments: RCX, RDX, R8, R9.
pub const ARGUMENT_REGISTERS: [usize; 4] = [1, 2, 8, 9];
/// The shadow space between the return address and the fifth argument.
pub const SHADOW_SPACE: u64 = 0x20;

/// The comparator gets its own guest stack so a qsort call never overwrites the caller's live
/// frame. One MiB is enough for ordinary CRT comparators and any guest helpers they call, while
/// still being a bounded temporary allocation.
const QSORT_STACK_BYTES: u64 = 0x10_0000;
/// A malformed comparator must not consume the whole run. Each comparison is a bounded nested
/// guest execution; the total comparison count is bounded separately.
const QSORT_COMPARE_LIMIT: u64 = 10_000_000;
const QSORT_MAX_COMPARISONS: u64 = 50_000_000;
const QSORT_MAX_ELEMENTS: u64 = 16_777_216;
const QSORT_MAX_ELEMENT_BYTES: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchEntry {
    pub module: String,
    pub function: String,
    /// The guest stub token, when the import was bound.
    pub token: Option<u64>,
    /// Whether a host handler was installed for the token.
    pub registered: bool,
    /// Why the import has no handler, when it does not.
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DispatchReport {
    pub entries: Vec<DispatchEntry>,
    pub registered: usize,
    /// Imports bound to a real support-image export. They need no host handler: the guest runs
    /// the DLL's own code, so they are neither registered nor skipped.
    pub guest_exports: usize,
    /// Unresolved imports installed as explicit diagnostic probes.
    pub probes: usize,
    pub skipped: usize,
}

impl DispatchReport {
    /// Every bound import reached a host handler.
    pub fn all_registered(&self) -> bool {
        self.skipped == 0
    }

    pub fn render(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "dispatch: {} handler(s) registered, {} import(s) bound to shipped-DLL code, {} import(s) without a handler",
            self.registered, self.guest_exports, self.skipped
        );
        if self.probes > 0 {
            let _ = writeln!(out, "  {} diagnostic probe(s)", self.probes);
        }
        for entry in &self.entries {
            match entry.token {
                Some(token) if entry.registered => {
                    let _ = writeln!(
                        out,
                        "  {}!{} token 0x{:x} -> host handler",
                        entry.module, entry.function, token
                    );
                }
                Some(token) if entry.detail.starts_with("guest export") => {
                    let _ = writeln!(
                        out,
                        "  {}!{} token 0x{:x} -> guest export (DLL code, no host handler)",
                        entry.module, entry.function, token
                    );
                }
                Some(token) => {
                    let _ = writeln!(
                        out,
                        "  {}!{} token 0x{:x} -> no handler ({})",
                        entry.module, entry.function, token, entry.detail
                    );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "  {}!{} -> skipped ({})",
                        entry.module, entry.function, entry.detail
                    );
                }
            }
        }
        out
    }
}

/// The host side of one bound import token.
struct GdkImport {
    module: String,
    function: String,
    gdk: Arc<Mutex<Gdk>>,
    runtime: Option<Arc<ThreadRuntime>>,
    routes: Arc<Vec<Route>>,
}

/// A diagnostic token for an unresolved import. It never returns a value: reaching it stops the
/// guest with the import's identity and the guest return address, which is more useful than a
/// silent zero and cannot be mistaken for a working binding.
struct ProbeImport {
    module: String,
    function: String,
}

impl fmt::Debug for ProbeImport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProbeImport")
            .field("module", &self.module)
            .field("function", &self.function)
            .finish()
    }
}

impl HostCall for ProbeImport {
    fn call(&mut self, token: u64, _state: &mut GuestState) -> Result<(), CpuError> {
        Err(CpuError::Host(format!(
            "unresolved import {}!{} (probe token 0x{token:x})",
            self.module, self.function
        )))
    }

    fn call_with_memory(
        &mut self,
        token: u64,
        state: &mut GuestState,
        memory: &mut dyn Memory,
    ) -> Result<(), CpuError> {
        let count = argument_count(&self.module, &self.function).min(8);
        let mut arguments = [0_u64; 8];
        for (index, slot) in arguments.iter_mut().take(count).enumerate() {
            *slot = read_argument(memory, state, index)?;
        }
        let mut detail = String::new();
        if gdk::normalize_module(&self.module) == "xcrdapi"
            && self.function == "DStorageGetFactory"
            && arguments[0] != 0
        {
            // The first argument is a REFIID. Capturing it turns the next unresolved-probe run
            // into evidence for the factory interface instead of requiring a guessed vtable.
            let mut guid = [0_u8; 16];
            if memory.read(arguments[0], &mut guid).is_ok() {
                detail = format!(" riid={}", gdk::guid_text(&guid));
            }
        }
        if self.function == "__stdio_common_vsscanf" {
            let preview = |pointer: u64| {
                if pointer == 0 {
                    return String::new();
                }
                let mut bytes = Vec::new();
                for index in 0..256_u64 {
                    let mut byte = [0_u8; 1];
                    if memory.read(pointer + index, &mut byte).is_err() || byte[0] == 0 {
                        break;
                    }
                    bytes.push(byte[0]);
                }
                String::from_utf8_lossy(&bytes).into_owned()
            };
            detail = format!(
                " buffer={:?} format={:?}",
                preview(arguments[1]),
                preview(arguments[3])
            );
        }
        if self.function == "GetFileAttributesW" && arguments[0] != 0 {
            let mut path = String::new();
            for index in 0..2048_u64 {
                let mut unit = [0_u8; 2];
                if memory.read(arguments[0] + index * 2, &mut unit).is_err() {
                    break;
                }
                let unit = u16::from_le_bytes(unit);
                if unit == 0 {
                    break;
                }
                path.push(char::from_u32(u32::from(unit)).unwrap_or('\u{fffd}'));
            }
            detail = format!(" path={path:?}");
        }
        Err(CpuError::Host(format!(
            "unresolved import {}!{} (probe token 0x{token:x}, guest return 0x{:x}) args={:x?}{detail}",
            self.module,
            self.function,
            state.rip,
            &arguments[..count]
        )))
    }
}

impl fmt::Debug for GdkImport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GdkImport")
            .field("module", &self.module)
            .field("function", &self.function)
            .finish_non_exhaustive()
    }
}

impl HostCall for GdkImport {
    fn call(&mut self, token: u64, _state: &mut GuestState) -> Result<(), CpuError> {
        Err(CpuError::Host(format!(
            "{}!{} (token 0x{token:x}) needs guest memory to run",
            self.module, self.function
        )))
    }

    fn call_with_memory(
        &mut self,
        token: u64,
        state: &mut GuestState,
        memory: &mut dyn Memory,
    ) -> Result<(), CpuError> {
        if let Some(runtime) = &self.runtime {
            if let Some(error) = runtime.fatal_error() {
                return Err(CpuError::Host(format!("guest thread failed: {error}")));
            }
        }
        if trace_enabled() {
            eprintln!("[CALL] {}!{}", self.module, self.function);
            if gdk::normalize_module(&self.module) == "xcrdapi"
                && self.function == "DStorageUnsupported"
            {
                let slot = token.saturating_sub(gdk::DSTORAGE_TOKEN_BASE) / 0x10;
                eprintln!("[DSTORAGE] unverified vtable slot {slot}");
            }
        }
        if gdk::normalize_module(&self.module) == "d3d12_xs"
            && self.function == "D3D12DeviceUnsupported"
        {
            let slot = token.saturating_sub(gdk::D3D12_TOKEN_BASE) / 0x10;
            if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                eprintln!(
                    "[D3D12] unverified device vtable slot {slot} token=0x{token:x} guest_return=0x{:x}",
                    state.rip
                );
            }
            if let Ok(mut gdk) = self.gdk.lock() {
                gdk.note_device_unsupported(usize::try_from(slot).unwrap_or(usize::MAX));
            }
        }
        if gdk::normalize_module(&self.module) == "d3d12_xs"
            && self.function == "D3D12CommandListUnsupported"
        {
            let slot = gdk::d3d12_command_list_slot(token);
            if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                eprintln!(
                    "[D3D12] unverified command-list vtable slot {slot} token=0x{token:x} guest_return=0x{:x}",
                    state.rip
                );
            }
            if let Ok(mut gdk) = self.gdk.lock() {
                gdk.note_command_list_unsupported(slot);
            }
        }
        if gdk::normalize_module(&self.module) == "d3d12_xs"
            && self.function == "D3D12CommandQueueUnsupported"
        {
            let slot = gdk::d3d12_queue_slot(token);
            if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                eprintln!(
                    "[D3D12] unverified queue vtable slot {slot} token=0x{token:x} guest_return=0x{:x}",
                    state.rip
                );
            }
            if let Ok(mut gdk) = self.gdk.lock() {
                gdk.note_queue_unsupported(slot);
            }
        }
        // Console D3D12 methods such as CreateCommittedResource3 take up to eleven
        // arguments including `this`; keep enough slots for all named host signatures.
        const MAX_HOST_ARGUMENTS: usize = 16;
        let count = argument_count(&self.module, &self.function).min(MAX_HOST_ARGUMENTS);
        let mut arguments = [0_u64; MAX_HOST_ARGUMENTS];
        for (index, slot) in arguments.iter_mut().take(count).enumerate() {
            *slot = read_argument(memory, state, index)?;
        }
        if trace_enabled()
            && gdk::normalize_module(&self.module) == "xcrdapi"
            && self.function == "DStorageUnsupported"
            && token.saturating_sub(gdk::DSTORAGE_TOKEN_BASE) / 0x10 == 4
            && count >= 4
        {
            let mut detail = [0_u8; 32];
            if memory.read(arguments[1], &mut detail).is_ok() {
                eprintln!("[DSTORAGE] slot4 arg1={detail:x?}");
            }
            let mut iid = [0_u8; 16];
            if memory.read(arguments[2], &mut iid).is_ok() {
                eprintln!(
                    "[DSTORAGE] slot4 iid={} out=0x{:x}",
                    gdk::guid_text(&iid),
                    arguments[3]
                );
            }
        }
        if trace_enabled() && gdk::normalize_module(&self.module) == "xgameruntime" {
            eprintln!(
                "[CALLARGS] {}!{} {:x?}",
                self.module,
                self.function,
                &arguments[..count.min(8)]
            );
        }
        if trace_enabled()
            && matches!(
                self.function.as_str(),
                "Sleep" | "WaitForSingleObject" | "WaitForSingleObjectEx"
            )
        {
            eprintln!(
                "[WAIT] tid={} rip=0x{:x} {}!{} {:x?}",
                crate::windows::current_thread_id(),
                state.rip,
                self.module,
                self.function,
                &arguments[..count.min(8)]
            );
        }
        if self.function == "RtlCaptureContext" {
            return capture_context(state, memory, arguments[0]);
        }
        if matches!(self.function.as_str(), "_initterm" | "_initterm_e") {
            return self.initterm(state, memory, &arguments[..count]);
        }
        if self.function == "qsort" && crate::windows::is_module(&self.module) {
            return self.qsort(state, memory, &arguments[..count]);
        }
        if CONDITION_EXPORTS.contains(&self.function.as_str()) {
            return self.condition_call(state, memory, &arguments[..count]);
        }
        if EXCEPTION_EXPORTS.contains(&self.function.as_str()) {
            return self.exception_call(state, memory, &arguments[..count]);
        }
        if let Some(result) = crt_math(&self.function, state) {
            return result;
        }
        if let Some(result) = crt_number(&self.function, state, memory, &arguments[..count]) {
            return result;
        }
        if let Some(runtime) = &self.runtime {
            if is_thread_export(&self.module, &self.function) {
                let value = runtime.call(&self.function, &arguments[..count], memory, &self.gdk)?;
                state.registers[GuestState::RAX] = value;
                if let Ok(mut gdk) = self.gdk.lock() {
                    gdk.record(
                        &self.module,
                        &self.function,
                        thread_call_status(&self.function, value),
                    );
                }
                return Ok(());
            }
        }
        // A lock owned by another guest thread must wait without holding the shared GDK mutex;
        // otherwise the owner could never run `LeaveCriticalSection`. Retrying is equivalent to
        // blocking for these exports because a contended attempt has no guest-visible effect. Only
        // the lock exports can legitimately contend; every other export keeps the old behaviour.
        let waitable = matches!(
            self.function.as_str(),
            "EnterCriticalSection" | "AcquireSRWLockExclusive" | "AcquireSRWLockShared"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let call = loop {
            let call = {
                let mut gdk = self.gdk.lock().map_err(|_| {
                    CpuError::Host(format!(
                        "the GDK state for {}!{} is poisoned",
                        self.module, self.function
                    ))
                })?;
                #[cfg(target_os = "macos")]
                gdk::set_current_guest_bases(state.gs_base, state.fs_base);
                gdk.call(memory, &self.module, &self.function, &arguments[..count])
                    .map_err(|error| {
                        CpuError::Host(format!("{}!{}: {error}", self.module, self.function))
                    })?
            };
            if call.status != GdkStatus::Contended || !waitable {
                break call;
            }
            if Instant::now() >= deadline {
                return Err(CpuError::Host(format!(
                    "{}!{} stayed contended for 10 seconds",
                    self.module, self.function
                )));
            }
            std::thread::sleep(Duration::from_micros(200));
        };
        match call.status {
            GdkStatus::Success
            | GdkStatus::InvalidParameter
            | GdkStatus::OutOfMemory
            | GdkStatus::Failure => {
                state.registers[GuestState::RAX] = call.value;
                Ok(())
            }
            GdkStatus::Contended => Err(CpuError::Host(format!(
                "{}!{} reported contention and is not a waitable lock export",
                self.module, self.function
            ))),
            GdkStatus::NotSupported(reason) | GdkStatus::NotImplemented(reason) => {
                Err(CpuError::Host(format!(
                    "{}!{} is not implemented: {reason}",
                    self.module, self.function
                )))
            }
        }
    }
}

impl GdkImport {
    /// Runs a CRT initializer table. Windows passes two pointers to an array of function
    /// pointers; each non-null initializer runs on the guest stack, and `_initterm_e` returns the
    /// first non-zero callback result. The table and the stack are guest memory and are validated
    /// before use; malformed tables stop execution instead of walking arbitrary memory.
    fn initterm(
        &self,
        state: &mut GuestState,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(), CpuError> {
        const MAX_INITIALIZERS: u64 = 4096;
        // A single static initializer can legitimately decode a large embedded table (the
        // arithmetic decoder below is instruction dense), so this guard is deliberately well
        // above normal initialization cost while still bounding a runaway guest loop.
        const INITIALIZER_LIMIT: u64 = 500_000_000;
        let begin = arguments.first().copied().unwrap_or(0);
        let end = arguments.get(1).copied().unwrap_or(0);
        if end < begin || (end - begin) % 8 != 0 {
            return Err(CpuError::Host(format!(
                "{}: initializer table 0x{begin:x}..0x{end:x} is not an aligned pointer array",
                self.function
            )));
        }
        let count = (end - begin) / 8;
        if trace_enabled() {
            eprintln!(
                "[CRT] {} begin=0x{:x} end=0x{:x} count={}",
                self.function, begin, end, count
            );
        }
        if count > MAX_INITIALIZERS {
            return Err(CpuError::Host(format!(
                "{}: initializer table has {count} entries",
                self.function
            )));
        }
        let shared = memory.shared_space().ok_or_else(|| {
            CpuError::Host(format!(
                "{} needs a shared guest space for its initializer stack",
                self.function
            ))
        })?;
        let sentinel = shared
            .with(|space| {
                space.allocate(
                    arcane_mem::GUEST_PAGE,
                    arcane_mem::GUEST_PAGE,
                    Protection::ReadWrite,
                    RegionKind::Stub,
                    "crt initializer return",
                )
            })
            .map_err(|error| CpuError::Host(format!("cannot lock the guest space: {error}")))?
            .map_err(|error| {
                CpuError::Host(format!("cannot allocate a CRT return page: {error}"))
            })?;
        let prepared = shared.with(|space| -> Result<(), String> {
            space
                .write(sentinel.start, &[0xf4])
                .map_err(|error| error.to_string())?;
            space
                .protect(sentinel.start, sentinel.len, Protection::ReadExecute)
                .map_err(|error| error.to_string())
        });
        if let Err(error) = prepared {
            let _ = shared.with(|space| space.unmap(sentinel.start));
            return Err(CpuError::Host(format!(
                "{}: cannot prepare the return page: {error}",
                self.function
            )));
        }

        let mut outcome = Ok(());
        let mut result_code = 0_u32;
        // The callback table is one CRT run, not a new process per initializer. Build the
        // interpreter and its large host-route table once, then reset the per-callback guest
        // bases before each entry. `execute_state` already resets registers, the instruction
        // budget and the last-state snapshot for every call.
        let mut interpreter = Interpreter::new().with_instruction_limit(INITIALIZER_LIMIT);
        register_routes(
            &mut interpreter,
            &self.routes,
            &self.gdk,
            self.runtime.as_ref(),
        );
        for index in 0..count {
            let pointer_address = begin + index * 8;
            let mut raw = [0_u8; 8];
            if let Err(error) = memory.read(pointer_address, &mut raw) {
                outcome = Err(CpuError::Host(format!(
                    "{}: cannot read initializer {} at 0x{pointer_address:x}: {error}",
                    self.function, index
                )));
                break;
            }
            let callback = u64::from_le_bytes(raw);
            if callback == 0 {
                continue;
            }
            if trace_enabled() {
                eprintln!(
                    "[CRT] {} #{} callback=0x{:x}",
                    self.function, index, callback
                );
            }
            // `execute_state` pops the host stub's return address before entering this handler,
            // so RSP here is either 0 or 8 modulo 16 depending on how the host stub was reached.
            // A nested guest call must enter the initializer at RSP % 16 == 8, exactly as a real
            // `call` would. Choose the slot below the current stack that satisfies that contract;
            // both choices preserve the caller's live frame.
            let return_slot = match initializer_return_slot(state.rsp()) {
                Ok(slot) => slot,
                Err(error) => {
                    outcome = Err(error);
                    break;
                }
            };
            if let Err(error) = memory.write(return_slot, &sentinel.start.to_le_bytes()) {
                outcome = Err(CpuError::Host(format!(
                    "{}: cannot write the return address at 0x{return_slot:x}: {error}",
                    self.function
                )));
                break;
            }
            let mut child = GuestState::at(callback);
            child.registers[GuestState::RSP] = return_slot;
            child.gs_base = state.gs_base;
            // A fresh interpreter used to start with a zero FS base and the caller's GS base for
            // every entry. Reset both explicitly so a callback that writes either base cannot
            // leak that change into the next initializer.
            interpreter.set_gs_base(state.gs_base);
            interpreter.set_fs_base(0);
            match interpreter.execute_state(memory, child) {
                Ok(run) => {
                    let result = run.state.rax() as u32;
                    if self.function == "_initterm_e" && result != 0 {
                        result_code = result;
                        break;
                    }
                }
                Err(error) => {
                    // Preserve a guest breakpoint's RIP and register snapshot; a `Host` string
                    // would erase the state the breakpoint diagnostic reports.
                    outcome = Err(error.with_context(|| {
                        format!("{}: initializer 0x{callback:x} stopped", self.function)
                    }));
                    break;
                }
            }
        }
        let _ = shared.with(|space| space.unmap(sentinel.start));
        outcome?;
        if trace_enabled() {
            eprintln!("[CRT] {} completed result={}", self.function, result_code);
        }
        if self.function == "_initterm_e" {
            state.registers[GuestState::RAX] = u64::from(result_code);
        }
        Ok(())
    }

    fn condition_call(
        &self,
        state: &mut GuestState,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(), CpuError> {
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            CpuError::Host(format!(
                "{}!{} needs the guest thread runtime",
                self.module, self.function
            ))
        })?;
        let address = arguments.first().copied().unwrap_or(0);
        let value = match self.function.as_str() {
            "InitializeConditionVariable" => {
                if address == 0 {
                    crate::windows::set_last_error(87);
                    0
                } else {
                    1
                }
            }
            "WakeConditionVariable" => runtime.wake_condition(address, false)?,
            "WakeAllConditionVariable" => runtime.wake_condition(address, true)?,
            "SleepConditionVariableCS" => {
                let critical_section = arguments.get(1).copied().unwrap_or(0);
                let timeout = arguments.get(2).copied().unwrap_or(INFINITE) as u32;
                if trace_enabled() {
                    // x64 register order: RAX, RCX, RDX, RBX, RSP, ...
                    let guard_pointer = state.registers[3];
                    let mut guard = [0_u8; 4];
                    let guard_value = memory
                        .read(guard_pointer, &mut guard)
                        .map(|()| i32::from_le_bytes(guard))
                        .unwrap_or(i32::MIN);
                    eprintln!(
                        "[CV] call return=0x{:x} cv=0x{:x} cs=0x{:x} timeout={} rbx=0x{:x} guard={}",
                        state.rip, address, critical_section, timeout, guard_pointer, guard_value
                    );
                }
                runtime.sleep_condition_cs(address, critical_section, timeout, memory, &self.gdk)?
            }
            other => {
                return Err(CpuError::Host(format!(
                    "{}!{other} is not a condition-variable export",
                    self.module
                )));
            }
        };
        state.registers[GuestState::RAX] = value;
        Ok(())
    }

    fn exception_call(
        &self,
        state: &mut GuestState,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(), CpuError> {
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            CpuError::Host(format!(
                "{}!{} needs the guest thread runtime",
                self.module, self.function
            ))
        })?;
        match self.function.as_str() {
            "AddVectoredExceptionHandler" => {
                let first = arguments.first().copied().unwrap_or(0) as u32 != 0;
                let handler = arguments.get(1).copied().unwrap_or(0);
                let value = if handler == 0 {
                    crate::windows::set_last_error(87);
                    0
                } else {
                    runtime.add_vectored_handler(first, handler)?
                };
                state.registers[GuestState::RAX] = value;
                Ok(())
            }
            "RemoveVectoredExceptionHandler" => {
                let handle = arguments.first().copied().unwrap_or(0);
                let removed = runtime.remove_vectored_handler(handle)?;
                state.registers[GuestState::RAX] = u64::from(removed);
                Ok(())
            }
            "RaiseException" => {
                let code = arguments.first().copied().unwrap_or(0) as u32;
                let flags = arguments.get(1).copied().unwrap_or(0) as u32;
                let count = arguments.get(2).copied().unwrap_or(0) as u32;
                let parameters = arguments.get(3).copied().unwrap_or(0);
                self.raise_exception(state, memory, runtime, code, flags, count, parameters)
            }
            other => Err(CpuError::Host(format!(
                "{}!{other} is not an exception export",
                self.module
            ))),
        }
    }

    /// `RaiseException(code, flags, count, lpArguments)`.
    ///
    /// Builds an `EXCEPTION_POINTERS` block in a temporary guest page: `EXCEPTION_POINTERS` at
    /// +0x00, the console `EXCEPTION_RECORD` at +0x20 and a `CONTEXT` captured from the raising
    /// thread at +0x100. Every registered vectored handler is called in order with
    /// `RCX = EXCEPTION_POINTERS*`. The first handler that returns -1
    /// (`EXCEPTION_CONTINUE_EXECUTION`) resumes the guest from the context, so a handler can
    /// edit registers; a handler returning 0 (`EXCEPTION_CONTINUE_SEARCH`) passes the exception
    /// to the next one. An exception that no handler continues stops the run with its code and
    /// raising address instead of being silently ignored.
    #[allow(clippy::too_many_arguments)]
    fn raise_exception(
        &self,
        state: &mut GuestState,
        memory: &mut dyn Memory,
        runtime: &Arc<ThreadRuntime>,
        code: u32,
        flags: u32,
        count: u32,
        parameters: u64,
    ) -> Result<(), CpuError> {
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        if count > EXCEPTION_MAXIMUM_PARAMETERS {
            return Err(CpuError::Host(format!(
                "RaiseException: {count} parameters exceed EXCEPTION_MAXIMUM_PARAMETERS ({EXCEPTION_MAXIMUM_PARAMETERS})"
            )));
        }
        if count > 0 && parameters == 0 {
            return Err(CpuError::Host(
                "RaiseException: a non-zero parameter count needs an argument array".to_owned(),
            ));
        }
        let handlers = runtime.vectored_handler_functions()?;
        let address = state.rip;
        if handlers.is_empty() {
            return Err(unhandled_guest_exception(code, flags, count, address, 0));
        }
        let mut parameter_bytes = [0_u8; EXCEPTION_MAXIMUM_PARAMETERS * 8];
        if count > 0 {
            memory
                .read(parameters, &mut parameter_bytes[..count * 8])
                .map_err(|_| {
                    CpuError::Host(format!(
                        "RaiseException: cannot read {count} parameter(s) at 0x{parameters:x}"
                    ))
                })?;
        }
        let shared = memory.shared_space().ok_or_else(|| {
            CpuError::Host("RaiseException needs a shared guest space for its records".to_owned())
        })?;
        let allocate = |label: &'static str| -> Result<arcane_mem::Region, CpuError> {
            shared
                .with(|space| {
                    space.allocate(
                        arcane_mem::GUEST_PAGE,
                        arcane_mem::GUEST_PAGE,
                        Protection::ReadWrite,
                        RegionKind::Stub,
                        label,
                    )
                })
                .map_err(|error| {
                    CpuError::Host(format!(
                        "RaiseException: cannot lock the guest space: {error}"
                    ))
                })?
                .map_err(|error| {
                    CpuError::Host(format!("RaiseException: cannot allocate {label}: {error}"))
                })
        };
        let data = allocate("vectored exception records")?;
        let sentinel = match allocate("vectored exception return") {
            Ok(region) => region,
            Err(error) => {
                let _ = shared.with(|space| space.unmap(data.start));
                return Err(error);
            }
        };
        let prepared = shared.with(|space| -> Result<(), String> {
            space
                .write(sentinel.start, &[0xf4])
                .map_err(|error| error.to_string())?;
            space
                .protect(sentinel.start, sentinel.len, Protection::ReadExecute)
                .map_err(|error| error.to_string())
        });
        if let Err(error) = prepared {
            let _ = shared.with(|space| {
                let _ = space.unmap(data.start);
                space.unmap(sentinel.start)
            });
            return Err(CpuError::Host(format!(
                "RaiseException: cannot prepare the return page: {error}"
            )));
        }
        let outcome = (|| -> Result<(), CpuError> {
            let record = data.start + 0x20;
            let context = data.start + 0x100;
            let mut pointers = [0_u8; 16];
            pointers[..8].copy_from_slice(&record.to_le_bytes());
            pointers[8..16].copy_from_slice(&context.to_le_bytes());
            memory.write(data.start, &pointers).map_err(|_| {
                CpuError::Host(format!(
                    "RaiseException: cannot write EXCEPTION_POINTERS at 0x{:x}",
                    data.start
                ))
            })?;
            let mut raw = [0_u8; 0x98];
            raw[0..4].copy_from_slice(&code.to_le_bytes());
            raw[4..8].copy_from_slice(&flags.to_le_bytes());
            raw[0x10..0x18].copy_from_slice(&address.to_le_bytes());
            raw[0x18..0x1c].copy_from_slice(&(count as u32).to_le_bytes());
            raw[0x20..0x20 + count * 8].copy_from_slice(&parameter_bytes[..count * 8]);
            memory.write(record, &raw).map_err(|_| {
                CpuError::Host(format!(
                    "RaiseException: cannot write EXCEPTION_RECORD at 0x{record:x}"
                ))
            })?;
            capture_context(state, memory, context)?;
            let return_slot = nested_return_slot(state.rsp(), "RaiseException")?;
            let mut interpreter = Interpreter::new()
                .with_instruction_limit(VECTORED_HANDLER_INSTRUCTION_LIMIT)
                .with_gs_base(state.gs_base)
                .with_fs_base(state.fs_base);
            register_routes(
                &mut interpreter,
                &self.routes,
                &self.gdk,
                self.runtime.as_ref(),
            );
            for handler in &handlers {
                memory
                    .write(return_slot, &sentinel.start.to_le_bytes())
                    .map_err(|_| {
                        CpuError::Host(format!(
                            "RaiseException: cannot write the handler return address at 0x{return_slot:x}"
                        ))
                    })?;
                let mut child = GuestState::at(*handler);
                child.registers[GuestState::RCX] = data.start;
                child.registers[GuestState::RSP] = return_slot;
                let run = interpreter.execute_state(memory, child).map_err(|error| {
                    error.with_context(|| {
                        format!("RaiseException: vectored handler 0x{handler:x} stopped")
                    })
                })?;
                match run.state.rax() as u32 as i32 {
                    -1 => {
                        restore_context(state, memory, context)?;
                        return Ok(());
                    }
                    0 => {}
                    other => {
                        return Err(CpuError::Host(format!(
                            "RaiseException: vectored handler 0x{handler:x} returned {other}; expected EXCEPTION_CONTINUE_EXECUTION (-1) or EXCEPTION_CONTINUE_SEARCH (0)"
                        )));
                    }
                }
            }
            Err(unhandled_guest_exception(
                code,
                flags,
                count,
                address,
                handlers.len(),
            ))
        })();
        let _ = shared.with(|space| {
            let _ = space.unmap(data.start);
            space.unmap(sentinel.start)
        });
        outcome
    }

    /// UCRT `qsort(base, count, width, comparator)`.
    ///
    /// The comparator is guest code. It is entered through the same [`Interpreter`] and route
    /// table as the title, one comparison at a time, with the Microsoft x64 argument registers
    /// and a real return address. The array stays in guest memory: only two element-sized scratch
    /// buffers and one bounded comparator stack are allocated on the host.
    fn qsort(
        &self,
        state: &mut GuestState,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(), CpuError> {
        let base = arguments.first().copied().unwrap_or(0);
        let count = arguments.get(1).copied().unwrap_or(0);
        let width = arguments.get(2).copied().unwrap_or(0);
        let comparator = arguments.get(3).copied().unwrap_or(0);

        if count == 0 {
            state.registers[GuestState::RAX] = 0;
            return Ok(());
        }
        if width == 0 {
            return Err(CpuError::Host(
                "qsort: element width is zero for a non-empty array".to_owned(),
            ));
        }
        if width > QSORT_MAX_ELEMENT_BYTES {
            return Err(CpuError::Host(format!(
                "qsort: element width {width} exceeds the {QSORT_MAX_ELEMENT_BYTES}-byte bound"
            )));
        }
        if count > QSORT_MAX_ELEMENTS {
            return Err(CpuError::Host(format!(
                "qsort: element count {count} exceeds the {QSORT_MAX_ELEMENTS}-element bound"
            )));
        }
        let bytes = count
            .checked_mul(width)
            .ok_or_else(|| CpuError::Host("qsort: the array byte length overflows".to_owned()))?;
        base.checked_add(bytes).ok_or_else(|| {
            CpuError::Host(
                "qsort: the array address range wraps the guest address space".to_owned(),
            )
        })?;
        if count > 1 && comparator == 0 {
            return Err(CpuError::Host(
                "qsort: a null comparator cannot sort a non-empty array".to_owned(),
            ));
        }

        let shared = memory.shared_space().ok_or_else(|| {
            CpuError::Host("qsort needs a shared guest space for its comparator stack".to_owned())
        })?;
        let prepared = shared.with(|space| -> Result<(Region, Region, u64), String> {
            let stack = space
                .allocate(
                    QSORT_STACK_BYTES,
                    arcane_mem::GUEST_PAGE,
                    Protection::ReadWrite,
                    RegionKind::Stack,
                    "qsort comparator stack",
                )
                .map_err(|error| format!("cannot allocate the comparator stack: {error}"))?;
            let sentinel = match space.allocate(
                arcane_mem::GUEST_PAGE,
                arcane_mem::GUEST_PAGE,
                Protection::ReadWrite,
                RegionKind::Stub,
                "qsort comparator return",
            ) {
                Ok(region) => region,
                Err(error) => {
                    let _ = space.unmap(stack.start);
                    return Err(format!(
                        "cannot allocate the comparator return page: {error}"
                    ));
                }
            };
            // The caller's shadow space sits above the return address. RSP % 16 == 8 is the
            // documented function-entry alignment after a call.
            let return_slot = stack.start + stack.len - 0x28;
            let initialized = (|| -> Result<(), String> {
                space
                    .write(sentinel.start, &[0xf4])
                    .map_err(|error| format!("cannot write the comparator sentinel: {error}"))?;
                space
                    .protect(sentinel.start, sentinel.len, Protection::ReadExecute)
                    .map_err(|error| format!("cannot protect the comparator sentinel: {error}"))?;
                space
                    .write(return_slot, &sentinel.start.to_le_bytes())
                    .map_err(|error| format!("cannot write the comparator return slot: {error}"))?;
                Ok(())
            })();
            if let Err(error) = initialized {
                let _ = space.unmap(sentinel.start);
                let _ = space.unmap(stack.start);
                return Err(error);
            }
            Ok((stack, sentinel, return_slot))
        });
        let (stack, sentinel, return_slot) = prepared
            .map_err(|error| CpuError::Host(format!("qsort cannot lock the guest space: {error}")))?
            .map_err(|error| CpuError::Host(format!("qsort: {error}")))?;

        let mut interpreter = Interpreter::new()
            .with_instruction_limit(QSORT_COMPARE_LIMIT)
            .with_gs_base(state.gs_base)
            .with_fs_base(state.fs_base);
        register_routes(
            &mut interpreter,
            &self.routes,
            &self.gdk,
            self.runtime.as_ref(),
        );
        let mut sorter = QsortGuest {
            memory,
            base,
            count,
            width,
            comparator,
            return_slot,
            sentinel: sentinel.start,
            interpreter,
            comparisons: 0,
            comparison_budget: count
                .saturating_mul(64)
                .saturating_add(1024)
                .min(QSORT_MAX_COMPARISONS),
            left: vec![0_u8; width as usize],
            right: vec![0_u8; width as usize],
        };
        let outcome = sorter.sort();
        drop(sorter);
        let _ = shared.with(|space| {
            let _ = space.unmap(sentinel.start);
            space.unmap(stack.start)
        });
        outcome?;
        // qsort is void; zero is not an error code and is not observed by a conforming caller.
        state.registers[GuestState::RAX] = 0;
        Ok(())
    }
}

/// One in-flight qsort. The array is sorted in place with an iterative heapsort: O(n log n), no
/// recursion depth and no full-array host copy. The comparator remains guest code.
struct QsortGuest<'a> {
    memory: &'a mut dyn Memory,
    base: u64,
    count: u64,
    width: u64,
    comparator: u64,
    return_slot: u64,
    sentinel: u64,
    interpreter: Interpreter,
    comparisons: u64,
    comparison_budget: u64,
    left: Vec<u8>,
    right: Vec<u8>,
}

impl QsortGuest<'_> {
    fn element_pointer(&self, index: u64) -> Result<u64, CpuError> {
        if index >= self.count {
            return Err(CpuError::Host(format!(
                "qsort: element index {index} is outside the array"
            )));
        }
        let offset = index
            .checked_mul(self.width)
            .ok_or_else(|| CpuError::Host("qsort: an element offset overflows".to_owned()))?;
        self.base.checked_add(offset).ok_or_else(|| {
            CpuError::Host("qsort: an element address wraps the guest address space".to_owned())
        })
    }

    fn compare(&mut self, left: u64, right: u64) -> Result<i32, CpuError> {
        if self.comparisons >= self.comparison_budget {
            return Err(CpuError::Host(format!(
                "qsort: comparator exceeded its {}-call budget",
                self.comparison_budget
            )));
        }
        let left_pointer = self.element_pointer(left)?;
        let right_pointer = self.element_pointer(right)?;
        // Validate both ranges before entering the comparator, so a bad qsort base is reported
        // as a qsort argument fault rather than as an arbitrary comparator crash.
        self.memory
            .read(left_pointer, &mut self.left)
            .map_err(|_| {
                CpuError::Host(format!(
                    "qsort: cannot read element {left} at 0x{left_pointer:x}"
                ))
            })?;
        self.memory
            .read(right_pointer, &mut self.right)
            .map_err(|_| {
                CpuError::Host(format!(
                    "qsort: cannot read element {right} at 0x{right_pointer:x}"
                ))
            })?;
        self.memory
            .write(self.return_slot, &self.sentinel.to_le_bytes())
            .map_err(|_| {
                CpuError::Host(format!(
                    "qsort: cannot write the comparator return address at 0x{:x}",
                    self.return_slot
                ))
            })?;
        let mut child = GuestState::at(self.comparator);
        child.registers[GuestState::RCX] = left_pointer;
        child.registers[GuestState::RDX] = right_pointer;
        child.registers[GuestState::RSP] = self.return_slot;
        let run = self
            .interpreter
            .execute_state(self.memory, child)
            .map_err(|error| {
                error
                    .with_context(|| format!("qsort comparator at 0x{:x} stopped", self.comparator))
            })?;
        self.comparisons += 1;
        Ok(run.state.rax() as u32 as i32)
    }

    fn swap(&mut self, left: u64, right: u64) -> Result<(), CpuError> {
        let left_pointer = self.element_pointer(left)?;
        let right_pointer = self.element_pointer(right)?;
        self.memory
            .read(left_pointer, &mut self.left)
            .map_err(|_| {
                CpuError::Host(format!(
                    "qsort: cannot read element {left} at 0x{left_pointer:x}"
                ))
            })?;
        self.memory
            .read(right_pointer, &mut self.right)
            .map_err(|_| {
                CpuError::Host(format!(
                    "qsort: cannot read element {right} at 0x{right_pointer:x}"
                ))
            })?;
        self.memory.write(left_pointer, &self.right).map_err(|_| {
            CpuError::Host(format!(
                "qsort: cannot write element {left} at 0x{left_pointer:x}"
            ))
        })?;
        self.memory.write(right_pointer, &self.left).map_err(|_| {
            CpuError::Host(format!(
                "qsort: cannot write element {right} at 0x{right_pointer:x}"
            ))
        })?;
        Ok(())
    }

    fn sift_down(&mut self, mut root: u64, end: u64) -> Result<(), CpuError> {
        loop {
            let left = root
                .checked_mul(2)
                .and_then(|value| value.checked_add(1))
                .ok_or_else(|| CpuError::Host("qsort: heap index overflows".to_owned()))?;
            if left >= end {
                return Ok(());
            }
            let mut child = left;
            if left + 1 < end && self.compare(left, left + 1)? < 0 {
                child = left + 1;
            }
            if self.compare(root, child)? >= 0 {
                return Ok(());
            }
            self.swap(root, child)?;
            root = child;
        }
    }

    fn sort(&mut self) -> Result<(), CpuError> {
        if self.count < 2 {
            return Ok(());
        }
        let mut start = self.count / 2;
        while start > 0 {
            start -= 1;
            self.sift_down(start, self.count)?;
        }
        let mut end = self.count;
        while end > 1 {
            end -= 1;
            self.swap(0, end)?;
            self.sift_down(0, end)?;
        }
        Ok(())
    }
}

fn initializer_return_slot(stack: u64) -> Result<u64, CpuError> {
    nested_return_slot(stack, "CRT initializer")
}

/// A return-address slot below `stack` that enters a nested guest function at RSP % 16 == 8, as
/// a real `call` would.
fn nested_return_slot(stack: u64, what: &str) -> Result<u64, CpuError> {
    let slot = if stack.is_multiple_of(16) {
        stack.checked_sub(8)
    } else {
        stack.checked_sub(16)
    };
    slot.filter(|slot| slot % 16 == 8)
        .ok_or_else(|| CpuError::Host(format!("{what}: the guest stack underflows")))
}

fn register_routes(
    interpreter: &mut Interpreter,
    routes: &Arc<Vec<Route>>,
    gdk: &Arc<Mutex<Gdk>>,
    runtime: Option<&Arc<ThreadRuntime>>,
) {
    for route in routes.iter() {
        if route.probe {
            interpreter.register_host(
                route.token,
                Box::new(ProbeImport {
                    module: route.module.clone(),
                    function: route.function.clone(),
                }),
            );
        } else {
            interpreter.register_host(
                route.token,
                Box::new(GdkImport {
                    module: route.module.clone(),
                    function: route.function.clone(),
                    gdk: Arc::clone(gdk),
                    runtime: runtime.cloned(),
                    routes: Arc::clone(routes),
                }),
            );
        }
    }
}

/// The dispatcher owns one GDK state shared by every registered handler.
pub struct XboxDispatch {
    gdk: Arc<Mutex<Gdk>>,
    report: DispatchReport,
    /// Retained so the app-level fence probe can create and inspect a real guest event after
    /// installation, while the same table is already wired into `SetEventOnCompletion`.
    runtime: Option<Arc<ThreadRuntime>>,
}

impl fmt::Debug for XboxDispatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XboxDispatch")
            .field("registered", &self.report.registered)
            .field("skipped", &self.report.skipped)
            .finish()
    }
}

impl XboxDispatch {
    pub fn new(gdk: Gdk) -> Self {
        Self {
            gdk: Arc::new(Mutex::new(gdk)),
            report: DispatchReport::default(),
            runtime: None,
        }
    }

    pub fn gdk(&self) -> Arc<Mutex<Gdk>> {
        Arc::clone(&self.gdk)
    }

    /// Creates a real runtime event for the app-level fence probe. It returns `None` before
    /// `install`, because no event table exists yet.
    pub fn create_probe_event(&self, manual: bool, signaled: bool) -> Option<u64> {
        self.runtime
            .as_ref()
            .and_then(|runtime| runtime.create_event_handle(manual, signaled).ok())
    }

    /// Reads the same guest event table that `WaitForSingleObject` observes.
    pub fn probe_event_signaled(&self, handle: u64) -> bool {
        self.runtime
            .as_ref()
            .map(|runtime| runtime.event_signaled(handle))
            .unwrap_or(false)
    }

    /// Waits on a real guest event through the runtime's blocking event path. Used by the
    /// app-level fence probe to prove that a guest CPU wait unblocks after Metal completion.
    pub fn wait_probe_event(&self, handle: u64, timeout_ms: u32) -> Option<u64> {
        self.runtime
            .as_ref()
            .and_then(|runtime| runtime.wait_event(handle, timeout_ms).ok())
    }

    pub fn report(&self) -> &DispatchReport {
        &self.report
    }

    /// Registers one host handler per bound import token of a loaded Xbox image.
    pub fn install(
        &mut self,
        loaded: &LoadedXbox,
        interpreter: &mut Interpreter,
    ) -> DispatchReport {
        if let Ok(mut gdk) = self.gdk.lock() {
            gdk.set_image_base(loaded.image_base);
            gdk.set_image_ranges(
                loaded.image_base,
                loaded.image_size,
                loaded
                    .support
                    .images
                    .iter()
                    .map(|image| (image.guest_base, image.image_size)),
            );
            gdk.bind_guest_space(Arc::clone(&loaded.space));
            gdk.set_support_exports(Arc::clone(&loaded.exports));
            #[cfg(target_os = "macos")]
            if let Some(symbol) = loaded
                .exports
                .lookup_in_image(loaded.image_base, "__XMemAllocationHooks__")
            {
                gdk.set_xmem_allocation_hooks(symbol);
            }
        }
        // The title's own imports first, then every loaded support image's: a shipped DLL that
        // calls the GDK needs the same host handlers the title does.
        let mut reports: Vec<&ImportReport> = Vec::with_capacity(1 + loaded.support.images.len());
        reports.push(&loaded.imports);
        reports.extend(loaded.support.images.iter().map(|image| &image.imports));
        let tls = if loaded.tls_modules.is_empty() {
            None
        } else {
            Some(Arc::new(loaded.tls_modules.clone()))
        };
        self.install_reports(&reports, interpreter, tls)
    }

    /// The same registration over an import report, so a caller can test it without an image.
    pub fn install_imports(
        &mut self,
        imports: &ImportReport,
        interpreter: &mut Interpreter,
    ) -> DispatchReport {
        self.install_reports(&[imports], interpreter, None)
    }

    fn install_reports(
        &mut self,
        reports: &[&ImportReport],
        interpreter: &mut Interpreter,
        tls: Option<Arc<TlsRegistry>>,
    ) -> DispatchReport {
        // Only a host stub is a dispatch address. A `GuestExport` token is the real address of
        // code inside a loaded support image: registering a handler there would intercept the
        // DLL's own function and replace it with a GDK call, so it must never enter a route.
        let mut routes: Vec<Route> = reports
            .iter()
            .flat_map(|report| report.symbols.iter())
            .filter(|symbol| symbol.binding == BindingKind::HostStub)
            .filter_map(|symbol| {
                symbol.token.map(|token| Route {
                    module: symbol.module.clone(),
                    function: symbol.display_name(),
                    token,
                    probe: symbol.probe,
                })
            })
            .collect();
        // Dynamic exports are not in the static IAT. Give each implemented one a host-call
        // token now, register the aliases the guest may request, and tell GDK which tokens
        // `GetProcAddress` may return. A name outside this table still resolves to NULL.
        let mut dynamic_exports = HashMap::new();
        for (index, function) in CONDITION_EXPORTS.iter().enumerate() {
            let token = DYNAMIC_TOKEN_BASE + (index as u64) * 0x10;
            for module in DYNAMIC_MODULES {
                dynamic_exports.insert(
                    (gdk::normalize_module(module), (*function).to_owned()),
                    token,
                );
            }
            routes.push(Route {
                module: "api-ms-win-core-synch-l1-2-0.dll".to_owned(),
                function: (*function).to_owned(),
                token,
                probe: false,
            });
        }
        // The GDK static library resolves these six `xgameruntime.dll` entry points at run
        // time. They are documented clean-room exports; `GetProcAddress` returns a token only
        // because this layer has a handler for it.
        const XGAMERUNTIME_EXPORTS: [&str; 6] = [
            "InitializeApiImpl",
            "InitializeApiImplEx",
            "InitializeApiImplEx2",
            "QueryApiImpl",
            "UninitializeApiImpl",
            "XErrorReport",
        ];
        for (index, function) in XGAMERUNTIME_EXPORTS.iter().enumerate() {
            let token = DYNAMIC_TOKEN_BASE + 0x100 + (index as u64) * 0x10;
            dynamic_exports.insert(("xgameruntime".to_owned(), (*function).to_owned()), token);
            routes.push(Route {
                module: "xgameruntime.dll".to_owned(),
                function: (*function).to_owned(),
                token,
                probe: false,
            });
        }
        // The `XThreadingImpl` vtable stores the same kind of host token in place of a function
        // pointer, so a guest indirect call through the object lands in this layer without any
        // synthesized executable guest code.
        for (index, method) in gdk::XTHREADING_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "xgameruntime.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::object_token(index),
                probe: false,
            });
        }
        for (index, method) in gdk::GAMEINPUT_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "GameInput.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::gameinput_token(index),
                probe: false,
            });
        }
        // `DStorageGetFactory` returns a COM factory. Its vtable uses host tokens too; only slot
        // 8 (`SetStagingBufferSize`) was observed in the real title, and every other slot routes
        // to an explicit E_NOTIMPL handler rather than a guessed method identity.
        for (index, method) in gdk::DSTORAGE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "XCRDAPI.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::dstorage_token(index),
                probe: false,
            });
        }
        for (index, method) in gdk::DSTORAGE_FILE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "XCRDAPI.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::dstorage_file_token(index),
                probe: false,
            });
        }
        for (index, method) in gdk::DSTORAGE_QUEUE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "XCRDAPI.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::dstorage_queue_token(index),
                probe: false,
            });
        }
        for (index, method) in gdk::DSTORAGE_STATUS_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "XCRDAPI.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::dstorage_status_token(index),
                probe: false,
            });
        }
        // The D3D12.X device's guest vtable stores host tokens exactly like the GameInput and
        // DirectStorage objects. Every slot is registered so an unsupported call reaches an
        // explicit E_NOTIMPL handler instead of executing guest bytes or a fabricated pointer.
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::DEVICE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::RESOURCE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_resource_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::QUEUE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_queue_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::FENCE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_fence_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::ALLOCATOR_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_allocator_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::COMMAND_LIST_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_command_list_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::DESCRIPTOR_HEAP_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_descriptor_heap_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::ROOT_SIGNATURE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_root_signature_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::QUERY_HEAP_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_query_heap_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::BLOB_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_blob_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::PIPELINE_STATE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_pipeline_state_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::COMMAND_SIGNATURE_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "d3d12_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::d3d12_command_signature_token(index),
                probe: false,
            });
        }
        #[cfg(target_os = "macos")]
        for (index, method) in crate::d3d12::XG_TEXTURE_COMPUTER_METHODS.iter().enumerate() {
            routes.push(Route {
                module: "xg_xs.dll".to_owned(),
                function: (*method).to_owned(),
                token: gdk::xg_texture_computer_token(index),
                probe: false,
            });
        }
        if let Ok(mut gdk) = self.gdk.lock() {
            gdk.set_dynamic_exports(dynamic_exports);
            #[cfg(target_os = "macos")]
            gdk.set_xmem_hook_stub_tokens(routes.iter().map(|route| route.token).collect());
        }
        let routes = Arc::new(routes);
        let runtime = Arc::new(ThreadRuntime::new(Arc::clone(&routes)).with_tls_registry(tls));
        // The fence completion callback must never take the GDK mutex. It receives only the
        // runtime's independent event table, so a Metal completion thread can signal an event
        // while a guest thread is waiting for it without creating a lock cycle.
        if let Ok(mut gdk) = self.gdk.lock() {
            gdk.set_guest_event_signal(Arc::new(RuntimeEventSink {
                runtime: Arc::clone(&runtime),
            }));
        }
        self.runtime = Some(Arc::clone(&runtime));
        let mut report = DispatchReport::default();
        for symbol in reports.iter().flat_map(|report| report.symbols.iter()) {
            let function = symbol.display_name();
            match (&symbol.status, symbol.token) {
                (ImportStatus::Bound | ImportStatus::Partial(_), Some(token))
                    if symbol.binding != BindingKind::GuestExport =>
                {
                    interpreter.register_host(
                        token,
                        Box::new(GdkImport {
                            module: symbol.module.clone(),
                            function: function.clone(),
                            gdk: Arc::clone(&self.gdk),
                            runtime: Some(Arc::clone(&runtime)),
                            routes: Arc::clone(&routes),
                        }),
                    );
                    report.registered += 1;
                    report.entries.push(DispatchEntry {
                        module: symbol.module.clone(),
                        function,
                        token: Some(token),
                        registered: true,
                        detail: String::new(),
                    });
                }
                (_, Some(token)) if symbol.probe => {
                    interpreter.register_host(
                        token,
                        Box::new(ProbeImport {
                            module: symbol.module.clone(),
                            function: function.clone(),
                        }),
                    );
                    report.probes += 1;
                    report.entries.push(DispatchEntry {
                        module: symbol.module.clone(),
                        function,
                        token: Some(token),
                        registered: false,
                        detail: "diagnostic probe for an unresolved import".to_owned(),
                    });
                }
                (_, Some(address)) if symbol.binding == BindingKind::GuestExport => {
                    // The slot points at the DLL's own code, so there is nothing to register and
                    // nothing is missing. Counting this as skipped would make a title whose
                    // imports are all real exports look unimplemented.
                    report.guest_exports += 1;
                    report.entries.push(DispatchEntry {
                        module: symbol.module.clone(),
                        function,
                        token: Some(address),
                        registered: false,
                        detail: "guest export of a loaded support image; executed directly"
                            .to_owned(),
                    });
                }
                (status, token) => {
                    report.skipped += 1;
                    report.entries.push(DispatchEntry {
                        module: symbol.module.clone(),
                        function,
                        token,
                        registered: false,
                        detail: format!(
                            "{}: {}",
                            status.label(),
                            status.reason().unwrap_or("no token")
                        ),
                    });
                }
            }
        }
        for route in routes
            .iter()
            .filter(|route| route.token >= DYNAMIC_TOKEN_BASE)
        {
            interpreter.register_host(
                route.token,
                Box::new(GdkImport {
                    module: route.module.clone(),
                    function: route.function.clone(),
                    gdk: Arc::clone(&self.gdk),
                    runtime: Some(Arc::clone(&runtime)),
                    routes: Arc::clone(&routes),
                }),
            );
        }
        self.report = report.clone();
        report
    }

    /// The GDK call log, for diagnostics after a run.
    pub fn calls(&self) -> Vec<crate::gdk::CallRecord> {
        self.gdk
            .lock()
            .map(|gdk| gdk.calls().to_vec())
            .unwrap_or_default()
    }
}

const WAIT_OBJECT_0: u64 = 0;
const WAIT_TIMEOUT: u64 = 0x102;
const INFINITE: u64 = 0xffff_ffff;
const DEFAULT_THREAD_STACK: u64 = 0x10_0000;
// Guest worker threads must stay alive for the whole run, not just an initializer burst.
const THREAD_INSTRUCTION_LIMIT: u64 = u64::MAX;
const MIN_STACK_PAGES: u64 = 16;
const MAX_STACK_PAGES: u64 = 1024;

thread_local! {
    static CURRENT_THREAD_ID: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
}

/// One bound token, replayed into every guest thread's interpreter.
#[derive(Clone)]
struct Route {
    module: String,
    function: String,
    token: u64,
    probe: bool,
}

struct GuestThread {
    handle: u64,
    id: u32,
    canonical: u64,
    done: Option<Receiver<Result<u64, String>>>,
    join: Option<std::thread::JoinHandle<()>>,
    finished: bool,
    resume: Option<Sender<()>>,
    suspend_count: u32,
    priority: i32,
    affinity_group: u16,
    affinity_mask: u64,
    ideal_group: u16,
    ideal_processor: u8,
}

struct GuestEvent {
    handle: u64,
    manual: bool,
    signaled: bool,
}

struct GuestSemaphore {
    handle: u64,
    count: u32,
    maximum: u32,
}

/// A Windows mutex is recursive and owned by the thread that acquired it. The count records
/// nested acquisitions, as `ReleaseMutex` must unwind exactly as many times as `WaitForSingleObject`
/// acquired it before another thread can take ownership.
struct GuestMutex {
    handle: u64,
    owner: Option<u32>,
    count: u32,
}

/// One guest condition variable. Waiters register before releasing their critical section, so a
/// wake cannot be lost between the release and the wait; the guest predicate remains protected by
/// the guest critical section as Windows requires.
struct GuestCondition {
    state: Mutex<ConditionState>,
    wake: Condvar,
}

#[derive(Default)]
struct ConditionState {
    next_waiter: u64,
    waiters: HashSet<u64>,
}

/// One registered vectored exception handler. The list order is the call order: a `First`
/// registration is inserted at the front and later ones are appended.
struct VectoredHandler {
    handle: u64,
    function: u64,
}

/// Host-backed guest threads and the handles the guest waits on.
///
/// A thread is a real host thread running its own interpreter over the same
/// [`arcane_mem::SharedSpace`] the creating thread uses. Its stack and return sentinel are
/// allocated inside that space, its start routine receives the parameter in `RCX`, and its `ret`
/// lands on a one-byte `hlt` page so the thread ends normally.
/// Releases the guest regions a thread prepared before a later step failed.
fn release_thread_tls(
    space: &mut arcane_mem::GuestSpace,
    teb: Option<&Region>,
    slots: Option<&Region>,
    blocks: &[Region],
) {
    if let Some(teb) = teb {
        let _ = space.unmap(teb.start);
    }
    if let Some(slots) = slots {
        let _ = space.unmap(slots.start);
    }
    for block in blocks {
        let _ = space.unmap(block.start);
    }
}

/// Adapter from the dispatcher's event table to the fence layer's narrow sink. The adapter is
/// deliberately independent of `XboxDispatch` and `Gdk` so a completion thread cannot acquire
/// the GDK mutex.
struct RuntimeEventSink {
    runtime: Arc<ThreadRuntime>,
}

impl crate::gdk::GuestEventSink for RuntimeEventSink {
    fn contains(&self, handle: u64) -> bool {
        self.runtime.event_exists(handle)
    }

    fn signal(&self, handle: u64) -> bool {
        self.runtime.set_event_handle(handle)
    }
}

struct ThreadRuntime {
    routes: Arc<Vec<Route>>,
    threads: Mutex<Vec<GuestThread>>,
    next_handle: AtomicU64,
    next_event_handle: AtomicU64,
    next_id: AtomicU32,
    events: Mutex<Vec<GuestEvent>>,
    semaphores: Mutex<Vec<GuestSemaphore>>,
    mutexes: Mutex<Vec<GuestMutex>>,
    event_condition: Condvar,
    mutex_condition: Condvar,
    semaphore_condition: Condvar,
    conditions: Mutex<HashMap<u64, Arc<GuestCondition>>>,
    /// Registered vectored exception handlers in call order.
    vectored_handlers: Mutex<Vec<VectoredHandler>>,
    next_vectored_handle: AtomicU64,
    tls: Option<Arc<TlsRegistry>>,
    /// First fatal guest-thread error. A host worker that stops on an unsupported instruction
    /// must stop the whole run instead of leaving another thread waiting forever on a
    /// semaphore or event that worker will never signal.
    fatal: Mutex<Option<String>>,
}

impl ThreadRuntime {
    fn new(routes: Arc<Vec<Route>>) -> Self {
        Self {
            routes,
            threads: Mutex::new(vec![GuestThread {
                handle: 1,
                id: 1,
                canonical: 1,
                done: None,
                join: None,
                finished: false,
                resume: None,
                suspend_count: 0,
                priority: 0,
                affinity_group: 0,
                affinity_mask: 1,
                ideal_group: 0,
                ideal_processor: 0,
            }]),
            next_handle: AtomicU64::new(2),
            next_event_handle: AtomicU64::new(0x1000),
            next_id: AtomicU32::new(2),
            events: Mutex::new(Vec::new()),
            semaphores: Mutex::new(Vec::new()),
            mutexes: Mutex::new(Vec::new()),
            event_condition: Condvar::new(),
            mutex_condition: Condvar::new(),
            semaphore_condition: Condvar::new(),
            conditions: Mutex::new(HashMap::new()),
            vectored_handlers: Mutex::new(Vec::new()),
            next_vectored_handle: AtomicU64::new(1),
            tls: None,
            fatal: Mutex::new(None),
        }
    }

    fn with_tls_registry(mut self, tls: Option<Arc<TlsRegistry>>) -> Self {
        self.tls = tls;
        self
    }

    /// Registers a vectored exception handler and returns its non-zero handle.
    fn add_vectored_handler(&self, first: bool, function: u64) -> Result<u64, CpuError> {
        let handle = self.next_vectored_handle.fetch_add(1, Ordering::Relaxed);
        let mut handlers = self
            .vectored_handlers
            .lock()
            .map_err(|_| CpuError::Host("the vectored exception table is poisoned".to_owned()))?;
        let entry = VectoredHandler { handle, function };
        if first {
            handlers.insert(0, entry);
        } else {
            handlers.push(entry);
        }
        Ok(handle)
    }

    /// Removes the handler registered under `handle`; true when one was removed.
    fn remove_vectored_handler(&self, handle: u64) -> Result<bool, CpuError> {
        let mut handlers = self
            .vectored_handlers
            .lock()
            .map_err(|_| CpuError::Host("the vectored exception table is poisoned".to_owned()))?;
        let before = handlers.len();
        handlers.retain(|handler| handler.handle != handle);
        Ok(handlers.len() != before)
    }

    /// The registered handler functions in call order.
    fn vectored_handler_functions(&self) -> Result<Vec<u64>, CpuError> {
        let handlers = self
            .vectored_handlers
            .lock()
            .map_err(|_| CpuError::Host("the vectored exception table is poisoned".to_owned()))?;
        Ok(handlers.iter().map(|handler| handler.function).collect())
    }

    /// Records the first fatal worker failure. Later failures keep the original cause. Every
    /// guest wait condition is notified so a thread blocked in a wait wakes and observes it.
    fn record_fatal(&self, error: String) {
        if let Ok(mut fatal) = self.fatal.lock() {
            if fatal.is_none() {
                *fatal = Some(error);
            }
        }
        self.event_condition.notify_all();
        self.mutex_condition.notify_all();
        self.semaphore_condition.notify_all();
        if let Ok(conditions) = self.conditions.lock() {
            for condition in conditions.values() {
                condition.wake.notify_all();
            }
        }
    }

    fn fatal_error(&self) -> Option<String> {
        self.fatal.lock().ok().and_then(|fatal| fatal.clone())
    }

    fn fatal_wait_error(&self) -> Result<(), CpuError> {
        if let Some(error) = self.fatal_error() {
            return Err(CpuError::Host(format!("guest thread failed: {error}")));
        }
        Ok(())
    }

    /// Sleeps for at most `duration`, checking for a fatal worker failure every 10 ms so a
    /// guest `Sleep` cannot hide a dead worker for its full timeout.
    fn sleep_interruptible(&self, duration: Duration) -> Result<(), CpuError> {
        let started = std::time::Instant::now();
        loop {
            self.fatal_wait_error()?;
            let Some(remaining) = duration.checked_sub(started.elapsed()) else {
                return Ok(());
            };
            if remaining.is_zero() {
                return Ok(());
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }

    fn call(
        self: &Arc<Self>,
        function: &str,
        arguments: &[u64],
        memory: &mut dyn Memory,
        gdk: &Arc<Mutex<Gdk>>,
    ) -> Result<u64, CpuError> {
        if function == "CloseHandle" {
            let handle = arguments.first().copied().unwrap_or(0);
            if let Ok(mut gdk) = gdk.lock() {
                if gdk.close_host_file(handle) {
                    return Ok(1);
                }
            }
        }
        match function {
            "CreateThread" => self.create(arguments, memory, gdk),
            "OpenThread" => self.open_thread(arguments),
            "GetThreadId" => self.get_thread_id(arguments),
            "ResumeThread" => self.resume(arguments),
            "SetThreadPriority" => self.set_thread_priority(arguments),
            "GetThreadPriority" => self.get_thread_priority(arguments),
            "SetProcessPriorityBoost" => self.set_priority_boost(arguments),
            "GetProcessPriorityBoost" => self.get_priority_boost(arguments, memory),
            "SetThreadPriorityBoost" => self.set_priority_boost(arguments),
            "GetThreadPriorityBoost" => self.get_priority_boost(arguments, memory),
            "GetThreadGroupAffinity" => self.get_thread_group_affinity(arguments, memory),
            "SetThreadGroupAffinity" => self.set_thread_group_affinity(arguments, memory),
            "SetThreadIdealProcessorEx" => self.set_thread_ideal_processor_ex(arguments, memory),
            "SetThreadAffinityMask" => self.set_thread_affinity_mask(arguments),
            "CreateEventW" | "CreateEventA" => self.create_event(arguments),
            "CreateMutexW" | "CreateMutexA" => self.create_mutex(arguments),
            "ReleaseMutex" => self.release_mutex(arguments),
            "CreateSemaphoreExW" => self.create_semaphore(arguments),
            "CreateSemaphoreW" => {
                // Same object as the Ex form, without the flags/desired-access pair.
                let attributes = arguments.first().copied().unwrap_or(0);
                let initial = arguments.get(1).copied().unwrap_or(0);
                let maximum = arguments.get(2).copied().unwrap_or(0);
                let name = arguments.get(3).copied().unwrap_or(0);
                self.create_semaphore(&[attributes, initial, maximum, name, 0, 0])
            }
            "ReleaseSemaphore" => self.release_semaphore(arguments, memory),
            "SetEvent" => self.set_event(arguments),
            "ResetEvent" => self.reset_event(arguments),
            "WaitForSingleObject" | "WaitForSingleObjectEx" => self.wait(arguments),
            "CloseHandle" => self.close(arguments),
            "GetCurrentThreadId" => Ok(u64::from(CURRENT_THREAD_ID.with(std::cell::Cell::get))),
            "Sleep" => {
                // Sleep takes a DWORD; a guest register can carry garbage above bit 31.
                let milliseconds = arguments.first().copied().unwrap_or(0) as u32;
                self.sleep_interruptible(Duration::from_millis(u64::from(milliseconds)))?;
                Ok(0)
            }
            other => Err(CpuError::Host(format!(
                "kernel32!{other} is not a thread export this runtime implements"
            ))),
        }
    }

    fn create(
        self: &Arc<Self>,
        arguments: &[u64],
        memory: &mut dyn Memory,
        gdk: &Arc<Mutex<Gdk>>,
    ) -> Result<u64, CpuError> {
        if trace_enabled() {
            eprintln!(
                "[THREAD] CreateThread requested start=0x{:x} parameter=0x{:x}",
                arguments.get(2).copied().unwrap_or(0),
                arguments.get(3).copied().unwrap_or(0)
            );
        }
        let start = arguments.get(2).copied().unwrap_or(0);
        if start == 0 {
            return Ok(0);
        }
        let flags = arguments.get(4).copied().unwrap_or(0);
        let suspended = flags & 0x4 != 0;
        let parameter = arguments.get(3).copied().unwrap_or(0);
        let thread_id_pointer = arguments.get(5).copied().unwrap_or(0);
        let requested = arguments.get(1).copied().unwrap_or(0);
        let bytes = if requested == 0 {
            DEFAULT_THREAD_STACK
        } else {
            requested
        };
        let pages = bytes
            .div_ceil(arcane_mem::GUEST_PAGE)
            .clamp(MIN_STACK_PAGES, MAX_STACK_PAGES);
        let shared = memory.shared_space().ok_or_else(|| {
            CpuError::Host(
                "kernel32!CreateThread needs a shared guest space; this memory has none".to_owned(),
            )
        })?;

        let stack = shared
            .with(|space| {
                space.allocate(
                    pages * arcane_mem::GUEST_PAGE,
                    arcane_mem::GUEST_PAGE,
                    Protection::ReadWrite,
                    RegionKind::Stack,
                    "guest thread stack",
                )
            })
            .map_err(|error| CpuError::Host(format!("cannot lock the guest space: {error}")))?
            .map_err(|error| CpuError::Host(format!("cannot allocate a thread stack: {error}")))?;

        let sentinel = match shared
            .with(|space| {
                space.allocate(
                    arcane_mem::GUEST_PAGE,
                    arcane_mem::GUEST_PAGE,
                    Protection::ReadWrite,
                    RegionKind::Stub,
                    "guest thread return",
                )
            })
            .map_err(|error| CpuError::Host(format!("cannot lock the guest space: {error}")))?
        {
            Ok(region) => region,
            Err(error) => {
                let _ = shared.with(|space| space.unmap(stack.start));
                return Err(CpuError::Host(format!(
                    "cannot allocate a thread return page: {error}"
                )));
            }
        };
        let prepared = shared.with(|space| -> Result<(), String> {
            space
                .write(sentinel.start, &[0xf4])
                .map_err(|error| error.to_string())?;
            space
                .protect(sentinel.start, sentinel.len, Protection::ReadExecute)
                .map_err(|error| format!("the host refused an executable return page: {error}"))?;
            // Windows x64 function entry has RSP % 16 == 8, because the caller's call pushed
            // the return address. The guest start routine is entered the same way.
            let entry_rsp = stack.start + stack.len - 0x28;
            space
                .write(entry_rsp, &sentinel.start.to_le_bytes())
                .map_err(|error| error.to_string())?;
            Ok(())
        });
        let entry_rsp = match prepared {
            Ok(Ok(())) => stack.start + stack.len - 0x28,
            Ok(Err(error)) => {
                let _ = shared.with(|space| {
                    let _ = space.unmap(sentinel.start);
                    space.unmap(stack.start)
                });
                return Err(CpuError::Host(format!(
                    "cannot prepare a thread stack: {error}"
                )));
            }
            Err(error) => {
                let _ = shared.with(|space| {
                    let _ = space.unmap(sentinel.start);
                    space.unmap(stack.start)
                });
                return Err(CpuError::Host(format!(
                    "cannot lock the guest space: {error}"
                )));
            }
        };

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        if thread_id_pointer != 0 {
            if let Err(error) = memory.write(thread_id_pointer, &id.to_le_bytes()) {
                let _ = shared.with(|space| {
                    let _ = space.unmap(sentinel.start);
                    space.unmap(stack.start)
                });
                return Err(CpuError::Host(format!(
                    "kernel32!CreateThread cannot write the thread id: {error}"
                )));
            }
        }
        let (sender, receiver) = mpsc::channel();
        let (resume_sender, resume_receiver) = if suspended {
            let (sender, receiver) = mpsc::channel();
            (Some(sender), Some(receiver))
        } else {
            (None, None)
        };
        let runtime_for_thread = Arc::clone(self);
        let routes = Arc::clone(&self.routes);
        let gdk = Arc::clone(gdk);
        let shared_for_thread = Arc::clone(&shared);
        let tls_layout = self.tls.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("guest-{id}"))
            .spawn(move || {
                if let Some(receiver) = resume_receiver {
                    if receiver.recv().is_err() {
                        return;
                    }
                }
                CURRENT_THREAD_ID.with(|current| current.set(id));
                if trace_enabled() {
                    eprintln!("[THREAD] worker {} scheduled", id);
                }
                let prepared = tls_layout.map(|registry| {
                    match shared_for_thread.with(|space| -> Result<_, String> {
                        let blocks = match registry.new_thread_blocks(space, "guest tls block") {
                            Ok(blocks) => blocks,
                            Err(error) => return Err(error.to_string()),
                        };
                        let slots = match space.allocate(
                            0x800,
                            8,
                            Protection::ReadWrite,
                            RegionKind::Tls,
                            "guest teb tls slots",
                        ) {
                            Ok(region) => region,
                            Err(error) => {
                                release_thread_tls(space, None, None, &blocks);
                                return Err(error.to_string());
                            }
                        };
                        let teb = match space.allocate(
                            0x1000,
                            0x1000,
                            Protection::ReadWrite,
                            RegionKind::Custom,
                            "guest teb",
                        ) {
                            Ok(region) => region,
                            Err(error) => {
                                release_thread_tls(space, None, Some(&slots), &blocks);
                                return Err(error.to_string());
                            }
                        };
                        let written = (|| -> Result<(), String> {
                            space
                                .write_u64(teb.start + 0x08, stack.start + stack.len)
                                .map_err(|error| error.to_string())?;
                            space
                                .write_u64(teb.start + 0x10, stack.start)
                                .map_err(|error| error.to_string())?;
                            space
                                .write_u64(teb.start + 0x30, teb.start)
                                .map_err(|error| error.to_string())?;
                            space
                                .write_u64(teb.start + 0x58, slots.start)
                                .map_err(|error| error.to_string())?;
                            registry
                                .write_slots(space, &slots, &blocks)
                                .map_err(|error| error.to_string())?;
                            Ok(())
                        })();
                        if let Err(error) = written {
                            release_thread_tls(space, Some(&teb), Some(&slots), &blocks);
                            return Err(error);
                        }
                        Ok((teb, slots, blocks))
                    }) {
                        Ok(result) => result,
                        Err(error) => Err(format!("cannot lock the guest space: {error}")),
                    }
                });
                let (gs_base, tls_regions) = match prepared {
                    Some(Ok((teb, slots, blocks))) => (teb.start, Some((teb, slots, blocks))),
                    Some(Err(error)) => {
                        let _ = shared_for_thread.with(|space| {
                            let _ = space.unmap(sentinel.start);
                            space.unmap(stack.start)
                        });
                        let message = format!("cannot prepare thread TEB/TLS: {error}");
                        runtime_for_thread.record_fatal(message.clone());
                        let _ = sender.send(Err(message));
                        return;
                    }
                    None => (0, None),
                };
                let mut interpreter = Interpreter::new()
                    .with_instruction_limit(THREAD_INSTRUCTION_LIMIT)
                    .with_stack_top(entry_rsp)
                    .with_gs_base(gs_base);
                register_routes(&mut interpreter, &routes, &gdk, Some(&runtime_for_thread));
                let mut state = GuestState::at(start);
                state.registers[GuestState::RCX] = parameter;
                state.registers[GuestState::RSP] = entry_rsp;
                let outcome = interpreter
                    .execute_state(&mut ThreadMemory(Arc::clone(&shared_for_thread)), state)
                    .map(|run| run.state.rax())
                    .map_err(|error| error.to_string());
                let _ = shared_for_thread.with(|space| {
                    let _ = space.unmap(sentinel.start);
                    space.unmap(stack.start)
                });
                if let Some((teb, slots, blocks)) = tls_regions {
                    let _ = shared_for_thread.with(|space| {
                        let _ = space.unmap(teb.start);
                        let _ = space.unmap(slots.start);
                        for block in blocks {
                            let _ = space.unmap(block.start);
                        }
                    });
                }
                if trace_enabled() {
                    eprintln!("[THREAD] worker {} exits: {:?}", id, outcome);
                }
                if let Err(error) = &outcome {
                    runtime_for_thread.record_fatal(error.clone());
                }
                let _ = sender.send(outcome);
            });

        if let Err(error) = spawned {
            let _ = shared.with(|space| {
                let _ = space.unmap(sentinel.start);
                space.unmap(stack.start)
            });
            return Err(CpuError::Host(format!(
                "the host refused to start a guest thread: {error}"
            )));
        }
        let join = spawned.ok();
        self.threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?
            .push(GuestThread {
                handle,
                id,
                canonical: handle,
                done: Some(receiver),
                join,
                finished: false,
                resume: resume_sender,
                suspend_count: u32::from(suspended),
                priority: 0,
                affinity_group: 0,
                affinity_mask: 1,
                ideal_group: 0,
                ideal_processor: 0,
            });
        if trace_enabled() {
            eprintln!("[THREAD] guest thread {} created handle=0x{:x}", id, handle);
        }
        Ok(handle)
    }

    fn open_thread(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let id = arguments.get(2).copied().unwrap_or(0) as u32;
        let mut threads = self
            .threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
        let Some(canonical) = threads
            .iter()
            .find(|thread| thread.id == id)
            .map(|thread| thread.handle)
        else {
            return Ok(0);
        };
        let Some(source) = threads.iter().find(|thread| thread.handle == canonical) else {
            return Err(CpuError::Host(
                "the guest thread table lost its canonical entry".to_owned(),
            ));
        };
        let alias = GuestThread {
            handle: self.next_handle.fetch_add(1, Ordering::Relaxed),
            id,
            canonical,
            done: None,
            join: None,
            finished: source.finished,
            resume: None,
            suspend_count: source.suspend_count,
            priority: source.priority,
            affinity_group: source.affinity_group,
            affinity_mask: source.affinity_mask,
            ideal_group: source.ideal_group,
            ideal_processor: source.ideal_processor,
        };
        let handle = alias.handle;
        threads.push(alias);
        Ok(handle)
    }

    fn get_thread_id(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let threads = self
            .threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
        Ok(canonical_thread(&threads, handle).map_or(0, |index| u64::from(threads[index].id)))
    }

    fn resume(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let mut threads = self
            .threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
        let Some(index) = canonical_thread(&threads, handle) else {
            return Ok(u64::from(u32::MAX));
        };
        let thread = &mut threads[index];
        if thread.suspend_count == 0 {
            return Ok(0);
        }
        thread.suspend_count = 0;
        if let Some(sender) = thread.resume.take() {
            let _ = sender.send(());
        }
        Ok(1)
    }

    fn set_thread_priority(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let priority = arguments.get(1).copied().unwrap_or(0) as i32;
        // THREAD_PRIORITY_* values are -15..15. The host scheduler does not apply them (macOS has
        // no portable mapping), but the guest-visible call succeeds and the value is queryable.
        if !(-15..=15).contains(&priority) {
            return Ok(0);
        }
        let mut threads = self
            .threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
        let Some(index) = canonical_thread(&threads, handle) else {
            return Ok(if handle == u64::MAX - 1 { 1 } else { 0 });
        };
        threads[index].priority = priority;
        Ok(1)
    }

    fn set_priority_boost(&self, _arguments: &[u64]) -> Result<u64, CpuError> {
        // The title toggles whether the OS should temporarily raise this thread's priority.
        // The interpreter schedules no guest threads, so the call is accepted and the setting
        // reads back as disabled; it never changes host scheduling.
        Ok(1)
    }

    fn get_priority_boost(
        &self,
        arguments: &[u64],
        memory: &mut dyn Memory,
    ) -> Result<u64, CpuError> {
        let pointer = arguments.get(1).copied().unwrap_or(0);
        if pointer == 0 {
            return Ok(0);
        }
        memory
            .write(pointer, &0_u32.to_le_bytes())
            .map_err(|_| CpuError::Host(format!("cannot write a BOOL at 0x{pointer:x}")))?;
        Ok(1)
    }

    fn get_thread_priority(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let threads = self
            .threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
        if let Some(index) = canonical_thread(&threads, handle) {
            return Ok(threads[index].priority as u32 as u64);
        }
        Ok(if handle == u64::MAX - 1 {
            0
        } else {
            0x7fff_ffff_u64
        })
    }

    fn get_thread_group_affinity(
        &self,
        arguments: &[u64],
        memory: &mut dyn Memory,
    ) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let pointer = arguments.get(1).copied().unwrap_or(0);
        if pointer == 0 {
            return Ok(0);
        }
        let (group, mask) = {
            let threads = self
                .threads
                .lock()
                .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
            match canonical_thread(&threads, handle) {
                Some(index) => (threads[index].affinity_group, threads[index].affinity_mask),
                None if handle == u64::MAX - 1 => (0, 1),
                None => return Ok(0),
            }
        };
        write_group_affinity(memory, pointer, group, mask)?;
        Ok(1)
    }

    fn set_thread_group_affinity(
        &self,
        arguments: &[u64],
        memory: &mut dyn Memory,
    ) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let pointer = arguments.get(1).copied().unwrap_or(0);
        let previous_pointer = arguments.get(2).copied().unwrap_or(0);
        if pointer == 0 {
            return Ok(0);
        }
        let mut affinity = [0_u8; 16];
        memory
            .read(pointer, &mut affinity)
            .map_err(|_| CpuError::Host(format!("cannot read GROUP_AFFINITY at 0x{pointer:x}")))?;
        let group = u16::from_le_bytes(affinity[..2].try_into().expect("group"));
        let mask = u64::from_le_bytes(affinity[8..16].try_into().expect("mask"));
        if mask == 0 {
            return Ok(0);
        }
        let old = {
            let mut threads = self
                .threads
                .lock()
                .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
            match canonical_thread(&threads, handle) {
                Some(index) => {
                    let thread = &mut threads[index];
                    let old = (thread.affinity_group, thread.affinity_mask);
                    thread.affinity_group = group;
                    thread.affinity_mask = mask;
                    old
                }
                None if handle == u64::MAX - 1 => (0, 1),
                None => return Ok(0),
            }
        };
        if previous_pointer != 0 {
            write_group_affinity(memory, previous_pointer, old.0, old.1)?;
        }
        Ok(1)
    }

    /// `SetThreadIdealProcessorEx(hThread, lpIdealProcessor, lpPreviousIdealProcessor)`: the host
    /// scheduler applies no ideal-processor hint, so the call records the requested
    /// `PROCESSOR_NUMBER` on the guest thread and reports the previous one. Group 0 and the
    /// processor numbers `GetLogicalProcessorInformation` reports are accepted; anything else
    /// fails with `ERROR_INVALID_PARAMETER` and leaves the stored value unchanged.
    fn set_thread_ideal_processor_ex(
        &self,
        arguments: &[u64],
        memory: &mut dyn Memory,
    ) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let ideal_pointer = arguments.get(1).copied().unwrap_or(0);
        let previous_pointer = arguments.get(2).copied().unwrap_or(0);
        if ideal_pointer == 0 {
            crate::windows::set_last_error(87);
            return Ok(0);
        }
        let mut ideal = [0_u8; 4];
        memory.read(ideal_pointer, &mut ideal).map_err(|_| {
            CpuError::Host(format!(
                "cannot read PROCESSOR_NUMBER at 0x{ideal_pointer:x}"
            ))
        })?;
        let group = u16::from_le_bytes([ideal[0], ideal[1]]);
        let number = ideal[2];
        if group != 0 || usize::from(number) >= crate::windows::logical_processor_count() {
            crate::windows::set_last_error(87);
            return Ok(0);
        }
        let previous = {
            let mut threads = self
                .threads
                .lock()
                .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
            match canonical_thread(&threads, handle) {
                Some(index) => {
                    let thread = &mut threads[index];
                    let previous = (thread.ideal_group, thread.ideal_processor);
                    thread.ideal_group = group;
                    thread.ideal_processor = number;
                    Some(previous)
                }
                // The pseudo handle is the calling thread; the request is valid and has no
                // stored slot to report from, so the previous value is reported as the default.
                None if handle == u64::MAX - 1 => Some((0, 0)),
                None => None,
            }
        };
        let Some(previous) = previous else {
            crate::windows::set_last_error(6);
            return Ok(0);
        };
        if previous_pointer != 0 {
            let mut bytes = [0_u8; 4];
            bytes[..2].copy_from_slice(&previous.0.to_le_bytes());
            bytes[2] = previous.1;
            memory.write(previous_pointer, &bytes).map_err(|_| {
                CpuError::Host(format!(
                    "cannot write PROCESSOR_NUMBER at 0x{previous_pointer:x}"
                ))
            })?;
        }
        Ok(1)
    }

    /// `SetThreadAffinityMask(hThread, dwThreadAffinityMask)`: records the single-group mask the
    /// guest thread may run on and returns the previous mask, or zero for a zero mask, a bit
    /// outside the reported processors, or an unknown handle.
    fn set_thread_affinity_mask(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let mask = arguments.get(1).copied().unwrap_or(0);
        let processors = crate::windows::logical_processor_count();
        let valid = if processors == 64 {
            u64::MAX
        } else {
            (1_u64 << processors) - 1
        };
        if mask == 0 || mask & !valid != 0 {
            crate::windows::set_last_error(87);
            return Ok(0);
        }
        let mut threads = self
            .threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
        match canonical_thread(&threads, handle) {
            Some(index) => {
                let thread = &mut threads[index];
                let previous = thread.affinity_mask;
                thread.affinity_mask = mask;
                Ok(previous)
            }
            None if handle == u64::MAX - 1 => Ok(1),
            None => {
                crate::windows::set_last_error(6);
                Ok(0)
            }
        }
    }

    fn wait(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        // WaitForSingleObject's timeout is a DWORD; INFINITE is 0xffff_ffff in that width.
        let timeout = arguments.get(1).copied().unwrap_or(INFINITE) as u32;
        let is_thread = self
            .threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?
            .iter()
            .any(|record| record.handle == handle);
        if !is_thread {
            let is_mutex = self
                .mutexes
                .lock()
                .map_err(|_| CpuError::Host("the guest mutex table is poisoned".to_owned()))?
                .iter()
                .any(|mutex| mutex.handle == handle);
            if is_mutex {
                return self.wait_mutex(handle, timeout);
            }
            let is_event = self
                .events
                .lock()
                .map_err(|_| CpuError::Host("the guest event table is poisoned".to_owned()))?
                .iter()
                .any(|event| event.handle == handle);
            if is_event {
                return self.wait_event(handle, timeout);
            }
            return self.wait_semaphore(handle, timeout);
        }
        let (receiver, join) = {
            let mut threads = self
                .threads
                .lock()
                .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
            let record = threads
                .iter_mut()
                .find(|record| record.handle == handle)
                .ok_or_else(|| {
                    CpuError::Host(format!("WaitForSingleObject: handle {handle} is not open"))
                })?;
            if record.finished {
                return Ok(WAIT_OBJECT_0);
            }
            let receiver = record.done.take().ok_or_else(|| {
                CpuError::Host(format!(
                    "WaitForSingleObject: handle {handle} is already being waited for"
                ))
            })?;
            (receiver, record.join.take())
        };
        let deadline = (u64::from(timeout) != INFINITE)
            .then(|| std::time::Instant::now() + Duration::from_millis(u64::from(timeout)));
        let received = loop {
            self.fatal_wait_error()?;
            let wait = match deadline {
                Some(deadline) => {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        if let Ok(mut threads) = self.threads.lock() {
                            if let Some(record) =
                                threads.iter_mut().find(|record| record.handle == handle)
                            {
                                record.done = Some(receiver);
                                record.join = join;
                            }
                        }
                        return Ok(WAIT_TIMEOUT);
                    }
                    deadline
                        .saturating_duration_since(now)
                        .min(Duration::from_millis(10))
                }
                None => Duration::from_millis(10),
            };
            match receiver.recv_timeout(wait) {
                Ok(result) => break Ok(result),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    break Err("the guest thread disappeared".to_owned())
                }
            }
        };
        if let Some(join) = join {
            let _ = join.join();
        }
        if let Ok(mut threads) = self.threads.lock() {
            if let Some(record) = threads.iter_mut().find(|record| record.handle == handle) {
                record.finished = true;
            }
        }
        received
            .map_err(|error| CpuError::Host(format!("WaitForSingleObject: {error}")))?
            .map_err(|error| CpuError::Host(format!("the guest thread failed: {error}")))?;
        Ok(WAIT_OBJECT_0)
    }

    fn close(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let mut threads = self
            .threads
            .lock()
            .map_err(|_| CpuError::Host("the guest thread table is poisoned".to_owned()))?;
        let Some(index) = threads.iter().position(|record| record.handle == handle) else {
            drop(threads);
            let mut events = self
                .events
                .lock()
                .map_err(|_| CpuError::Host("the guest event table is poisoned".to_owned()))?;
            let Some(index) = events.iter().position(|event| event.handle == handle) else {
                drop(events);
                let mut semaphores = self.semaphores.lock().map_err(|_| {
                    CpuError::Host("the guest semaphore table is poisoned".to_owned())
                })?;
                let Some(index) = semaphores.iter().position(|item| item.handle == handle) else {
                    drop(semaphores);
                    let mut mutexes = self.mutexes.lock().map_err(|_| {
                        CpuError::Host("the guest mutex table is poisoned".to_owned())
                    })?;
                    let Some(index) = mutexes.iter().position(|item| item.handle == handle) else {
                        return Ok(0);
                    };
                    mutexes.remove(index);
                    self.mutex_condition.notify_all();
                    return Ok(1);
                };
                semaphores.remove(index);
                return Ok(1);
            };
            events.remove(index);
            return Ok(1);
        };
        let record = threads.remove(index);
        if let Some(join) = record.join {
            if record.finished {
                let _ = join.join();
            }
        }
        Ok(1)
    }

    fn create_event(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        if trace_enabled() {
            eprintln!(
                "[EVENT] CreateEvent manual={} signaled={} handle base=0x{:x}",
                arguments.get(1).copied().unwrap_or(0) != 0,
                arguments.get(2).copied().unwrap_or(0) != 0,
                self.next_event_handle
                    .load(std::sync::atomic::Ordering::Relaxed)
            );
        }
        if arguments.get(3).copied().unwrap_or(0) != 0 {
            return Err(CpuError::Host(
                "kernel32!CreateEventW: named events are not implemented".to_owned(),
            ));
        }
        self.create_event_handle(
            arguments.get(1).copied().unwrap_or(0) != 0,
            arguments.get(2).copied().unwrap_or(0) != 0,
        )
    }

    fn create_event_handle(&self, manual: bool, signaled: bool) -> Result<u64, CpuError> {
        let handle = self.next_event_handle.fetch_add(1, Ordering::Relaxed);
        self.events
            .lock()
            .map_err(|_| CpuError::Host("the guest event table is poisoned".to_owned()))?
            .push(GuestEvent {
                handle,
                manual,
                signaled,
            });
        if trace_enabled() {
            eprintln!(
                "[EVENT] created handle=0x{:x} manual={} signaled={}",
                handle, manual, signaled
            );
        }
        Ok(handle)
    }

    fn create_mutex(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        if arguments.get(2).copied().unwrap_or(0) != 0 {
            return Err(CpuError::Host(
                "kernel32!CreateMutex: named mutexes are not implemented".to_owned(),
            ));
        }
        let initial_owner = arguments.get(1).copied().unwrap_or(0) != 0;
        let handle = self.next_event_handle.fetch_add(1, Ordering::Relaxed);
        let owner = initial_owner.then(|| CURRENT_THREAD_ID.with(std::cell::Cell::get));
        self.mutexes
            .lock()
            .map_err(|_| CpuError::Host("the guest mutex table is poisoned".to_owned()))?
            .push(GuestMutex {
                handle,
                owner,
                count: u32::from(initial_owner),
            });
        if trace_enabled() {
            eprintln!("[MUTEX] created handle=0x{handle:x} initial_owner={initial_owner}");
        }
        Ok(handle)
    }

    fn wait_mutex(&self, handle: u64, timeout: u32) -> Result<u64, CpuError> {
        let current = CURRENT_THREAD_ID.with(std::cell::Cell::get);
        let mut mutexes = self
            .mutexes
            .lock()
            .map_err(|_| CpuError::Host("the guest mutex table is poisoned".to_owned()))?;
        let deadline = (u64::from(timeout) != INFINITE)
            .then(|| std::time::Instant::now() + Duration::from_millis(u64::from(timeout)));
        loop {
            self.fatal_wait_error()?;
            let mutex = mutexes
                .iter_mut()
                .find(|mutex| mutex.handle == handle)
                .ok_or_else(|| {
                    CpuError::Host(format!("WaitForSingleObject: handle {handle} is not open"))
                })?;
            if mutex.owner.is_none() {
                mutex.owner = Some(current);
                mutex.count = 1;
                if trace_enabled() {
                    eprintln!("[MUTEX] wait handle=0x{handle:x} thread={current} acquired");
                }
                return Ok(WAIT_OBJECT_0);
            }
            if mutex.owner == Some(current) {
                mutex.count = mutex.count.saturating_add(1);
                if trace_enabled() {
                    eprintln!(
                        "[MUTEX] wait handle=0x{handle:x} thread={current} recursive count={}",
                        mutex.count
                    );
                }
                return Ok(WAIT_OBJECT_0);
            }
            let now = std::time::Instant::now();
            if let Some(deadline) = deadline {
                if now >= deadline {
                    return Ok(WAIT_TIMEOUT);
                }
                let (next, timed_out) = self
                    .mutex_condition
                    .wait_timeout(mutexes, deadline.saturating_duration_since(now))
                    .map_err(|_| CpuError::Host("the guest mutex table is poisoned".to_owned()))?;
                mutexes = next;
                if timed_out.timed_out() && std::time::Instant::now() >= deadline {
                    return Ok(WAIT_TIMEOUT);
                }
            } else {
                mutexes = self
                    .mutex_condition
                    .wait(mutexes)
                    .map_err(|_| CpuError::Host("the guest mutex table is poisoned".to_owned()))?;
            }
        }
    }

    fn release_mutex(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let current = CURRENT_THREAD_ID.with(std::cell::Cell::get);
        let mut mutexes = self
            .mutexes
            .lock()
            .map_err(|_| CpuError::Host("the guest mutex table is poisoned".to_owned()))?;
        let Some(mutex) = mutexes.iter_mut().find(|mutex| mutex.handle == handle) else {
            return Ok(0);
        };
        if mutex.owner != Some(current) {
            return Ok(0);
        }
        mutex.count = mutex.count.saturating_sub(1);
        if mutex.count == 0 {
            mutex.owner = None;
            drop(mutexes);
            self.mutex_condition.notify_all();
        }
        if trace_enabled() {
            eprintln!("[MUTEX] release handle=0x{handle:x} thread={current}");
        }
        Ok(1)
    }

    fn create_semaphore(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        if arguments.get(3).copied().unwrap_or(0) != 0 {
            return Err(CpuError::Host(
                "CreateSemaphore(W/ExW): named semaphores are not implemented".to_owned(),
            ));
        }
        let initial = arguments.get(1).copied().unwrap_or(0) as u32;
        let maximum = arguments.get(2).copied().unwrap_or(0) as u32;
        if maximum == 0 || initial > maximum {
            return Ok(0);
        }
        let handle = self.next_event_handle.fetch_add(1, Ordering::Relaxed);
        self.semaphores
            .lock()
            .map_err(|_| CpuError::Host("the guest semaphore table is poisoned".to_owned()))?
            .push(GuestSemaphore {
                handle,
                count: initial,
                maximum,
            });
        if trace_enabled() {
            eprintln!("[SEM] created handle=0x{handle:x} initial={initial} max={maximum}");
        }
        Ok(handle)
    }

    fn release_semaphore(
        &self,
        arguments: &[u64],
        memory: &mut dyn Memory,
    ) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let release = arguments.get(1).copied().unwrap_or(0) as u32;
        let previous_pointer = arguments.get(2).copied().unwrap_or(0);
        if release == 0 {
            return Ok(0);
        }
        let mut semaphores = self
            .semaphores
            .lock()
            .map_err(|_| CpuError::Host("the guest semaphore table is poisoned".to_owned()))?;
        let Some(semaphore) = semaphores.iter_mut().find(|item| item.handle == handle) else {
            return Ok(0);
        };
        let Some(next) = semaphore.count.checked_add(release) else {
            return Ok(0);
        };
        if next > semaphore.maximum {
            return Ok(0);
        }
        let previous = semaphore.count;
        semaphore.count = next;
        drop(semaphores);
        if previous_pointer != 0 {
            memory.write(previous_pointer, &previous.to_le_bytes())?;
        }
        self.semaphore_condition.notify_all();
        if trace_enabled() {
            eprintln!(
                "[SEM] release handle=0x{handle:x} count={release} previous={previous} now={next}"
            );
        }
        Ok(1)
    }

    fn wait_semaphore(&self, handle: u64, timeout: u32) -> Result<u64, CpuError> {
        let mut semaphores = self
            .semaphores
            .lock()
            .map_err(|_| CpuError::Host("the guest semaphore table is poisoned".to_owned()))?;
        let deadline = (u64::from(timeout) != INFINITE)
            .then(|| std::time::Instant::now() + Duration::from_millis(u64::from(timeout)));
        loop {
            self.fatal_wait_error()?;
            let semaphore = semaphores
                .iter_mut()
                .find(|item| item.handle == handle)
                .ok_or_else(|| {
                    CpuError::Host(format!("WaitForSingleObject: handle {handle} is not open"))
                })?;
            if semaphore.count > 0 {
                semaphore.count -= 1;
                if trace_enabled() {
                    eprintln!("[SEM] wait handle=0x{handle:x} -> WAIT_OBJECT_0");
                }
                return Ok(WAIT_OBJECT_0);
            }
            let Some(deadline) = deadline else {
                semaphores = self.semaphore_condition.wait(semaphores).map_err(|_| {
                    CpuError::Host("the guest semaphore table is poisoned".to_owned())
                })?;
                continue;
            };
            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(WAIT_TIMEOUT);
            }
            let (next, timed_out) = self
                .semaphore_condition
                .wait_timeout(semaphores, deadline.saturating_duration_since(now))
                .map_err(|_| CpuError::Host("the guest semaphore table is poisoned".to_owned()))?;
            semaphores = next;
            if timed_out.timed_out() && std::time::Instant::now() >= deadline {
                return Ok(WAIT_TIMEOUT);
            }
        }
    }

    fn wait_event(&self, handle: u64, timeout: u32) -> Result<u64, CpuError> {
        if trace_enabled() {
            eprintln!("[WAIT] event handle=0x{:x} timeout={}", handle, timeout);
        }
        let mut events = self
            .events
            .lock()
            .map_err(|_| CpuError::Host("the guest event table is poisoned".to_owned()))?;
        let deadline = (u64::from(timeout) != INFINITE)
            .then(|| std::time::Instant::now() + Duration::from_millis(u64::from(timeout)));
        loop {
            self.fatal_wait_error()?;
            let event = events
                .iter_mut()
                .find(|event| event.handle == handle)
                .ok_or_else(|| {
                    CpuError::Host(format!("WaitForSingleObject: handle {handle} is not open"))
                })?;
            if event.signaled {
                if !event.manual {
                    event.signaled = false;
                }
                if trace_enabled() {
                    eprintln!("[WAIT] handle=0x{:x} result=WAIT_OBJECT_0", handle);
                }
                return Ok(WAIT_OBJECT_0);
            }
            let Some(deadline) = deadline else {
                events = self
                    .event_condition
                    .wait(events)
                    .map_err(|_| CpuError::Host("the guest event table is poisoned".to_owned()))?;
                continue;
            };
            let now = std::time::Instant::now();
            if now >= deadline {
                if trace_enabled() {
                    eprintln!("[WAIT] handle=0x{:x} result=WAIT_TIMEOUT", handle);
                }
                return Ok(WAIT_TIMEOUT);
            }
            let (next, timed_out) = self
                .event_condition
                .wait_timeout(events, deadline.saturating_duration_since(now))
                .map_err(|_| CpuError::Host("the guest event table is poisoned".to_owned()))?;
            events = next;
            if timed_out.timed_out() && std::time::Instant::now() >= deadline {
                if trace_enabled() {
                    eprintln!("[WAIT] handle=0x{:x} result=WAIT_TIMEOUT", handle);
                }
                return Ok(WAIT_TIMEOUT);
            }
        }
    }

    /// Signals a guest event by handle without taking the GDK lock. A fence completion thread
    /// uses this path; an event closed before completion is a harmless no-op.
    pub(crate) fn set_event_handle(&self, handle: u64) -> bool {
        let Ok(mut events) = self.events.lock() else {
            return false;
        };
        let Some(event) = events.iter_mut().find(|event| event.handle == handle) else {
            return false;
        };
        event.signaled = true;
        self.event_condition.notify_all();
        true
    }

    pub(crate) fn event_signaled(&self, handle: u64) -> bool {
        self.events
            .lock()
            .map(|events| {
                events
                    .iter()
                    .find(|event| event.handle == handle)
                    .is_some_and(|event| event.signaled)
            })
            .unwrap_or(false)
    }

    pub(crate) fn event_exists(&self, handle: u64) -> bool {
        self.events
            .lock()
            .map(|events| events.iter().any(|event| event.handle == handle))
            .unwrap_or(false)
    }

    fn set_event(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        if trace_enabled() {
            eprintln!("[EVENT] SetEvent handle=0x{:x}", handle);
        }
        Ok(u64::from(self.set_event_handle(handle)))
    }

    fn reset_event(&self, arguments: &[u64]) -> Result<u64, CpuError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let mut events = self
            .events
            .lock()
            .map_err(|_| CpuError::Host("the guest event table is poisoned".to_owned()))?;
        let Some(event) = events.iter_mut().find(|event| event.handle == handle) else {
            return Ok(0);
        };
        event.signaled = false;
        Ok(1)
    }

    fn condition(&self, address: u64) -> Result<Arc<GuestCondition>, CpuError> {
        let mut conditions = self
            .conditions
            .lock()
            .map_err(|_| CpuError::Host("the guest condition table is poisoned".to_owned()))?;
        Ok(Arc::clone(conditions.entry(address).or_insert_with(|| {
            Arc::new(GuestCondition {
                state: Mutex::new(ConditionState::default()),
                wake: Condvar::new(),
            })
        })))
    }

    fn wake_condition(&self, address: u64, all: bool) -> Result<u64, CpuError> {
        if address == 0 {
            crate::windows::set_last_error(87); // ERROR_INVALID_PARAMETER
            return Ok(0);
        }
        let condition = self.condition(address)?;
        let mut state = condition
            .state
            .lock()
            .map_err(|_| CpuError::Host("a guest condition is poisoned".to_owned()))?;
        if state.waiters.is_empty() {
            return Ok(1);
        }
        if all {
            state.waiters.clear();
            condition.wake.notify_all();
        } else {
            if let Some(waiter) = state.waiters.iter().next().copied() {
                state.waiters.remove(&waiter);
                condition.wake.notify_one();
            }
        }
        Ok(1)
    }

    /// Windows' atomic condition-variable wait: register before releasing the critical section,
    /// then block on the host condition. The critical section is reacquired before returning, so
    /// the guest's predicate remains protected. No wake is manufactured on timeout.
    fn sleep_condition_cs(
        &self,
        address: u64,
        critical_section: u64,
        timeout: u32,
        memory: &mut dyn Memory,
        gdk: &Arc<Mutex<Gdk>>,
    ) -> Result<u64, CpuError> {
        if address == 0 || critical_section == 0 {
            crate::windows::set_last_error(87); // ERROR_INVALID_PARAMETER
            return Ok(0);
        }
        let condition = self.condition(address)?;
        let mut state = condition
            .state
            .lock()
            .map_err(|_| CpuError::Host("a guest condition is poisoned".to_owned()))?;
        let waiter = state.next_waiter;
        state.next_waiter = state.next_waiter.wrapping_add(1);
        state.waiters.insert(waiter);

        // Registering the waiter while still holding the critical section closes the lost-wake
        // race: a waker cannot set the predicate and call WakeAll until the guest section is
        // released, which happens after the registration above.
        let released = {
            let mut gdk = gdk
                .lock()
                .map_err(|_| CpuError::Host("the GDK state is poisoned".to_owned()))?;
            gdk.leave_critical_section(memory, &[critical_section])
                .map_err(|error| CpuError::Host(format!("SleepConditionVariableCS: {error}")))?
        };
        if !released.1.is_success() {
            state.waiters.remove(&waiter);
            crate::windows::set_last_error(87); // ERROR_INVALID_PARAMETER
            return Ok(0);
        }

        let deadline = (u64::from(timeout) != INFINITE)
            .then(|| std::time::Instant::now() + Duration::from_millis(u64::from(timeout)));
        let mut timed_out = false;
        while state.waiters.contains(&waiter) {
            self.fatal_wait_error()?;
            let Some(deadline) = deadline else {
                state = condition
                    .wake
                    .wait(state)
                    .map_err(|_| CpuError::Host("a guest condition is poisoned".to_owned()))?;
                continue;
            };
            let now = std::time::Instant::now();
            if now >= deadline {
                timed_out = true;
                break;
            }
            let (next, outcome) = condition
                .wake
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .map_err(|_| CpuError::Host("a guest condition is poisoned".to_owned()))?;
            state = next;
            if outcome.timed_out() && std::time::Instant::now() >= deadline {
                timed_out = true;
                break;
            }
        }
        state.waiters.remove(&waiter);
        drop(state);

        // Reacquire the guest critical section even after a timeout, as Windows does. The
        // single-thread CRT path never contends; a real waker can still hold the section while
        // this thread wakes, so retry without holding the GDK mutex. This is not a fake success:
        // the wait result is real and the guest state is written by the normal enter path.
        loop {
            self.fatal_wait_error()?;
            let entered = {
                let mut gdk = gdk
                    .lock()
                    .map_err(|_| CpuError::Host("the GDK state is poisoned".to_owned()))?;
                gdk.enter_critical_section(memory, &[critical_section])
                    .map_err(|error| CpuError::Host(format!("SleepConditionVariableCS: {error}")))?
            };
            match entered.1 {
                GdkStatus::Success => break,
                GdkStatus::Contended | GdkStatus::NotSupported(_) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                status => {
                    return Err(CpuError::Host(format!(
                        "SleepConditionVariableCS: could not reacquire the critical section ({})",
                        status.label()
                    )));
                }
            }
        }

        if timed_out {
            crate::windows::set_last_error(1460); // ERROR_TIMEOUT
            if trace_enabled() {
                eprintln!(
                    "[CV] SleepConditionVariableCS cv=0x{:x} cs=0x{:x} timeout={} -> TIMEOUT",
                    address, critical_section, timeout
                );
            }
            Ok(0)
        } else {
            crate::windows::set_last_error(0);
            if trace_enabled() {
                eprintln!(
                    "[CV] SleepConditionVariableCS cv=0x{:x} cs=0x{:x} -> WAKE",
                    address, critical_section
                );
            }
            Ok(1)
        }
    }
}

/// Optional, environment-controlled diagnostics for the real GTA VI trace. The output is concise
/// and disabled unless `ARCANE_TRACE` is set, so normal tests and library callers see nothing.
fn trace_enabled() -> bool {
    std::env::var_os("ARCANE_TRACE").is_some()
}

/// Whether `function` is one of the kernel32 thread exports this runtime implements.
pub fn is_thread_export(module: &str, function: &str) -> bool {
    let module = gdk::normalize_module(module);
    (module == "kernel32"
        || module.starts_with("api-ms-win-core-synch-")
        || module.starts_with("api-ms-win-core-processthreads-")
        || module.starts_with("api-ms-win-core-processtopology-")
        || module.starts_with("api-ms-win-core-handle-"))
        && matches!(
            function,
            "CreateThread"
                | "OpenThread"
                | "GetThreadId"
                | "ResumeThread"
                | "SetThreadPriority"
                | "GetThreadPriority"
                | "SetProcessPriorityBoost"
                | "GetProcessPriorityBoost"
                | "SetThreadPriorityBoost"
                | "GetThreadPriorityBoost"
                | "GetThreadGroupAffinity"
                | "SetThreadGroupAffinity"
                | "SetThreadIdealProcessorEx"
                | "SetThreadAffinityMask"
                | "CreateEventW"
                | "CreateEventA"
                | "CreateMutexW"
                | "CreateMutexA"
                | "ReleaseMutex"
                | "CreateSemaphoreExW"
                | "CreateSemaphoreW"
                | "ReleaseSemaphore"
                | "SetEvent"
                | "ResetEvent"
                | "WaitForSingleObject"
                | "WaitForSingleObjectEx"
                | "CloseHandle"
                | "GetCurrentThreadId"
                | "Sleep"
        )
}

/// Records the API's own success/failure contract instead of assuming every non-panicking
/// thread/service call succeeded. A guest can legitimately observe a failed handle or wait.
fn thread_call_status(function: &str, value: u64) -> GdkStatus {
    let failed = match function {
        "CreateThread" | "OpenThread" | "CreateEventW" | "CreateEventA" | "CreateMutexW"
        | "CreateMutexA" | "CreateSemaphoreExW" | "CreateSemaphoreW" | "CloseHandle"
        | "SetEvent" | "ResetEvent" | "ReleaseMutex" | "ReleaseSemaphore" => value == 0,
        "WaitForSingleObject" | "WaitForSingleObjectEx" | "ResumeThread" => {
            value == u64::from(u32::MAX)
        }
        "SetThreadPriority" | "SetProcessPriorityBoost" | "SetThreadPriorityBoost" => value == 0,
        "SetThreadIdealProcessorEx" | "SetThreadAffinityMask" => value == 0,
        "GetThreadPriority" => value == 0x7fff_ffff,
        "GetProcessPriorityBoost" | "GetThreadPriorityBoost" => value == 0,
        "GetThreadId" => value == 0,
        "GetThreadGroupAffinity" | "SetThreadGroupAffinity" => value == 0,
        _ => false,
    };
    if failed {
        GdkStatus::Failure
    } else {
        GdkStatus::Success
    }
}

/// Floating-point CRT math uses the Microsoft x64 convention: arguments arrive in XMM0..XMM3
/// and the scalar result returns in XMM0. The generic integer dispatcher cannot represent that,
/// so these exports are executed from the guest register state directly.
fn crt_math(function: &str, state: &mut GuestState) -> Option<Result<(), CpuError>> {
    let x = f32::from_bits(state.xmm[0] as u32);
    let y = f32::from_bits(state.xmm[1] as u32);
    let single = match function {
        "tanf" => x.tan(),
        "sinf" => x.sin(),
        "cosf" => x.cos(),
        "atanf" => x.atan(),
        "asinf" => x.asin(),
        "acosf" => x.acos(),
        "sqrtf" => x.sqrt(),
        "fabsf" => x.abs(),
        "floorf" => x.floor(),
        "ceilf" => x.ceil(),
        "truncf" => x.trunc(),
        "expf" => x.exp(),
        "exp2f" => x.exp2(),
        "logf" => x.ln(),
        "log2f" => x.log2(),
        "log10f" => x.log10(),
        "powf" => x.powf(y),
        "fmodf" => x % y,
        "atan2f" => x.atan2(y),
        "fminf" => x.min(y),
        "fmaxf" => x.max(y),
        _ => {
            let x = f64::from_bits(state.xmm[0] as u64);
            let y = f64::from_bits(state.xmm[1] as u64);
            let value = match function {
                "tan" => x.tan(),
                "sin" => x.sin(),
                "cos" => x.cos(),
                "atan" => x.atan(),
                "asin" => x.asin(),
                "acos" => x.acos(),
                "sqrt" => x.sqrt(),
                "fabs" => x.abs(),
                "floor" => x.floor(),
                "ceil" => x.ceil(),
                "exp" => x.exp(),
                "log" => x.ln(),
                "pow" => x.powf(y),
                "fmod" => x % y,
                "atan2" => x.atan2(y),
                _ => return None,
            };
            state.xmm[0] = u128::from(value.to_bits());
            state.registers[GuestState::RAX] = 0;
            return Some(Ok(()));
        }
    };
    state.xmm[0] = u128::from(single.to_bits());
    state.registers[GuestState::RAX] = 0;
    Some(Ok(()))
}

/// CRT string-to-floating-point conversions (`strtod`, `strtof`, `atof`). Like the CRT math
/// exports the result returns in XMM0; the integer conversions return in RAX and run in
/// `windows`. The end pointer (when non-null) receives the first byte after the number.
fn crt_number(
    function: &str,
    state: &mut GuestState,
    memory: &mut dyn Memory,
    arguments: &[u64],
) -> Option<Result<(), CpuError>> {
    let single = match function {
        "strtod" | "atof" => false,
        "strtof" => true,
        _ => return None,
    };
    let string = arguments.first().copied().unwrap_or(0);
    let endptr = if matches!(function, "strtod" | "strtof") {
        arguments.get(1).copied().unwrap_or(0)
    } else {
        0
    };
    Some(match crate::windows::strtod_parse(memory, string, endptr) {
        Ok((value, _status)) => {
            state.xmm[0] = if single {
                u128::from((value as f32).to_bits())
            } else {
                u128::from(value.to_bits())
            };
            state.registers[GuestState::RAX] = 0;
            Ok(())
        }
        Err(error) => Err(CpuError::Host(format!("{function}: {error}"))),
    })
}

/// How many arguments an export takes, so only real arguments are read from the stack.
pub fn argument_count(module: &str, function: &str) -> usize {
    match function {
        "InitializeConditionVariable" | "WakeConditionVariable" | "WakeAllConditionVariable" => {
            return 1;
        }
        "SleepConditionVariableCS" => return 3,
        "AddVectoredExceptionHandler" => return 2,
        "RemoveVectoredExceptionHandler" => return 1,
        "RaiseException" => return 4,
        _ => {}
    }
    if gdk::normalize_module(module) == "gameinput" {
        if function == "GameInputCreate" {
            return 1;
        }
        if let Some(count) = gdk::gameinput_argument_count(function) {
            return count;
        }
    }
    if gdk::normalize_module(module) == "xcrdapi" {
        // `DStorageGetFactory(REFIID riid, void **ppv)` and the observed factory methods. The
        // export has a real provider now; the probe path is no longer what answers it.
        if let Some(count) = gdk::dstorage_argument_count(function) {
            return count;
        }
    }
    #[cfg(target_os = "macos")]
    if gdk::normalize_module(module) == "d3d12_xs" {
        if let Some(count) = gdk::d3d12_argument_count(function) {
            return count;
        }
    }
    if is_thread_export(module, function) {
        return match function {
            "CreateThread" => 6,
            "OpenThread" => 3,
            "GetThreadId" => 1,
            "ResumeThread" => 1,
            "SetThreadPriority" => 2,
            "GetThreadPriority" => 1,
            "SetProcessPriorityBoost" | "GetProcessPriorityBoost" => 2,
            "SetThreadPriorityBoost" | "GetThreadPriorityBoost" => 2,
            "GetThreadGroupAffinity" => 2,
            "SetThreadGroupAffinity" => 3,
            "SetThreadIdealProcessorEx" => 3,
            "SetThreadAffinityMask" => 2,
            "CreateEventW" | "CreateEventA" => 4,
            "CreateMutexW" | "CreateMutexA" => 3,
            "ReleaseMutex" => 1,
            "CreateSemaphoreExW" => 6,
            "CreateSemaphoreW" => 4,
            "ReleaseSemaphore" => 3,
            "SetEvent" | "ResetEvent" => 1,
            "WaitForSingleObject" => 2,
            "WaitForSingleObjectEx" => 3,
            "CloseHandle" | "Sleep" => 1,
            "GetCurrentThreadId" => 0,
            _ => 0,
        };
    }
    if crate::windows::is_module(module) {
        if let Some(count) = crate::windows::argument_count(function) {
            return count;
        }
        // qsort is not a provider yet, but its probe must still show the UCRT arguments:
        // base, count, element width and comparator.
        if function == "qsort" {
            return 4;
        }
    }
    match (gdk::normalize_module(module).as_str(), function) {
        (_, "malloc") | (_, "_malloc_base") | (_, "free") | (_, "_free_base") => 1,
        (_, "calloc") | (_, "_calloc_base") | (_, "realloc") | (_, "_realloc_base") => 2,
        ("xmem", "XMemVirtualAlloc") => 5,
        ("xmem", "XMemVirtualFree") => 3,
        ("xmem", "XMemAllocatePhysicalPages")
        | ("xmem", "XMemMapPhysicalPages")
        | ("xmem", "XMemMapPhysicalPagesScatter") => 3,
        ("xmem", "XMemFreePhysicalPages") => 2,
        ("xmem", "XMemAlloc") | ("xmem", "XMemAllocDefault") => 2,
        ("xmem", "XMemFree") | ("xmem", "XMemFreeDefault") => 2,
        ("xmem", "XMemGetStats") => 1,
        ("xg_xs", "XGSuggestSwizzleMode") => 3,
        ("xg_xs", "XGCreateTextureComputer") => 2,
        ("xg_xs", function) if crate::d3d12::is_texture_computer_method(function) => {
            crate::d3d12::texture_computer_argument_count(function).unwrap_or(0)
        }
        ("xgameruntime", "XGameGetXboxTitleId") => 1,
        ("xgameruntime", "InitializeApiImpl") => 2,
        ("xgameruntime", "InitializeApiImplEx") => 3,
        ("xgameruntime", "InitializeApiImplEx2") => 4,
        ("xgameruntime", "QueryApiImpl") => 3,
        ("xgameruntime", "UninitializeApiImpl") => 0,
        ("xgameruntime", "XErrorReport") => 2,
        ("xgameruntime", "QueryInterface") => 3,
        ("xgameruntime", "AddRef") | ("xgameruntime", "Release") => 1,
        ("xgameruntime", "XThreadSetTimeSensitive") => 2,
        ("xgameruntime", "XThreadIsTimeSensitive")
        | ("xgameruntime", "XThreadAssertNotTimeSensitive") => 1,
        ("xgameruntime", "XTaskQueueCreate") => 4,
        ("xgameruntime", "XTaskQueueGetPort") => 4,
        ("xgameruntime", "XTaskQueueDuplicateHandle") => 3,
        ("xgameruntime", "XTaskQueueDispatch") => 4,
        ("xgameruntime", "XTaskQueueCloseHandle")
        | ("xgameruntime", "XTaskQueueGetCurrentProcessTaskQueue")
        | ("xgameruntime", "XTaskQueueSetCurrentProcessTaskQueue")
        | ("xgameruntime", "XTaskQueueIsEmpty") => 2,
        ("xgameruntime", "XTaskQueueTerminate") => 5,
        ("kernel32", "CreateThread") => 6,
        ("kernel32", "CreateEventW") | ("kernel32", "CreateEventA") => 4,
        ("kernel32", "SetEvent") | ("kernel32", "ResetEvent") => 1,
        ("kernel32", "WaitForSingleObject") => 2,
        ("kernel32", "WaitForSingleObjectEx") => 3,
        ("kernel32", "CloseHandle") => 1,
        ("kernel32", "GetCurrentThreadId") => 0,
        ("kernel32", "Sleep") => 1,
        (_, "D3D12ConfigureVirtualMemoryX") => 1,
        (_, function) if function.starts_with("D3D12X") => 3,
        _ => 0,
    }
}

fn canonical_thread(threads: &[GuestThread], handle: u64) -> Option<usize> {
    let canonical = threads
        .iter()
        .find(|thread| thread.handle == handle)?
        .canonical;
    threads.iter().position(|thread| thread.handle == canonical)
}

fn write_group_affinity(
    memory: &mut dyn Memory,
    pointer: u64,
    group: u16,
    mask: u64,
) -> Result<(), CpuError> {
    let mut affinity = [0_u8; 16];
    affinity[..2].copy_from_slice(&group.to_le_bytes());
    affinity[8..16].copy_from_slice(&mask.to_le_bytes());
    memory
        .write(pointer, &affinity)
        .map_err(|_| CpuError::Host(format!("cannot write GROUP_AFFINITY at 0x{pointer:x}")))
}

/// Reads one Microsoft x64 argument: the first four from registers, the rest from the stack
/// after the shadow space. A guest stack address that cannot supply eight bytes is an error.
fn read_argument(memory: &dyn Memory, state: &GuestState, index: usize) -> Result<u64, CpuError> {
    if let Some(register) = ARGUMENT_REGISTERS.get(index) {
        return Ok(state.registers[*register]);
    }
    let offset = (index - ARGUMENT_REGISTERS.len()) as u64;
    let address = state
        .rsp()
        .checked_add(SHADOW_SPACE)
        .and_then(|base| base.checked_add(offset * 8))
        .ok_or_else(|| CpuError::Host("the guest stack address overflows".to_owned()))?;
    let mut bytes = [0_u8; 8];
    memory
        .read(address, &mut bytes)
        .map_err(|_| CpuError::Host(format!("cannot read guest argument at 0x{address:x}")))?;
    Ok(u64::from_le_bytes(bytes))
}

/// Fills an AMD64 `CONTEXT` with the live guest register state for `RtlCaptureContext`.
///
/// The layout is the documented x64 CONTEXT: control fields at 0x30, the sixteen integer
/// registers as DWORD64 slots from 0x78, and RIP at 0xf8. Capturing the real state (rather
/// than a canned record) keeps stack-relative feature probes and exception machinery
/// consistent.
fn capture_context(
    state: &GuestState,
    memory: &mut dyn Memory,
    pointer: u64,
) -> Result<(), CpuError> {
    if pointer == 0 {
        return Err(CpuError::Host(
            "RtlCaptureContext needs a non-null CONTEXT pointer".to_owned(),
        ));
    }
    const CONTEXT_SIZE: usize = 0x4d0;
    let mut raw = [0_u8; CONTEXT_SIZE];
    raw[0x30..0x34].copy_from_slice(&0x0010_000f_u32.to_le_bytes());
    raw[0x34..0x38].copy_from_slice(&0x1f80_u32.to_le_bytes());
    raw[0x38..0x3a].copy_from_slice(&0x33_u16.to_le_bytes());
    raw[0x3a..0x3c].copy_from_slice(&0x2b_u16.to_le_bytes());
    raw[0x42..0x44].copy_from_slice(&0x2b_u16.to_le_bytes());
    raw[0x44..0x48].copy_from_slice(&(state.rflags as u32).to_le_bytes());
    let register_offsets = [
        0x78_usize, // RAX
        0x80,       // RCX
        0x88,       // RDX
        0x90,       // RBX
        0x98,       // RSP
        0xa0,       // RBP
        0xa8,       // RSI
        0xb0,       // RDI
        0xb8,       // R8
        0xc0,       // R9
        0xc8,       // R10
        0xd0,       // R11
        0xd8,       // R12
        0xe0,       // R13
        0xe8,       // R14
        0xf0,       // R15
    ];
    for (index, offset) in register_offsets.into_iter().enumerate() {
        raw[offset..offset + 8].copy_from_slice(&state.registers[index].to_le_bytes());
    }
    raw[0xf8..0x100].copy_from_slice(&state.rip.to_le_bytes());
    memory
        .write(pointer, &raw)
        .map_err(|_| CpuError::Host(format!("cannot write CONTEXT at 0x{pointer:x}")))
}

/// Loads the integer registers, condition flags and instruction pointer from an AMD64 `CONTEXT`
/// back into the live guest state, so a vectored handler that edited the context controls where
/// execution continues after `EXCEPTION_CONTINUE_EXECUTION`.
fn restore_context(
    state: &mut GuestState,
    memory: &dyn Memory,
    pointer: u64,
) -> Result<(), CpuError> {
    const CONTEXT_SIZE: usize = 0x4d0;
    let mut raw = [0_u8; CONTEXT_SIZE];
    memory
        .read(pointer, &mut raw)
        .map_err(|_| CpuError::Host(format!("cannot read CONTEXT at 0x{pointer:x}")))?;
    let register_offsets = [
        0x78_usize, // RAX
        0x80,       // RCX
        0x88,       // RDX
        0x90,       // RBX
        0x98,       // RSP
        0xa0,       // RBP
        0xa8,       // RSI
        0xb0,       // RDI
        0xb8,       // R8
        0xc0,       // R9
        0xc8,       // R10
        0xd0,       // R11
        0xd8,       // R12
        0xe0,       // R13
        0xe8,       // R14
        0xf0,       // R15
    ];
    for (index, offset) in register_offsets.into_iter().enumerate() {
        state.registers[index] = u64::from_le_bytes(
            raw[offset..offset + 8]
                .try_into()
                .expect("context register"),
        );
    }
    // CF, PF, AF, ZF, SF, DF and OF are the status flags a handler can change.
    let rflags = u32::from_le_bytes(raw[0x44..0x48].try_into().expect("context flags"));
    state.rflags = (state.rflags & !0xcd5) | (u64::from(rflags) & 0xcd5);
    state.rip = u64::from_le_bytes(raw[0xf8..0x100].try_into().expect("context rip"));
    Ok(())
}

/// The stop for a software-raised guest exception that no vectored handler continued.
fn unhandled_guest_exception(
    code: u32,
    flags: u32,
    count: usize,
    address: u64,
    handlers: usize,
) -> CpuError {
    CpuError::Host(format!(
        "unhandled guest exception 0x{code:08x} (flags 0x{flags:x}, {count} parameter(s)) raised at 0x{address:x}; {handlers} vectored handler(s) registered, none continued execution"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imports::ImportSymbol;
    use crate::loader::{load_path, LoadOptions};
    use crate::tls::TlsLayout;
    use std::path::PathBuf;

    /// Guest memory addressed by offset, for handler tests.
    struct Bytes(Vec<u8>);

    impl Memory for Bytes {
        fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
            let start = usize::try_from(address)
                .map_err(|_| CpuError::Host(format!("bad guest address 0x{address:x}")))?;
            let end = start
                .checked_add(out.len())
                .ok_or_else(|| CpuError::Host(format!("bad guest address 0x{address:x}")))?;
            if end > self.0.len() {
                return Err(CpuError::Host(format!(
                    "guest address 0x{address:x} cannot supply {} byte(s)",
                    out.len()
                )));
            }
            out.copy_from_slice(&self.0[start..end]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
            let start = usize::try_from(address)
                .map_err(|_| CpuError::Host(format!("bad guest address 0x{address:x}")))?;
            let end = start
                .checked_add(bytes.len())
                .ok_or_else(|| CpuError::Host(format!("bad guest address 0x{address:x}")))?;
            if end > self.0.len() {
                return Err(CpuError::Host(format!(
                    "guest address 0x{address:x} cannot take {} byte(s)",
                    bytes.len()
                )));
            }
            self.0[start..end].copy_from_slice(bytes);
            Ok(())
        }
    }

    fn symbol(module: &str, name: &str, token: Option<u64>) -> ImportSymbol {
        ImportSymbol {
            module: module.to_owned(),
            name: Some(name.to_owned()),
            ordinal: None,
            slot: 0x1000,
            token,
            probe: false,
            binding: if token.is_some() {
                BindingKind::HostStub
            } else {
                BindingKind::Unbound
            },
            status: if token.is_some() {
                ImportStatus::Bound
            } else {
                ImportStatus::Unresolved("no host implementation".to_owned())
            },
        }
    }

    fn report(symbols: Vec<ImportSymbol>) -> ImportReport {
        ImportReport {
            modules: symbols
                .iter()
                .map(|symbol| symbol.module.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
            bound: symbols
                .iter()
                .filter(|symbol| {
                    !symbol.probe && symbol.token.is_some() && symbol.status == ImportStatus::Bound
                })
                .count(),
            partial: symbols
                .iter()
                .filter(|symbol| matches!(symbol.status, ImportStatus::Partial(_)))
                .count(),
            unresolved: symbols
                .iter()
                .filter(|symbol| {
                    symbol.probe
                        || symbol.token.is_none()
                        || !matches!(
                            symbol.status,
                            ImportStatus::Bound | ImportStatus::Partial(_)
                        )
                })
                .count(),
            probes: symbols.iter().filter(|symbol| symbol.probe).count(),
            guest_exports: symbols
                .iter()
                .filter(|symbol| symbol.binding == BindingKind::GuestExport)
                .count(),
            symbols,
            truncated: false,
        }
    }

    fn gdk() -> Gdk {
        Gdk::new(0x1234_5678, crate::gdk::HEAP_GUEST_BASE, 0x4_0000)
    }

    #[test]
    fn a_worker_failure_interrupts_a_blocked_event_wait_and_keeps_the_first_cause() {
        use std::sync::mpsc;

        let runtime = Arc::new(ThreadRuntime::new(Arc::new(Vec::<Route>::new())));
        let handle = test_event(&runtime, false, false);
        let (started, started_receiver) = mpsc::channel();
        let waiter = {
            let runtime = Arc::clone(&runtime);
            std::thread::spawn(move || {
                started.send(()).expect("started");
                let began = std::time::Instant::now();
                let result = runtime.wait_event(handle, INFINITE as u32);
                (result, began.elapsed())
            })
        };
        started_receiver
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("waiter entered the event wait");
        std::thread::sleep(std::time::Duration::from_millis(30));
        runtime.record_fatal("unsupported opcode 0x0e at 0x145c5ff9d".to_owned());
        runtime.record_fatal("later error".to_owned());
        let (result, elapsed) = waiter.join().expect("waiter");
        let error = result
            .expect_err("a fatal worker must stop the wait")
            .to_string();
        assert!(
            error.contains("guest thread failed: unsupported opcode 0x0e at 0x145c5ff9d"),
            "{error}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "the blocking wait was not interrupted promptly: {elapsed:?}"
        );
        assert_eq!(
            runtime.fatal_error().as_deref(),
            Some("unsupported opcode 0x0e at 0x145c5ff9d")
        );
    }

    #[test]
    fn gameinput_vtable_metadata_matches_the_legacy_v0_header() {
        // GTA VI's callback call fits the v0 slot 9 (RegisterDeviceCallback), not the v2 slot 9
        // (RegisterSystemButtonCallback). The exposed object must therefore be the legacy v0
        // interface whose raw GameInputCreate export returns it directly.
        assert_eq!(gdk::GAMEINPUT_METHODS.len(), 22);
        assert_eq!(gdk::GAMEINPUT_METHODS[9], "RegisterDeviceCallback");
        assert!(!gdk::GAMEINPUT_METHODS.contains(&"RegisterSystemButtonCallback"));
        assert_eq!(
            argument_count("api-ms-win-crt-utility-l1-1-0.dll", "qsort"),
            4
        );
        assert_eq!(argument_count("GameInput.dll", "GameInputCreate"), 1);
        assert_eq!(argument_count("GameInput.dll", "GetCurrentReading"), 4);
        assert_eq!(argument_count("GameInput.dll", "GetNextReading"), 5);
        assert_eq!(argument_count("GameInput.dll", "GetTemporalReading"), 4);
        assert_eq!(
            argument_count("GameInput.dll", "RegisterReadingCallback"),
            7
        );
        assert_eq!(argument_count("GameInput.dll", "RegisterDeviceCallback"), 8);
        assert_eq!(
            argument_count("GameInput.dll", "RegisterGuideButtonCallback"),
            5
        );
        assert_eq!(
            argument_count("GameInput.dll", "RegisterKeyboardLayoutCallback"),
            5
        );
        assert_eq!(argument_count("GameInput.dll", "UnregisterCallback"), 3);
        assert_eq!(argument_count("GameInput.dll", "FindDeviceFromObject"), 3);
        assert_eq!(argument_count("GameInput.dll", "CreateAggregateDevice"), 3);
        assert_eq!(argument_count("GameInput.dll", "EnableOemDeviceSupport"), 5);
        assert_eq!(argument_count("GameInput.dll", "CreateDispatcher"), 2);
        assert_eq!(
            argument_count("XCRDAPI.dll", "DStorageGetFactory"),
            2,
            "the unresolved probe still reads REFIID and the output pointer"
        );
        assert!(gdk::resolve_export("GameInput.dll", "GameInputCreate").is_ok());
    }

    #[test]
    fn unresolved_dstorage_probe_captures_the_riid_and_arguments() {
        let mut memory = Bytes(vec![0_u8; 0x1000]);
        let guid = [
            0x11, 0x9d, 0x95, 0x62, 0x5f, 0xd4, 0x84, 0x48, 0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2,
            0x43, 0xae,
        ];
        memory.0[0x100..0x110].copy_from_slice(&guid);
        let mut state = GuestState::at(0x141d8e4f5);
        state.registers[1] = 0x100; // RCX: REFIID
        state.registers[2] = 0x200; // RDX: factory out pointer
        let mut probe = ProbeImport {
            module: "XCRDAPI.dll".to_owned(),
            function: "DStorageGetFactory".to_owned(),
        };
        let error = probe
            .call_with_memory(0x14b06e380, &mut state, &mut memory)
            .expect_err("a probe must never return a value");
        let text = error.to_string();
        assert!(text.contains("args=[100, 200]"), "{text}");
        assert!(
            text.contains("riid=62959d11-d45f-4884-a0a3-f7862ea243ae"),
            "{text}"
        );
        assert!(text.contains("guest return 0x141d8e4f5"), "{text}");
    }

    #[test]
    fn unresolved_qsort_probe_captures_four_ucrt_arguments() {
        let mut memory = Bytes(vec![0_u8; 0x1000]);
        let mut state = GuestState::at(0x14227b245);
        state.registers[1] = 0x100; // RCX: base
        state.registers[2] = 0x30; // RDX: count
        state.registers[8] = 0x10; // R8: element width
        state.registers[9] = 0x14258e150; // R9: comparator
        let mut probe = ProbeImport {
            module: "api-ms-win-crt-utility-l1-1-0.dll".to_owned(),
            function: "qsort".to_owned(),
        };
        let error = probe
            .call_with_memory(0x14b077720, &mut state, &mut memory)
            .expect_err("a probe must never return a value");
        let text = error.to_string();
        assert!(text.contains("args=[100, 30, 10, 14258e150]"), "{text}");
        assert!(text.contains("guest return 0x14227b245"), "{text}");
        assert!(text.contains("probe token 0x14b077720"), "{text}");
    }

    fn qsort_keys(loaded: &LoadedXbox, base: u64, count: usize) -> Vec<(u32, u32)> {
        let mut raw = vec![0_u8; count * 16];
        loaded.read(base, &mut raw).expect("read sorted array");
        raw.as_chunks::<16>()
            .0
            .iter()
            .map(|element| {
                assert_eq!(&element[8..16], &[0x5a; 8], "the full element moved");
                (
                    u32::from_le_bytes(element[0..4].try_into().expect("key")),
                    u32::from_le_bytes(element[4..8].try_into().expect("marker")),
                )
            })
            .collect()
    }

    fn write_qsort_keys(loaded: &mut LoadedXbox, base: u64, keys: &[u32]) {
        let mut raw = Vec::with_capacity(keys.len() * 16);
        for (index, key) in keys.iter().enumerate() {
            raw.extend_from_slice(&key.to_le_bytes());
            raw.extend_from_slice(&(0xa000_u32 + index as u32).to_le_bytes());
            raw.extend_from_slice(&[0x5a; 8]);
        }
        loaded.write(base, &raw).expect("write array");
    }

    fn call_qsort(
        handler: &mut GdkImport,
        loaded: &mut LoadedXbox,
        stack: u64,
        base: u64,
        count: u64,
        width: u64,
        comparator: u64,
    ) -> Result<(), CpuError> {
        let mut state = GuestState::at(0x1000);
        state.registers[GuestState::RSP] = stack;
        state.registers[GuestState::RCX] = base;
        state.registers[GuestState::RDX] = count;
        state.registers[GuestState::R8] = width;
        state.registers[GuestState::R9] = comparator;
        handler.call_with_memory(0, &mut state, loaded)?;
        assert_eq!(state.rax(), 0, "qsort is void");
        Ok(())
    }

    #[test]
    fn qsort_runs_the_guest_comparator_and_sorts_in_place() {
        let _guard = crate::loader::tests::SPACE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (path, mut bytes) = crate::loader::tests::write_fixture();
        // .text + 0x10: mov eax, [rcx]; sub eax, [rdx]; ret. The comparator only knows the
        // guest pointers; qsort cannot call a host function masquerading as this code.
        bytes[0x210..0x215].copy_from_slice(&[0x8b, 0x01, 0x2b, 0x02, 0xc3]);
        // .text + 0x20: mov eax, 0x80000000; ret. The sign bit must survive as INT_MIN.
        bytes[0x220..0x226].copy_from_slice(&[0xb8, 0x00, 0x00, 0x00, 0x80, 0xc3]);
        std::fs::write(&path, &bytes).expect("write fixture");
        let mut loaded = crate::loader::load_path(&path, crate::loader::LoadOptions::default())
            .expect("load fixture");
        let stack = loaded.allocate_stack(16).expect("stack");
        let comparator = loaded.image_base + 0x1010;
        let always_less = loaded.image_base + 0x1020;
        let array = loaded
            .space
            .with(|space| {
                space.allocate(
                    0x2_0000,
                    arcane_mem::GUEST_PAGE,
                    Protection::ReadWrite,
                    RegionKind::Custom,
                    "qsort test array",
                )
            })
            .expect("space")
            .expect("array region");
        let mut handler = GdkImport {
            module: "api-ms-win-crt-utility-l1-1-0.dll".to_owned(),
            function: "qsort".to_owned(),
            gdk: Arc::new(Mutex::new(gdk())),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        assert!(
            crate::windows::resolve_export("api-ms-win-crt-utility-l1-1-0.dll", "qsort"),
            "qsort must bind as a provider"
        );

        let cases: Vec<Vec<u32>> = vec![
            vec![1, 2, 3, 4],
            vec![9, 7, 5, 1],
            vec![3, 1, 3, 2, 3, 1],
            (0..257)
                .map(|index| ((index as u32).wrapping_mul(37).wrapping_add(11)) % 97)
                .collect(),
            (0..4096).rev().collect(),
        ];
        for keys in &cases {
            let before = loaded
                .space
                .with(|space| space.regions().len())
                .expect("space");
            write_qsort_keys(&mut loaded, array.start, keys);
            call_qsort(
                &mut handler,
                &mut loaded,
                stack,
                array.start,
                keys.len() as u64,
                16,
                comparator,
            )
            .expect("qsort");
            let sorted = qsort_keys(&loaded, array.start, keys.len());
            assert!(
                sorted.windows(2).all(|pair| pair[0].0 <= pair[1].0),
                "keys are sorted: {sorted:?}"
            );
            for (key, marker) in sorted {
                let original = (marker - 0xa000) as usize;
                assert_eq!(key, keys[original], "the element kept its payload");
            }
            assert_eq!(
                loaded
                    .space
                    .with(|space| space.regions().len())
                    .expect("space"),
                before,
                "qsort releases its temporary comparator stack and sentinel"
            );
        }

        let before = loaded
            .space
            .with(|space| space.regions().len())
            .expect("space");
        call_qsort(&mut handler, &mut loaded, stack, 0, 0, 0, 0).expect("empty");
        call_qsort(&mut handler, &mut loaded, stack, array.start, 1, 16, 0)
            .expect("single element");
        assert_eq!(
            loaded
                .space
                .with(|space| space.regions().len())
                .expect("space"),
            before,
            "no temporary regions are left after empty and single-element calls"
        );

        // A comparator with an always-negative result is still bounded and reaches the guest
        // return sentinel; qsort's order is unspecified for an inconsistent comparator.
        write_qsort_keys(&mut loaded, array.start, &[2, 1]);
        call_qsort(
            &mut handler,
            &mut loaded,
            stack,
            array.start,
            2,
            16,
            always_less,
        )
        .expect("signed comparator result");

        for (case, (base, count, width, comparator)) in [
            (0_u64, 2_u64, 16_u64, comparator),
            (array.start, 2, 16, 0),
            (array.start, 2, 0, comparator),
            (array.start, u64::MAX, 16, comparator),
            (array.start, 2, u64::MAX, comparator),
            // The GPU virtual reserve immediately below the support window is deliberately
            // unmapped, so this is an address in the reservation that cannot be read as an
            // array. (The last bytes of the test array are not a good negative case: qsort's
            // temporary stack may be allocated in the immediately following free run.)
            (loaded.support_window.start - 0x1000, 2, 16, comparator),
        ]
        .into_iter()
        .enumerate()
        {
            let before = loaded
                .space
                .with(|space| space.regions().len())
                .expect("space");
            let error = call_qsort(
                &mut handler,
                &mut loaded,
                stack,
                base,
                count,
                width,
                comparator,
            )
            .expect_err(&format!(
                "invalid qsort case {case} must fail: base=0x{base:x} count={count} width={width} comparator=0x{comparator:x}"
            ));
            assert!(
                error.to_string().contains("qsort"),
                "the failure names qsort: {error}"
            );
            assert_eq!(
                loaded
                    .space
                    .with(|space| space.regions().len())
                    .expect("space"),
                before,
                "a failed qsort still releases its temporary regions"
            );
        }
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn gameinput_vtable_handler_dispatches_the_empty_reading_result() {
        let mut gdk = Gdk::new(0x1234_5678, 0x1_0000, 0x4_0000);
        let mut memory = Bytes(vec![0_u8; 0x5_0000]);
        let created = gdk
            .call(&mut memory, "GameInput.dll", "GameInputCreate", &[0x40])
            .expect("create");
        assert_eq!(created.value, 0);
        let object = u64::from_le_bytes(memory.0[0x40..0x48].try_into().expect("object"));
        assert_ne!(object, 0, "GameInputCreate returned a null object");
        let mut state = GuestState::at(0x1000);
        state.registers[1] = object; // RCX: this.
        state.registers[2] = 0; // RDX: any-device filter.
        state.registers[8] = 0; // R8: any-input-kind filter.
        state.registers[9] = 0x80; // R9: reading out-pointer.
        let mut handler = GdkImport {
            module: "GameInput.dll".to_owned(),
            function: "GetCurrentReading".to_owned(),
            gdk: Arc::new(Mutex::new(gdk)),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        handler
            .call_with_memory(gdk::gameinput_token(4), &mut state, &mut memory)
            .expect("vtable token dispatches");
        assert_eq!(state.rax(), 0x838a_0003, "GAMEINPUT_E_READING_NOT_FOUND");
        assert_eq!(&memory.0[0x80..0x88], &0_u64.to_le_bytes());
    }

    /// A synthetic guest executes real x64 call instructions through the legacy v0 GameInput
    /// object: create, QueryInterface, read with no device, register a device callback, and
    /// unregister it. This proves the vtable slots and register/stack argument convention, not
    /// merely that the host methods can be called directly.
    #[test]
    fn a_synthetic_guest_uses_the_legacy_gameinput_vtable() {
        const CREATE_TOKEN: u64 = 0x1_5000_0000;
        const CODE: u64 = 0x1000;
        const STACK_TOP: u64 = 0x8000;
        let gdk = Arc::new(Mutex::new(Gdk::new(0x1234_5678, 0x1_0000, 0x4_0000)));
        let mut memory = Bytes(vec![0_u8; 0x10_0000]);
        let mut code = Vec::new();
        // sub rsp, 0x48 (room for the 5th..8th arguments and shadow space)
        code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x48]);
        // mov rcx, 0x2000; mov rax, CREATE_TOKEN; call rax
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&0x2000_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&CREATE_TOKEN.to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0]);
        // mov rcx, [0x2000]; mov rdx, 0x2100; mov r8, 0x2200; call QueryInterface
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&0x2000_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x09]);
        code.extend_from_slice(&[0x48, 0xBA]);
        code.extend_from_slice(&0x2100_u64.to_le_bytes());
        code.extend_from_slice(&[0x49, 0xB8]);
        code.extend_from_slice(&0x2200_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&gdk::gameinput_token(0).to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0]);
        // mov rcx, [0x2000]; xor edx, edx; xor r8d, r8d; mov r9, 0x2300; call GetCurrentReading
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&0x2000_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x09]);
        code.extend_from_slice(&[0x31, 0xD2, 0x45, 0x31, 0xC0]);
        code.extend_from_slice(&[0x49, 0xB9]);
        code.extend_from_slice(&0x2300_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&gdk::gameinput_token(4).to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0]);
        // mov rcx, 0x2320; mov [rcx], rax (retain the empty-reading HRESULT for the assertion)
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&0x2320_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x89, 0x01]);
        // RegisterDeviceCallback:
        // rcx=this, rdx=null device, r8d=GameInputKindGamepad, r9d=Connected,
        // [rsp+0x20]=NoEnumeration, [rsp+0x28]=context, [rsp+0x30]=callback,
        // [rsp+0x38]=token out.
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&0x2000_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x09]);
        code.extend_from_slice(&[0x31, 0xD2]);
        code.extend_from_slice(&[0x41, 0xB8]);
        code.extend_from_slice(&0x0004_0000_u32.to_le_bytes());
        code.extend_from_slice(&[0x41, 0xB9]);
        code.extend_from_slice(&1_u32.to_le_bytes());
        for (offset, value) in [
            (0x20_u8, 0_u32),
            (0x28, 0x1234),
            (0x30, 0x40_0000),
            (0x38, 0x2400),
        ] {
            code.extend_from_slice(&[0x48, 0xC7, 0x44, 0x24, offset]);
            code.extend_from_slice(&value.to_le_bytes());
        }
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&gdk::gameinput_token(9).to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0]);
        // UnregisterCallback(this, [0x2400], 0). The v0 method takes the timeout argument.
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&0x2000_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x09]);
        code.extend_from_slice(&[0x48, 0xBA]);
        code.extend_from_slice(&0x2400_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x12]);
        code.extend_from_slice(&[0x45, 0x31, 0xC0]);
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&gdk::gameinput_token(13).to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0]);
        // RegisterReadingCallback has a float in the fourth argument slot (XMM3). The fifth,
        // sixth and seventh arguments are therefore context/callback/token at [rsp+0x20],
        // [rsp+0x28] and [rsp+0x30].
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&0x2000_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x09]);
        code.extend_from_slice(&[0x31, 0xD2, 0x45, 0x31, 0xC0, 0x45, 0x31, 0xC9]);
        code.extend_from_slice(&[0x48, 0xC7, 0x44, 0x24, 0x20]);
        code.extend_from_slice(&0x5678_u32.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xC7, 0x44, 0x24, 0x28]);
        code.extend_from_slice(&0x40_0000_u32.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xC7, 0x44, 0x24, 0x30]);
        code.extend_from_slice(&0x2410_u32.to_le_bytes());
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&gdk::gameinput_token(8).to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0]);
        // Unregister the reading callback too; the final RAX is 1 for a live token.
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&0x2000_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x09]);
        code.extend_from_slice(&[0x48, 0xBA]);
        code.extend_from_slice(&0x2410_u64.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x12]);
        code.extend_from_slice(&[0x45, 0x31, 0xC0]);
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&gdk::gameinput_token(13).to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0, 0xF4]);
        memory.0[CODE as usize..CODE as usize + code.len()].copy_from_slice(&code);
        memory.0[0x2100..0x2110].copy_from_slice(&gdk::GAMEINPUT_ID);

        let mut interpreter = Interpreter::new().with_stack_top(STACK_TOP);
        let hosts: [(u64, &str); 6] = [
            (CREATE_TOKEN, "GameInputCreate"),
            (gdk::gameinput_token(0), "QueryInterface"),
            (gdk::gameinput_token(4), "GetCurrentReading"),
            (gdk::gameinput_token(8), "RegisterReadingCallback"),
            (gdk::gameinput_token(9), "RegisterDeviceCallback"),
            (gdk::gameinput_token(13), "UnregisterCallback"),
        ];
        for (token, function) in hosts {
            interpreter.register_host(
                token,
                Box::new(GdkImport {
                    module: "GameInput.dll".to_owned(),
                    function: function.to_owned(),
                    gdk: Arc::clone(&gdk),
                    runtime: None,
                    routes: Arc::new(Vec::<Route>::new()),
                }),
            );
        }
        let run = interpreter
            .execute(&mut memory, CODE)
            .expect("synthetic guest GameInput sequence");
        assert_eq!(
            run.state.rax(),
            1,
            "legacy UnregisterCallback found the token"
        );
        let object = u64::from_le_bytes(memory.0[0x2000..0x2008].try_into().expect("object"));
        assert_ne!(object, 0);
        assert_eq!(
            u64::from_le_bytes(memory.0[0x2200..0x2208].try_into().expect("query result")),
            object,
            "QueryInterface returned the same legacy object"
        );
        assert_eq!(
            u64::from_le_bytes(memory.0[0x2300..0x2308].try_into().expect("reading")),
            0,
            "no synthetic reading is written"
        );
        assert_eq!(
            u64::from_le_bytes(memory.0[0x2320..0x2328].try_into().expect("reading result")),
            0x838a_0003,
            "GAMEINPUT_E_READING_NOT_FOUND"
        );
        assert_ne!(
            u64::from_le_bytes(memory.0[0x2400..0x2408].try_into().expect("token")),
            0,
            "the device callback registration returned a real token"
        );
        assert_ne!(
            u64::from_le_bytes(memory.0[0x2410..0x2418].try_into().expect("token")),
            0,
            "the reading callback registration returned a real token"
        );
        let calls = gdk.lock().expect("gdk").calls().to_vec();
        let names: Vec<&str> = calls.iter().map(|call| call.function.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "GameInputCreate",
                "QueryInterface",
                "GetCurrentReading",
                "RegisterDeviceCallback",
                "UnregisterCallback",
                "RegisterReadingCallback",
                "UnregisterCallback"
            ]
        );
    }

    #[test]
    fn a_guest_export_address_is_never_registered_as_a_host_call() {
        let host_token = 0x1_5000_0000;
        let guest_address = 0x1_9000_1234;
        let mut exported = symbol("msvcp140.dll", "exception_ctor", Some(guest_address));
        exported.binding = BindingKind::GuestExport;
        let imports = report(vec![
            symbol(
                "xgameruntime.dll",
                "XGameRuntimeInitialize",
                Some(host_token),
            ),
            exported,
        ]);
        let mut dispatch = XboxDispatch::new(gdk());
        let mut interpreter = Interpreter::new();
        let installed = dispatch.install_imports(&imports, &mut interpreter);
        assert!(interpreter.has_host(host_token));
        assert!(
            !interpreter.has_host(guest_address),
            "a shipped DLL's code must run, not be intercepted by a host handler"
        );
        assert_eq!(installed.guest_exports, 1);
        assert_eq!(installed.registered, 1);
        assert_eq!(installed.skipped, 0);
        let rendered = installed.render();
        assert!(
            rendered.contains("-> guest export (DLL code, no host handler)"),
            "{rendered}"
        );
    }

    #[test]
    fn install_registers_bound_tokens_and_skips_unresolved_imports() {
        let imports = report(vec![
            symbol(
                "xgameruntime.dll",
                "XGameRuntimeInitialize",
                Some(0x1_5000_0000),
            ),
            symbol("kernel32.dll", "Sleep", None),
        ]);
        let mut dispatch = XboxDispatch::new(gdk());
        let mut interpreter = Interpreter::new();
        let installed = dispatch.install_imports(&imports, &mut interpreter);
        assert_eq!(installed.registered, 1);
        assert_eq!(installed.skipped, 1);
        assert!(!installed.all_registered());
        assert!(installed
            .render()
            .contains("token 0x150000000 -> host handler"));
        assert!(installed
            .render()
            .contains("kernel32.dll!Sleep -> skipped (unresolved"));
    }

    #[test]
    fn a_handler_reads_registers_and_writes_guest_memory() {
        let mut dispatch = XboxDispatch::new(gdk());
        let imports = report(vec![symbol(
            "xgameruntime.dll",
            "XGameGetXboxTitleId",
            Some(0x1_5000_0000),
        )]);
        let mut interpreter = Interpreter::new();
        dispatch.install_imports(&imports, &mut interpreter);

        let mut memory = Bytes(vec![0_u8; 0x100]);
        let mut state = GuestState::at(0x1000);
        state.registers[1] = 0x40; // RCX: the destination pointer.
                                   // The handler is registered with the interpreter; dispatch through the same trait the
                                   // interpreter uses, with memory supplied.
        let mut handler = GdkImport {
            module: "xgameruntime.dll".to_owned(),
            function: "XGameGetXboxTitleId".to_owned(),
            gdk: dispatch.gdk(),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        handler
            .call_with_memory(0x1_5000_0000, &mut state, &mut memory)
            .expect("handler");
        assert_eq!(state.rax(), 0, "S_OK returns zero");
        assert_eq!(&memory.0[0x40..0x44], &0x1234_5678_u32.to_le_bytes());
    }

    /// The resolver's ABI is exercised through the same host-call path the interpreter uses.
    /// The `InitializeApiImplEx2` values are the exact four arguments from the preserved real-title
    /// trace, and `QueryApiImpl` receives two guest GUID pointers plus an out pointer, so a
    /// dispatcher argument-count or stack-slot mistake cannot hide behind direct handler tests.
    #[test]
    fn the_dispatch_layer_delivers_the_resolver_arguments_the_title_used() {
        // The low region holds the GUIDs and out pointer; the heap starts at 0x1_0000, where
        // `QueryApiImpl` writes the XThreadingImpl object and its vtable.
        let mut memory = Bytes(vec![0_u8; 0x5_0000]);
        let mut state = GuestState::at(0x145b_8a604);
        let gdk = Arc::new(Mutex::new(Gdk::new(0x1234_5678, 0x1_0000, 0x4_0000)));
        let mut initialize = GdkImport {
            module: "xgameruntime.dll".to_owned(),
            function: "InitializeApiImplEx2".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        state.registers[GuestState::RCX] = 0x6336_0000_2712;
        state.registers[GuestState::RDX] = 0x65f4_0000_1edd;
        state.registers[GuestState::R8] = 2;
        state.registers[GuestState::R9] = 0;
        initialize
            .call_with_memory(0, &mut state, &mut memory)
            .expect("InitializeApiImplEx2");
        assert_eq!(state.rax(), 0, "S_OK returns zero");
        assert_eq!(
            gdk.lock().expect("gdk").api_impl_versions(),
            Some((0x6336_0000_2712, 0x65f4_0000_1edd, 2))
        );
        assert_eq!(gdk.lock().expect("gdk").api_impl_options(), None);

        memory
            .write(0x100, &crate::gdk::XTHREADING_ID)
            .expect("class id");
        memory
            .write(0x120, &crate::gdk::IID_IUNKNOWN)
            .expect("interface id");
        let mut query = GdkImport {
            module: "xgameruntime.dll".to_owned(),
            function: "QueryApiImpl".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        state.registers[GuestState::RCX] = 0x100;
        state.registers[GuestState::RDX] = 0x120;
        state.registers[GuestState::R8] = 0x200;
        query
            .call_with_memory(0, &mut state, &mut memory)
            .expect("QueryApiImpl");
        assert_eq!(state.rax(), 0, "S_OK returns zero");
        let mut object_bytes = [0_u8; 8];
        memory
            .read(0x200, &mut object_bytes)
            .expect("object pointer");
        let object = u64::from_le_bytes(object_bytes);
        assert_ne!(object, 0, "XThreadingImpl is modelled");
        let mut vtable_bytes = [0_u8; 8];
        memory
            .read(object, &mut vtable_bytes)
            .expect("vtable pointer");
        let vtable = u64::from_le_bytes(vtable_bytes);
        assert_eq!(vtable, object + 16, "the object points at its guest vtable");
        let mut slot_bytes = [0_u8; 8];
        memory.read(vtable, &mut slot_bytes).expect("first slot");
        assert_eq!(
            u64::from_le_bytes(slot_bytes),
            crate::gdk::object_token(0),
            "the first vtable slot is a host-call token"
        );

        let mut add_ref = GdkImport {
            module: "xgameruntime.dll".to_owned(),
            function: "AddRef".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        state.registers[GuestState::RCX] = object;
        add_ref
            .call_with_memory(0, &mut state, &mut memory)
            .expect("AddRef");
        assert_eq!(state.rax(), 2);
        let mut release = GdkImport {
            module: "xgameruntime.dll".to_owned(),
            function: "Release".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        state.registers[GuestState::RCX] = object;
        release
            .call_with_memory(0, &mut state, &mut memory)
            .expect("Release");
        assert_eq!(state.rax(), 1);
    }

    #[test]
    fn the_dispatch_layer_pins_the_two_and_three_argument_initializer_forms() {
        let mut memory = Bytes(vec![0_u8; 0x1000]);
        let mut state = GuestState::at(0x1000);
        let gdk = Arc::new(Mutex::new(gdk()));
        let mut plain = GdkImport {
            module: "xgameruntime.dll".to_owned(),
            function: "InitializeApiImpl".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        state.registers[GuestState::RCX] = 0x11;
        state.registers[GuestState::RDX] = 0x22;
        plain
            .call_with_memory(0, &mut state, &mut memory)
            .expect("InitializeApiImpl");
        assert_eq!(state.rax(), 0);
        assert_eq!(
            gdk.lock().expect("gdk").api_impl_versions(),
            Some((0x11, 0x22, 0))
        );
        let mut ex = GdkImport {
            module: "xgameruntime.dll".to_owned(),
            function: "InitializeApiImplEx".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        state.registers[GuestState::RCX] = 0x33;
        state.registers[GuestState::RDX] = 0x44;
        state.registers[GuestState::R8] = 0x55;
        ex.call_with_memory(0, &mut state, &mut memory)
            .expect("InitializeApiImplEx");
        assert_eq!(state.rax(), 0);
        assert_eq!(
            gdk.lock().expect("gdk").api_impl_versions(),
            Some((0x33, 0x44, 0x55))
        );
    }

    #[test]
    fn an_invalid_guest_pointer_fails_instead_of_writing_host_memory() {
        let mut memory = Bytes(vec![0_u8; 0x10]);
        let mut state = GuestState::at(0x1000);
        state.registers[1] = 0x1000; // Beyond the guest memory.
        let mut handler = GdkImport {
            module: "xgameruntime.dll".to_owned(),
            function: "XGameGetXboxTitleId".to_owned(),
            gdk: Arc::new(Mutex::new(gdk())),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        let error = handler
            .call_with_memory(0, &mut state, &mut memory)
            .unwrap_err();
        assert!(error.to_string().contains("0x1000"), "{error}");
        assert!(error.to_string().contains("title"), "{error}");
    }

    #[test]
    fn a_structured_refusal_is_an_error_not_a_silent_success() {
        let mut memory = Bytes(vec![0_u8; 0x100]);
        let mut state = GuestState::at(0x1000);
        let mut handler = GdkImport {
            module: "d3d12_xs.dll".to_owned(),
            function: "D3D12XCreateDevice".to_owned(),
            gdk: Arc::new(Mutex::new(gdk())),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        let error = handler
            .call_with_memory(0, &mut state, &mut memory)
            .unwrap_err();
        assert!(error.to_string().contains("not implemented"), "{error}");
        assert!(error.to_string().contains("no fake device"), "{error}");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn console_queue_execute_x_reads_its_fifth_stack_argument() {
        let count = argument_count("d3d12_xs.dll", "D3D12CommandQueueExecuteCommandListsX");
        assert_eq!(count, 5);
        assert_eq!(
            argument_count("d3d12_xs.dll", "D3D12CommandQueueSignalX"),
            4
        );
        assert_eq!(
            argument_count("d3d12_xs.dll", "D3D12CommandQueueGetDesc"),
            2
        );
        assert_eq!(
            argument_count("d3d12_xs.dll", "D3D12CommandQueueSuspendX"),
            2
        );
        let mut memory = Bytes(vec![0_u8; 0x100]);
        let mut state = GuestState::at(0x1000);
        state.registers[1] = 0x80;
        state.registers[2] = 1;
        state.registers[8] = 0x40;
        state.registers[9] = 0x1234;
        state.registers[GuestState::RSP] = 0x80;
        memory.0[0x80 + SHADOW_SPACE as usize..0x80 + SHADOW_SPACE as usize + 8]
            .copy_from_slice(&3_u64.to_le_bytes());
        let read: Vec<u64> = (0..count)
            .map(|index| read_argument(&memory, &state, index).expect("argument"))
            .collect();
        assert_eq!(read, [0x80, 1, 0x40, 0x1234, 3][..count]);
    }

    #[test]
    fn arguments_come_from_the_first_four_registers() {
        let mut memory = Bytes(vec![0_u8; 0x100]);
        let mut state = GuestState::at(0x1000);
        state.registers[1] = 0;
        state.registers[2] = 0x1000;
        state.registers[8] = 0x10;
        state.registers[9] = 0;
        for (index, expected) in [(0, 0), (1, 0x1000), (2, 0x10), (3, 0)] {
            assert_eq!(
                read_argument(&memory, &state, index).expect("argument"),
                expected
            );
        }
        // The fifth argument is behind the shadow space.
        state.registers[GuestState::RSP] = 0x80;
        memory.0[0x80 + SHADOW_SPACE as usize..0x80 + SHADOW_SPACE as usize + 8]
            .copy_from_slice(&0x55_u64.to_le_bytes());
        assert_eq!(
            read_argument(&memory, &state, 4).expect("fifth argument"),
            0x55
        );
    }

    #[test]
    fn api_set_thread_aliases_resolve_with_their_microsoft_argument_counts() {
        for (module, function, arguments) in [
            (
                "api-ms-win-core-processthreads-l1-1-0.dll",
                "CreateThread",
                6,
            ),
            ("api-ms-win-core-handle-l1-1-0.dll", "CloseHandle", 1),
            ("api-ms-win-core-synch-l1-1-0.dll", "WaitForSingleObject", 2),
            ("api-ms-win-core-synch-l1-2-0.dll", "Sleep", 1),
        ] {
            assert!(is_thread_export(module, function), "{module}!{function}");
            assert_eq!(argument_count(module, function), arguments);
            crate::gdk::resolve_export(module, function).expect("alias must bind");
        }
    }

    #[test]
    fn api_set_condition_variable_imports_bind_with_their_microsoft_argument_counts() {
        // Bink2Scarlett.dll and msvcp140.dll import these statically; each must bind to a host
        // stub that reaches `condition_call` instead of staying an unresolved probe.
        let module = "api-ms-win-core-synch-l1-2-0.dll";
        for (function, arguments) in [
            ("InitializeConditionVariable", 1),
            ("WakeConditionVariable", 1),
            ("WakeAllConditionVariable", 1),
            ("SleepConditionVariableCS", 3),
        ] {
            crate::gdk::resolve_export(module, function)
                .unwrap_or_else(|reason| panic!("{module}!{function}: {reason}"));
            assert_eq!(
                argument_count(module, function),
                arguments,
                "{module}!{function}"
            );
            assert_eq!(crate::windows::argument_count(function), Some(arguments));
        }
    }

    #[test]
    fn api_set_exception_imports_bind_with_their_microsoft_argument_counts() {
        // Bink2Scarlett.dll registers a vectored exception handler and raises the MSVC
        // thread-name exception from its thread start routine; all three calls must bind.
        for (module, function, arguments) in [
            (
                "api-ms-win-core-errorhandling-l1-1-1.dll",
                "AddVectoredExceptionHandler",
                2,
            ),
            (
                "api-ms-win-core-errorhandling-l1-1-1.dll",
                "RemoveVectoredExceptionHandler",
                1,
            ),
            (
                "api-ms-win-core-errorhandling-l1-1-0.dll",
                "RaiseException",
                4,
            ),
        ] {
            crate::gdk::resolve_export(module, function)
                .unwrap_or_else(|reason| panic!("{module}!{function}: {reason}"));
            assert_eq!(
                argument_count(module, function),
                arguments,
                "{module}!{function}"
            );
            assert_eq!(crate::windows::argument_count(function), Some(arguments));
        }
    }

    #[test]
    fn a_crt_initializer_enters_at_rsp_mod_16_equal_8() {
        for stack in [0x1000_u64, 0xff8] {
            let slot = initializer_return_slot(stack).expect("valid stack");
            assert_eq!(slot % 16, 8, "stack 0x{stack:x}");
            assert!(slot < stack);
        }
    }

    #[test]
    fn initterm_e_runs_a_guest_initializer_and_returns_its_nonzero_result() {
        let _guard = crate::loader::tests::SPACE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (path, _) = crate::loader::tests::write_fixture();
        let mut bytes = crate::loader::tests::fixture();
        // .text callback: mov eax, 9; ret.
        bytes[0x200..0x206].copy_from_slice(&[0xb8, 9, 0, 0, 0, 0xc3]);
        std::fs::write(&path, &bytes).expect("write fixture");
        let mut loaded = crate::loader::load_path(&path, crate::loader::LoadOptions::default())
            .expect("load fixture");
        let table = loaded.image_base + 0x2800;
        loaded
            .write(table, &(loaded.image_base + 0x1000).to_le_bytes())
            .expect("callback pointer");
        let mut handler = GdkImport {
            module: "api-ms-win-crt-runtime-l1-1-0.dll".to_owned(),
            function: "_initterm_e".to_owned(),
            gdk: Arc::new(Mutex::new(gdk())),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        let mut state = GuestState::at(0x1000);
        state.registers[GuestState::RSP] = loaded.heap.start + 0x800;
        state.registers[GuestState::RCX] = table;
        state.registers[GuestState::RDX] = table + 8;
        handler
            .call_with_memory(0, &mut state, &mut loaded)
            .expect("_initterm_e");
        assert_eq!(state.rax(), 9);
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn initterm_runs_every_initializer_through_one_reused_interpreter() {
        let _guard = crate::loader::tests::SPACE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (path, _) = crate::loader::tests::write_fixture();
        let mut bytes = crate::loader::tests::fixture();
        // Three callbacks in .text. Each increments a shared .data counter through a RIP-relative
        // operand, so the counter proves how many entries actually executed. The 12-byte bodies
        // fit in the 0x100-byte text section at 16-byte intervals.
        let code = |target: u64, entry: u64| {
            let next_rip = entry + 11;
            let displacement = i32::try_from(target as i64 - next_rip as i64)
                .expect("counter displacement fits i32");
            let mut body = vec![0xb8, 0, 0, 0, 0, 0xff, 0x05];
            body.extend_from_slice(&displacement.to_le_bytes());
            body.push(0xc3);
            body
        };
        // The fixture's preferred image base; the test loads it with the default options.
        let base = crate::loader::tests::fixture_base();
        let counter = base + 0x2900;
        for (index, offset) in [0x200_usize, 0x210, 0x220].into_iter().enumerate() {
            let entry = base + 0x1000 + (index as u64) * 0x10;
            bytes[offset..offset + 12].copy_from_slice(&code(counter, entry));
        }
        std::fs::write(&path, &bytes).expect("write fixture");
        let mut loaded = crate::loader::load_path(&path, crate::loader::LoadOptions::default())
            .expect("load fixture");
        let image_base = loaded.image_base;
        let table = image_base + 0x2800;
        let entries = [
            image_base + 0x1000,
            image_base + 0x1010,
            image_base + 0x1020,
        ];
        loaded
            .write(table, &entries[0].to_le_bytes())
            .expect("first callback pointer");
        loaded
            .write(table + 8, &entries[1].to_le_bytes())
            .expect("second callback pointer");
        loaded
            .write(table + 16, &entries[2].to_le_bytes())
            .expect("third callback pointer");
        let mut handler = GdkImport {
            module: "api-ms-win-crt-runtime-l1-1-0.dll".to_owned(),
            function: "_initterm".to_owned(),
            gdk: Arc::new(Mutex::new(gdk())),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        let mut state = GuestState::at(0x1000);
        state.registers[GuestState::RSP] = loaded.heap.start + 0x800;
        state.registers[GuestState::RCX] = table;
        state.registers[GuestState::RDX] = table + 24;
        handler
            .call_with_memory(0, &mut state, &mut loaded)
            .expect("_initterm");
        assert_eq!(loaded.read_guest_u32(counter), Some(3));
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn api_set_synch_exports_create_signal_reset_and_time_out_real_events() {
        let runtime = Arc::new(ThreadRuntime::new(Arc::new(Vec::<Route>::new())));
        let gdk = Arc::new(Mutex::new(gdk()));
        let routes = Arc::new(Vec::<Route>::new());
        let mut memory = Bytes(vec![0_u8; 0x100]);
        let mut state = GuestState::at(0x1000);
        state.registers[GuestState::RCX] = 0; // attributes
        state.registers[GuestState::RDX] = 0; // auto-reset
        state.registers[GuestState::R8] = 0; // initially unsignaled
        state.registers[GuestState::R9] = 0; // unnamed
        let module = "api-ms-win-core-synch-l1-1-0.dll";
        let mut create = GdkImport {
            module: module.to_owned(),
            function: "CreateEventW".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: Some(Arc::clone(&runtime)),
            routes: Arc::clone(&routes),
        };
        create
            .call_with_memory(0, &mut state, &mut memory)
            .expect("CreateEventW");
        let handle = state.rax();
        assert_ne!(handle, 0);
        let mut set = GdkImport {
            module: module.to_owned(),
            function: "SetEvent".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: Some(Arc::clone(&runtime)),
            routes: Arc::clone(&routes),
        };
        state.registers[GuestState::RCX] = handle;
        set.call_with_memory(0, &mut state, &mut memory)
            .expect("SetEvent");
        assert_eq!(state.rax(), 1);
        state.registers[GuestState::RCX] = handle;
        state.registers[GuestState::RDX] = 0;
        let mut wait = GdkImport {
            module: module.to_owned(),
            function: "WaitForSingleObject".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: Some(Arc::clone(&runtime)),
            routes: Arc::clone(&routes),
        };
        wait.call_with_memory(0, &mut state, &mut memory)
            .expect("WaitForSingleObject");
        assert_eq!(state.rax(), WAIT_OBJECT_0);
        let mut reset = GdkImport {
            module: module.to_owned(),
            function: "ResetEvent".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: Some(Arc::clone(&runtime)),
            routes,
        };
        state.registers[GuestState::RCX] = handle;
        reset
            .call_with_memory(0, &mut state, &mut memory)
            .expect("ResetEvent");
        state.registers[GuestState::RCX] = handle;
        state.registers[GuestState::RDX] = 0;
        wait.call_with_memory(0, &mut state, &mut memory)
            .expect("timed wait");
        assert_eq!(state.rax(), WAIT_TIMEOUT);
    }

    /// The GDK heap is inside the loaded guest space: an `XMemVirtualAlloc` result can be written
    /// by guest code, sits in a read-write region, and has a real end.
    #[test]
    fn xmem_allocations_are_dereferenceable_inside_the_guest_space() {
        let _guard = crate::loader::tests::SPACE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut bytes = crate::loader::tests::fixture();
        // entry:
        //   xor ecx, ecx
        //   mov edx, 0x100
        //   xor r8d, r8d
        //   xor r9d, r9d
        //   call qword ptr [rip+0xff5]   ; IAT slot of XMemVirtualAlloc at +0x2008
        //   mov dword ptr [rax], 0x2a
        //   hlt
        bytes[0x200..0x219].copy_from_slice(&[
            0x31, 0xc9, 0xba, 0x00, 0x01, 0x00, 0x00, 0x45, 0x31, 0xc0, 0x45, 0x31, 0xc9, 0xff,
            0x15, 0xf5, 0x0f, 0x00, 0x00, 0xc7, 0x00, 0x2a, 0x00, 0x00, 0x00,
        ]);
        bytes[0x219] = 0xf4;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!("arcane-heap-{stamp}"));
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join("game_scarlett_master.exe");
        std::fs::write(&path, &bytes).expect("write");
        let mut loaded = load_path(&path, LoadOptions::default()).expect("load");
        let stack = loaded.allocate_stack(16).expect("stack");
        let gdk = Gdk::new(
            0x1234_5678,
            loaded.heap.start,
            usize::try_from(loaded.heap.len).expect("heap length"),
        );
        let mut dispatch = XboxDispatch::new(gdk);
        // Leave the caller's shadow space and the fifth argument slot inside the mapped stack;
        // `XMemVirtualAlloc` takes five arguments and the entry point is a normal call target.
        let mut interpreter = Interpreter::new().with_stack_top(stack - 0x100);
        dispatch.install(&loaded, &mut interpreter);
        let entry = loaded.entry;
        let run = interpreter
            .execute(&mut loaded, entry)
            .expect("guest allocation and store");
        assert_eq!(run.state.rax(), loaded.heap.start);
        assert_eq!(loaded.heap.protection, Protection::ReadWrite);
        assert_eq!(loaded.heap.kind, RegionKind::Heap);
        assert_eq!(loaded.heap.len, crate::loader::DEFAULT_GDK_HEAP);
        assert!(
            loaded.heap.len >= 185 * 1024 * 1024,
            "the GDK heap can serve the title's 185 MiB request"
        );
        assert!(loaded.heap.lazy, "the GDK heap is committed on demand");
        assert_eq!(
            loaded.heap.start % crate::gdk::ALLOCATION_GRANULARITY,
            0,
            "XMemVirtualAlloc pointers meet its 64 KiB granularity contract"
        );
        assert_eq!(loaded.read_guest_u32(run.state.rax()), Some(0x2a));
        let in_space = loaded
            .space
            .with(|space| {
                space
                    .regions()
                    .iter()
                    .find(|region| region.kind == RegionKind::Heap)
                    .cloned()
            })
            .expect("space")
            .expect("heap region");
        assert_eq!(
            in_space, loaded.heap,
            "the allocator's range is a mapped region"
        );
        {
            // Hold the lock only for these assertions: dispatch.calls() locks the same state.
            let gdk = dispatch.gdk();
            let gdk = gdk.lock().expect("gdk");
            assert_eq!(gdk.heap_stats().total, loaded.heap.len);
            assert!(gdk.allocations()[0].guest >= loaded.heap.start);
            assert!(gdk.allocations()[0].guest < loaded.heap.end());
            assert_eq!(gdk.heap_range(), (loaded.heap.start, loaded.heap.len));
        }
        let calls = dispatch.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function, "XMemVirtualAlloc");
        assert!(calls[0].status.is_success());
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    /// kernel32!CreateThread starts a real host thread whose interpreter shares the guest space;
    /// the start routine receives its parameter in RCX and WaitForSingleObject joins it.
    #[test]
    fn kernel32_create_thread_runs_guest_code_and_wait_joins_it() {
        use arcane_mem::{GuestSpace, SharedSpace};
        const BASE: u64 = 0x1_6000_0000;

        let mut space = GuestSpace::reserve(BASE, 0x40_0000).expect("reserve");
        // 0x00: mov rax, gs:[0x58]; mov [rcx+0x10], rax; mov [rcx], rsp; and qword [rcx], 0xf;
        //      mov qword [rcx+8], 0x99; hlt
        // 0x10: mov rax, [rcx]; test rax, rax; jz 0x10; hlt
        let code = [
            0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x89, 0x41, 0x10, 0x48,
            0x89, 0x21, 0x48, 0x83, 0x21, 0x0f, 0x48, 0xc7, 0x41, 0x08, 0x99, 0x00, 0x00, 0x00,
            0xf4, 0x48, 0x8b, 0x01, 0x48, 0x85, 0xc0, 0x74, 0xf8, 0xf4,
        ];
        space
            .map(
                BASE,
                arcane_mem::GUEST_PAGE,
                Protection::ReadExecute,
                RegionKind::Custom,
                "thread code",
                Some(&code),
            )
            .expect("map code");
        let data = space
            .map(
                BASE + arcane_mem::GUEST_PAGE,
                arcane_mem::GUEST_PAGE,
                Protection::ReadWrite,
                RegionKind::Custom,
                "thread data",
                None,
            )
            .expect("map data");
        let shared = Arc::new(SharedSpace::new(space));
        let mut memory = ThreadMemory(Arc::clone(&shared));

        // CreateThread's fifth and sixth arguments are stack arguments behind the shadow space.
        let scratch = data.start + 0x800;
        memory
            .write(scratch + SHADOW_SPACE, &[0_u8; 16])
            .expect("scratch arguments");
        let first_id_pointer = data.start + 0x100;
        memory
            .write(scratch + SHADOW_SPACE + 8, &first_id_pointer.to_le_bytes())
            .expect("thread id pointer");

        let gdk = Arc::new(Mutex::new(Gdk::new(
            0,
            crate::gdk::HEAP_GUEST_BASE,
            0x1_0000,
        )));
        let template = shared
            .with(|space| {
                space.allocate(
                    16,
                    16,
                    Protection::ReadWrite,
                    RegionKind::Tls,
                    "thread tls template",
                )
            })
            .expect("space")
            .expect("template");
        shared
            .with(|space| space.write(template.start, b"TLS\0"))
            .expect("space")
            .expect("template bytes");
        let runtime = Arc::new(
            ThreadRuntime::new(Arc::new(Vec::<Route>::new())).with_tls_registry(Some(Arc::new(
                TlsRegistry::from_layouts(vec![TlsLayout {
                    template,
                    template_len: 4,
                    zero_fill: 0,
                    index: 0,
                    index_slot: 0,
                    index_allocated: false,
                    callbacks: Vec::new(),
                    module: "test".to_owned(),
                    image_base: BASE,
                }])
                .expect("registry"),
            ))),
        );
        let mut create = GdkImport {
            module: "kernel32.dll".to_owned(),
            function: "CreateThread".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: Some(Arc::clone(&runtime)),
            routes: Arc::new(Vec::<Route>::new()),
        };
        let mut create_state = GuestState::at(0x1000);
        create_state.registers[GuestState::RSP] = scratch;
        create_state.registers[GuestState::RCX] = 0; // attributes
        create_state.registers[GuestState::RDX] = 0; // default stack
        create_state.registers[GuestState::R8] = BASE; // start routine
        create_state.registers[GuestState::R9] = data.start; // parameter
        create
            .call_with_memory(0, &mut create_state, &mut memory)
            .expect("CreateThread");
        let handle = create_state.rax();
        assert_ne!(handle, 0, "CreateThread returns a live handle");
        let mut first_id = [0_u8; 4];
        memory
            .read(first_id_pointer, &mut first_id)
            .expect("thread id");
        assert_eq!(
            u32::from_le_bytes(first_id),
            2,
            "main is 1, first guest thread is 2"
        );
        let mut wait = GdkImport {
            module: "kernel32.dll".to_owned(),
            function: "WaitForSingleObject".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: Some(Arc::clone(&runtime)),
            routes: Arc::new(Vec::<Route>::new()),
        };
        let mut wait_state = GuestState::at(0x1000);
        wait_state.registers[GuestState::RCX] = handle;
        wait_state.registers[GuestState::RDX] = INFINITE;
        wait.call_with_memory(0, &mut wait_state, &mut memory)
            .expect("WaitForSingleObject");
        assert_eq!(wait_state.rax(), WAIT_OBJECT_0);
        let mut written = [0_u8; 24];
        memory.read(data.start, &mut written).expect("read result");
        assert_eq!(
            u64::from_le_bytes(written[..8].try_into().expect("alignment word")),
            8,
            "the start routine enters with RSP % 16 == 8, as after a call"
        );
        assert_eq!(
            u64::from_le_bytes(written[8..16].try_into().expect("payload word")),
            0x99
        );
        assert_ne!(
            u64::from_le_bytes(written[16..24].try_into().expect("TEB TLS pointer")),
            0,
            "the worker reads a real gs:[0x58] TLS slot array"
        );

        let mut close = GdkImport {
            module: "kernel32.dll".to_owned(),
            function: "CloseHandle".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: Some(Arc::clone(&runtime)),
            routes: Arc::new(Vec::<Route>::new()),
        };
        let mut close_state = GuestState::at(0x1000);
        close_state.registers[GuestState::RCX] = handle;
        close
            .call_with_memory(0, &mut close_state, &mut memory)
            .expect("CloseHandle");
        assert_eq!(close_state.rax(), 1);

        // A second thread spins until its parameter changes. A finite wait must time out, and a
        // later infinite wait must join it after the parameter write.
        let second_parameter = data.start + 0x20;
        let second_id_pointer = data.start + 0x104;
        memory
            .write(scratch + SHADOW_SPACE + 8, &second_id_pointer.to_le_bytes())
            .expect("thread id pointer");
        let mut create_state = GuestState::at(0x1000);
        create_state.registers[GuestState::RSP] = scratch;
        create_state.registers[GuestState::RCX] = 0;
        create_state.registers[GuestState::RDX] = 0;
        create_state.registers[GuestState::R8] = BASE + 0x1d;
        create_state.registers[GuestState::R9] = second_parameter;
        create
            .call_with_memory(0, &mut create_state, &mut memory)
            .expect("CreateThread spinner");
        let second_handle = create_state.rax();
        assert_ne!(second_handle, 0);
        let mut second_id = [0_u8; 4];
        memory
            .read(second_id_pointer, &mut second_id)
            .expect("thread id");
        assert_eq!(u32::from_le_bytes(second_id), 3);

        let mut wait_state = GuestState::at(0x1000);
        wait_state.registers[GuestState::RCX] = second_handle;
        wait_state.registers[GuestState::RDX] = 5;
        wait.call_with_memory(0, &mut wait_state, &mut memory)
            .expect("finite wait");
        assert_eq!(wait_state.rax(), WAIT_TIMEOUT);
        memory
            .write(second_parameter, &1_u64.to_le_bytes())
            .expect("release spinner");
        let mut wait_state = GuestState::at(0x1000);
        wait_state.registers[GuestState::RCX] = second_handle;
        wait_state.registers[GuestState::RDX] = INFINITE;
        wait.call_with_memory(0, &mut wait_state, &mut memory)
            .expect("join spinner");
        assert_eq!(wait_state.rax(), WAIT_OBJECT_0);

        let mut close_state = GuestState::at(0x1000);
        close_state.registers[GuestState::RCX] = second_handle;
        close
            .call_with_memory(0, &mut close_state, &mut memory)
            .expect("CloseHandle spinner");
        assert_eq!(close_state.rax(), 1);

        let names: Vec<String> = gdk
            .lock()
            .expect("gdk")
            .calls()
            .iter()
            .map(|call| call.function.clone())
            .collect();
        assert_eq!(
            names,
            vec![
                "CreateThread",
                "WaitForSingleObject",
                "CloseHandle",
                "CreateThread",
                "WaitForSingleObject",
                "WaitForSingleObject",
                "CloseHandle"
            ]
        );
    }

    /// A bound IAT token reached through guest code executes the GDK handler and returns.
    #[test]
    fn a_guest_call_through_a_bound_token_reaches_the_host_handler() {
        let _guard = crate::loader::tests::SPACE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut bytes = crate::loader::tests::fixture();
        // entry: call qword ptr [rip+0xffa]; hlt (the IAT slot of XGameRuntimeInitialize)
        bytes[0x200..0x206].copy_from_slice(&[0xff, 0x15, 0xfa, 0x0f, 0x00, 0x00]);
        bytes[0x206] = 0xf4;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!("arcane-dispatch-{stamp}"));
        std::fs::create_dir_all(&folder).expect("folder");
        let path: PathBuf = folder.join("game_scarlett_master.exe");
        std::fs::write(&path, &bytes).expect("write");
        let mut loaded = load_path(&path, LoadOptions::default()).expect("load");
        let stack = loaded.allocate_stack(16).expect("stack");
        let mut dispatch = XboxDispatch::new(gdk());
        let mut interpreter = Interpreter::new().with_stack_top(stack);
        let installed = dispatch.install(&loaded, &mut interpreter);
        assert_eq!(installed.registered, 3, "{}", installed.render());
        let entry = loaded.entry;
        let run = interpreter
            .execute(&mut loaded, entry)
            .expect("guest call dispatches");
        assert_eq!(run.state.rax(), 0, "XGameRuntimeInitialize returns S_OK");
        assert!(dispatch.gdk().lock().expect("gdk").initialized());
        let calls = dispatch.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function, "XGameRuntimeInitialize");
        assert!(calls[0].status.is_success());
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn thread_call_status_follows_the_api_contract() {
        assert_eq!(thread_call_status("CreateThread", 0), GdkStatus::Failure);
        assert_eq!(
            thread_call_status("CreateThread", 0x101),
            GdkStatus::Success
        );
        assert_eq!(thread_call_status("CloseHandle", 0), GdkStatus::Failure);
        assert_eq!(thread_call_status("CloseHandle", 1), GdkStatus::Success);
        assert_eq!(
            thread_call_status("WaitForSingleObject", u64::from(u32::MAX)),
            GdkStatus::Failure
        );
        // GetThreadPriority returns THREAD_PRIORITY_ERROR_RETURN (0x7fffffff), not
        // 0xffffffff, which is the legitimate representation of priority -1.
        assert_eq!(
            thread_call_status("GetThreadPriority", 0x7fff_ffff),
            GdkStatus::Failure
        );
        assert_eq!(
            thread_call_status("GetThreadPriority", u64::from(u32::MAX)),
            GdkStatus::Success
        );
        assert_eq!(
            thread_call_status("WaitForSingleObject", WAIT_TIMEOUT),
            GdkStatus::Success
        );
        assert_eq!(thread_call_status("Sleep", 0), GdkStatus::Success);
    }

    #[test]
    fn an_opened_thread_alias_updates_the_owning_thread_state() {
        use std::sync::Arc;
        let runtime = ThreadRuntime::new(Arc::new(Vec::<Route>::new()));
        let alias = runtime.open_thread(&[0, 0, 1]).expect("open");
        assert_ne!(alias, 0);
        assert_eq!(runtime.get_thread_id(&[alias]).expect("id"), 1);
        assert_eq!(
            runtime.set_thread_priority(&[alias, 2]).expect("priority"),
            1
        );
        assert_eq!(runtime.get_thread_priority(&[alias]).expect("alias"), 2);
        assert_eq!(runtime.get_thread_priority(&[1]).expect("canonical"), 2);

        let mut affinity = Bytes(vec![0; 0x40]);
        affinity.0[0x10] = 3;
        affinity.0[0x18..0x20].copy_from_slice(&0b101_u64.to_le_bytes());
        assert_eq!(
            runtime
                .set_thread_group_affinity(&[alias, 0x10, 0], &mut affinity)
                .expect("set affinity"),
            1
        );
        assert_eq!(
            runtime
                .get_thread_group_affinity(&[1, 0x20], &mut affinity)
                .expect("get affinity"),
            1
        );
        assert_eq!(&affinity.0[0x20..0x22], &3_u16.to_le_bytes());
        assert_eq!(&affinity.0[0x28..0x30], &0b101_u64.to_le_bytes());
        assert_eq!(runtime.open_thread(&[0, 0, 999]).expect("missing"), 0);
    }

    #[test]
    fn set_thread_ideal_processor_ex_records_and_reports_the_previous_processor() {
        use std::sync::Arc;
        let runtime = ThreadRuntime::new(Arc::new(Vec::<Route>::new()));
        let mut memory = Bytes(vec![0; 0x40]);
        let count = crate::windows::logical_processor_count();
        // The last processor GetLogicalProcessorInformation reports: group 0, number count-1.
        memory.0[0x10..0x12].copy_from_slice(&0_u16.to_le_bytes());
        memory.0[0x12] = (count - 1) as u8;
        assert_eq!(
            runtime
                .set_thread_ideal_processor_ex(&[1, 0x10, 0x20], &mut memory)
                .expect("set ideal processor"),
            1
        );
        assert_eq!(&memory.0[0x20..0x24], &[0, 0, 0, 0]);
        // Setting processor 0 reports the previous processor count-1.
        memory.0[0x10..0x14].copy_from_slice(&[0, 0, 0, 0]);
        assert_eq!(
            runtime
                .set_thread_ideal_processor_ex(&[1, 0x10, 0x20], &mut memory)
                .expect("second set"),
            1
        );
        let mut previous = [0_u8; 4];
        previous[2] = (count - 1) as u8;
        assert_eq!(&memory.0[0x20..0x24], &previous);
        // A processor number past the reported count and a group other than 0 are rejected.
        memory.0[0x12] = count as u8;
        assert_eq!(
            runtime
                .set_thread_ideal_processor_ex(&[1, 0x10, 0x20], &mut memory)
                .expect("out of range"),
            0
        );
        memory.0[0x12] = 0;
        memory.0[0x10] = 1;
        assert_eq!(
            runtime
                .set_thread_ideal_processor_ex(&[1, 0x10, 0x20], &mut memory)
                .expect("wrong group"),
            0
        );
        memory.0[0x10] = 0;
        assert_eq!(
            runtime
                .set_thread_ideal_processor_ex(&[0x999, 0x10, 0x20], &mut memory)
                .expect("unknown handle"),
            0
        );
        // The rejected calls left processor 0 stored: switching to the last processor reports it.
        memory.0[0x12] = (count - 1) as u8;
        assert_eq!(
            runtime
                .set_thread_ideal_processor_ex(&[1, 0x10, 0x20], &mut memory)
                .expect("third set"),
            1
        );
        assert_eq!(&memory.0[0x20..0x24], &[0, 0, 0, 0]);
    }

    #[test]
    fn set_thread_affinity_mask_returns_the_previous_mask_and_rejects_invalid_bits() {
        use std::sync::Arc;
        let runtime = ThreadRuntime::new(Arc::new(Vec::<Route>::new()));
        let count = crate::windows::logical_processor_count();
        let all = if count == 64 {
            u64::MAX
        } else {
            (1_u64 << count) - 1
        };
        assert_eq!(
            runtime
                .set_thread_affinity_mask(&[1, all])
                .expect("set all processors"),
            1
        );
        assert_eq!(
            runtime
                .set_thread_affinity_mask(&[1, 1])
                .expect("set processor 0"),
            all
        );
        assert_eq!(
            runtime
                .set_thread_affinity_mask(&[1, 0])
                .expect("zero mask"),
            0
        );
        if count < 64 {
            assert_eq!(
                runtime
                    .set_thread_affinity_mask(&[1, 1_u64 << count])
                    .expect("bit past the reported processors"),
                0
            );
        }
        assert_eq!(
            runtime
                .set_thread_affinity_mask(&[0x999, 1])
                .expect("unknown handle"),
            0
        );
        // The rejected calls left the mask at processor 0.
        assert_eq!(
            runtime
                .set_thread_affinity_mask(&[1, all])
                .expect("restore all processors"),
            1
        );
    }

    fn call_exception_export(
        handler: &mut GdkImport,
        function: &str,
        registers: [u64; 4],
        stack: u64,
        loaded: &mut LoadedXbox,
    ) -> Result<u64, CpuError> {
        handler.function = function.to_owned();
        let mut state = GuestState::at(0x1000);
        state.registers[GuestState::RSP] = stack;
        state.registers[GuestState::RCX] = registers[0];
        state.registers[GuestState::RDX] = registers[1];
        state.registers[GuestState::R8] = registers[2];
        state.registers[GuestState::R9] = registers[3];
        handler.call_with_memory(0, &mut state, loaded)?;
        Ok(state.rax())
    }

    #[test]
    fn crt_number_hook_returns_the_double_in_xmm0_and_writes_endptr() {
        let mut memory = Bytes(vec![0_u8; 0x100]);
        memory.0[0x10..0x15].copy_from_slice(b"3.5#\0");
        let mut handler = GdkImport {
            module: "api-ms-win-crt-convert-l1-1-0.dll".to_owned(),
            function: "strtod".to_owned(),
            gdk: Arc::new(Mutex::new(gdk())),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        let mut state = GuestState::at(0x1000);
        state.registers[GuestState::RCX] = 0x10;
        state.registers[GuestState::RDX] = 0x40;
        handler
            .call_with_memory(0, &mut state, &mut memory)
            .expect("strtod");
        assert_eq!(state.xmm[0] as u64, 3.5_f64.to_bits());
        assert_eq!(
            u64::from_le_bytes(memory.0[0x40..0x48].try_into().expect("endptr")),
            0x13
        );
        // strtof rounds into the low 32 bits of XMM0 and takes an end pointer too.
        memory.0[0x10..0x17].copy_from_slice(b"312.5#\0");
        memory.0[0x40..0x48].fill(0);
        handler.function = "strtof".to_owned();
        handler
            .call_with_memory(0, &mut state, &mut memory)
            .expect("strtof");
        assert_eq!(state.xmm[0] as u32, 312.5_f32.to_bits());
        assert_eq!(
            u64::from_le_bytes(memory.0[0x40..0x48].try_into().expect("endptr")),
            0x15
        );
        // atof takes one argument and leaves the old end-pointer slot alone.
        memory.0[0x40..0x48].fill(0xaa);
        handler.function = "atof".to_owned();
        handler
            .call_with_memory(0, &mut state, &mut memory)
            .expect("atof");
        assert_eq!(state.xmm[0] as u64, 312.5_f64.to_bits());
        assert_eq!(memory.0[0x40..0x48], [0xaa; 8]);
    }

    #[test]
    fn vectored_handlers_dispatch_raised_exceptions_and_the_context_controls_resume() {
        let _guard = crate::loader::tests::SPACE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (path, mut bytes) = crate::loader::tests::write_fixture();
        // .text + 0x10: Bink2Scarlett's filter: mov rdx,[rcx]; xor eax,eax;
        // cmp dword [rdx], 0x406d1388; setne al; dec eax; ret.
        bytes[0x210..0x221].copy_from_slice(&[
            0x48, 0x8b, 0x11, 0x33, 0xc0, 0x81, 0x3a, 0x88, 0x13, 0x6d, 0x40, 0x0f, 0x95, 0xc0,
            0xff, 0xc8, 0xc3,
        ]);
        // .text + 0x30: a handler that always continues searching: xor eax,eax; ret.
        bytes[0x230..0x233].copy_from_slice(&[0x33, 0xc0, 0xc3]);
        // .text + 0x50: mov rdx,[rcx+8]; mov rax, 0x1122334455667788; mov [rdx+0x78],rax;
        // mov eax,-1; ret -- edits Context.Rax and returns EXCEPTION_CONTINUE_EXECUTION.
        bytes[0x250..0x26b].copy_from_slice(&[
            0x48, 0x8b, 0x51, 0x08, 0x48, 0xb8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11,
            0x48, 0x89, 0x82, 0x78, 0x00, 0x00, 0x00, 0xb8, 0xff, 0xff, 0xff, 0xff, 0xc3,
        ]);
        std::fs::write(&path, &bytes).expect("write fixture");
        let mut loaded = crate::loader::load_path(&path, crate::loader::LoadOptions::default())
            .expect("load fixture");
        let base = loaded.image_base;
        let filter = base + 0x1010;
        let search = base + 0x1030;
        let patch = base + 0x1050;
        let stack = loaded.allocate_stack(16).expect("stack");
        let runtime = Arc::new(ThreadRuntime::new(Arc::new(Vec::<Route>::new())));
        let mut handler = GdkImport {
            module: "api-ms-win-core-errorhandling-l1-1-1.dll".to_owned(),
            function: "AddVectoredExceptionHandler".to_owned(),
            gdk: Arc::new(Mutex::new(gdk())),
            runtime: Some(Arc::clone(&runtime)),
            routes: Arc::new(Vec::<Route>::new()),
        };
        assert_eq!(
            call_exception_export(
                &mut handler,
                "AddVectoredExceptionHandler",
                [1, 0, 0, 0],
                stack,
                &mut loaded
            )
            .expect("null handler"),
            0
        );
        let filter_handle = call_exception_export(
            &mut handler,
            "AddVectoredExceptionHandler",
            [1, filter, 0, 0],
            stack,
            &mut loaded,
        )
        .expect("register filter");
        assert_ne!(filter_handle, 0);
        let search_handle = call_exception_export(
            &mut handler,
            "AddVectoredExceptionHandler",
            [0, search, 0, 0],
            stack,
            &mut loaded,
        )
        .expect("register search");
        assert_ne!(search_handle, 0);
        assert_ne!(filter_handle, search_handle);

        // The search handler runs first and returns CONTINUE_SEARCH; the filter continues the
        // MSVC thread-name exception 0x406D1388 and the temporary record pages are released.
        let before = loaded
            .space
            .with(|space| space.regions().len())
            .expect("space");
        assert_eq!(
            call_exception_export(
                &mut handler,
                "RaiseException",
                [0x406d_1388, 0, 0, 0],
                stack,
                &mut loaded
            )
            .expect("thread-name exception"),
            0
        );
        assert_eq!(
            loaded
                .space
                .with(|space| space.regions().len())
                .expect("space"),
            before,
            "the exception record page is released"
        );

        // No handler continues an unknown code: the run stops with the code and the raising RIP.
        let error = call_exception_export(
            &mut handler,
            "RaiseException",
            [0x1234, 0, 0, 0],
            stack,
            &mut loaded,
        )
        .expect_err("unhandled exception");
        let text = error.to_string();
        assert!(
            text.contains("unhandled guest exception 0x00001234"),
            "{text}"
        );
        assert!(text.contains("raised at 0x1000"), "{text}");
        assert!(text.contains("2 vectored handler(s) registered"), "{text}");
        assert_eq!(
            loaded
                .space
                .with(|space| space.regions().len())
                .expect("space"),
            before
        );

        // A First handler runs before the earlier ones. It edits Context.Rax; the other
        // integer registers round-trip through the documented CONTEXT offsets and the edited
        // register is visible to the raising guest after it resumes.
        let patch_handle = call_exception_export(
            &mut handler,
            "AddVectoredExceptionHandler",
            [1, patch, 0, 0],
            stack,
            &mut loaded,
        )
        .expect("register patch");
        assert_ne!(patch_handle, 0);
        let mut state = GuestState::at(0x1000);
        state.registers[GuestState::RSP] = stack;
        state.registers[GuestState::RCX] = 0x9999;
        state.registers[GuestState::RAX] = 0xdead;
        handler.function = "RaiseException".to_owned();
        handler
            .call_with_memory(0, &mut state, &mut loaded)
            .expect("patched continuation");
        assert_eq!(state.rax(), 0x1122_3344_5566_7788);
        assert_eq!(state.registers[GuestState::RCX], 0x9999);
        assert_eq!(state.registers[GuestState::RDX], 0);
        assert_eq!(state.rip, 0x1000);
        assert_eq!(state.rsp(), stack);

        // A handle is removed once; an unknown handle and a removed handle both fail.
        assert_eq!(
            call_exception_export(
                &mut handler,
                "RemoveVectoredExceptionHandler",
                [patch_handle, 0, 0, 0],
                stack,
                &mut loaded
            )
            .expect("remove patch"),
            1
        );
        assert_eq!(
            call_exception_export(
                &mut handler,
                "RemoveVectoredExceptionHandler",
                [patch_handle, 0, 0, 0],
                stack,
                &mut loaded
            )
            .expect("remove patch again"),
            0
        );
        assert_eq!(
            call_exception_export(
                &mut handler,
                "RemoveVectoredExceptionHandler",
                [filter_handle, 0, 0, 0],
                stack,
                &mut loaded
            )
            .expect("remove filter"),
            1
        );
        assert_eq!(
            call_exception_export(
                &mut handler,
                "RemoveVectoredExceptionHandler",
                [search_handle, 0, 0, 0],
                stack,
                &mut loaded
            )
            .expect("remove search"),
            1
        );
        let error = call_exception_export(
            &mut handler,
            "RaiseException",
            [0x406d_1388, 0, 0, 0],
            stack,
            &mut loaded,
        )
        .expect_err("no handler is left");
        assert!(
            error
                .to_string()
                .contains("0 vectored handler(s) registered"),
            "{error}"
        );
        std::fs::remove_dir_all(path.parent().expect("parent")).expect("cleanup");
    }

    #[test]
    fn priority_boost_calls_are_accepted_and_read_back_disabled() {
        use std::sync::Arc;
        let runtime = ThreadRuntime::new(Arc::new(Vec::<Route>::new()));
        assert_eq!(runtime.set_priority_boost(&[u64::MAX, 1]).expect("set"), 1);
        let mut memory = Bytes(vec![0xff; 0x20]);
        assert_eq!(
            runtime
                .get_priority_boost(&[u64::MAX, 0x10], &mut memory)
                .expect("get"),
            1
        );
        assert_eq!(&memory.0[0x10..0x14], &0_u32.to_le_bytes());
    }

    #[test]
    fn a_worker_thread_can_signal_an_event_while_another_waits() {
        use std::sync::Arc;
        let runtime = Arc::new(ThreadRuntime::new(Arc::new(Vec::<Route>::new())));
        let handle = runtime.create_event(&[0, 0, 0, 0]).expect("create event");
        assert_ne!(handle, 0);
        let worker_runtime = Arc::clone(&runtime);
        let worker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(25));
            worker_runtime.set_event(&[handle]).expect("set event");
        });
        let result = runtime.wait_event(handle, 1_000).expect("wait event");
        assert_eq!(result, WAIT_OBJECT_0);
        worker.join().expect("worker");
    }

    #[test]
    fn an_event_wait_times_out_when_no_signal_arrives() {
        use std::sync::Arc;
        let runtime = Arc::new(ThreadRuntime::new(Arc::new(Vec::<Route>::new())));
        let handle = runtime.create_event(&[0, 0, 0, 0]).expect("create event");
        let started = std::time::Instant::now();
        let result = runtime.wait_event(handle, 25).expect("wait event");
        assert_eq!(result, WAIT_TIMEOUT);
        assert!(started.elapsed() >= std::time::Duration::from_millis(20));
    }

    fn test_event(runtime: &ThreadRuntime, manual: bool, signaled: bool) -> u64 {
        runtime
            .create_event(&[0, u64::from(manual), u64::from(signaled), 0])
            .expect("create event")
    }

    #[test]
    fn an_initially_signaled_auto_reset_event_is_consumed_by_one_wait() {
        let runtime = ThreadRuntime::new(Arc::new(Vec::<Route>::new()));
        let handle = test_event(&runtime, false, true);
        assert_eq!(
            runtime.wait_event(handle, 100).expect("first wait"),
            WAIT_OBJECT_0
        );
        assert_eq!(
            runtime.wait_event(handle, 20).expect("second wait"),
            WAIT_TIMEOUT
        );
    }

    #[test]
    fn a_manual_reset_event_stays_signaled_until_it_is_reset() {
        let runtime = ThreadRuntime::new(Arc::new(Vec::<Route>::new()));
        let handle = test_event(&runtime, true, false);
        assert_eq!(runtime.set_event(&[handle]).expect("set"), 1);
        assert_eq!(
            runtime.wait_event(handle, 100).expect("first wait"),
            WAIT_OBJECT_0
        );
        assert_eq!(
            runtime.wait_event(handle, 100).expect("second wait"),
            WAIT_OBJECT_0,
            "a manual-reset event remains signaled across waiters"
        );
        assert_eq!(runtime.reset_event(&[handle]).expect("reset"), 1);
        assert_eq!(
            runtime.wait_event(handle, 20).expect("wait after reset"),
            WAIT_TIMEOUT
        );
        assert_eq!(runtime.set_event(&[handle]).expect("set again"), 1);
        assert_eq!(
            runtime.wait_event(handle, 100).expect("wait after set"),
            WAIT_OBJECT_0
        );
    }

    #[test]
    fn an_auto_reset_event_wakes_exactly_one_of_several_waiters() {
        use std::sync::mpsc;
        use std::sync::Barrier;

        let runtime = Arc::new(ThreadRuntime::new(Arc::new(Vec::<Route>::new())));
        let handle = test_event(&runtime, false, false);
        let barrier = Arc::new(Barrier::new(4));
        let (sender, receiver) = mpsc::channel();
        let mut workers = Vec::new();
        for _ in 0..3 {
            let runtime = Arc::clone(&runtime);
            let barrier = Arc::clone(&barrier);
            let sender = sender.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                let result = runtime.wait_event(handle, 500).expect("event wait");
                sender.send(result).expect("result channel");
            }));
        }
        barrier.wait();
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(runtime.set_event(&[handle]).expect("set event"), 1);
        let mut results: Vec<u64> = (0..3)
            .map(|_| {
                receiver
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .expect("waiter result")
            })
            .collect();
        for worker in workers {
            worker.join().expect("waiter");
        }
        results.sort_unstable();
        assert_eq!(
            results
                .iter()
                .filter(|result| **result == WAIT_OBJECT_0)
                .count(),
            1,
            "one signal satisfies one auto-reset waiter: {results:?}"
        );
        assert_eq!(
            results
                .iter()
                .filter(|result| **result == WAIT_TIMEOUT)
                .count(),
            2,
            "the other waiters time out rather than succeeding: {results:?}"
        );
    }

    #[test]
    fn a_manual_reset_event_wakes_all_waiters() {
        use std::sync::mpsc;
        use std::sync::Barrier;

        let runtime = Arc::new(ThreadRuntime::new(Arc::new(Vec::<Route>::new())));
        let handle = test_event(&runtime, true, false);
        let barrier = Arc::new(Barrier::new(4));
        let (sender, receiver) = mpsc::channel();
        let mut workers = Vec::new();
        for _ in 0..3 {
            let runtime = Arc::clone(&runtime);
            let barrier = Arc::clone(&barrier);
            let sender = sender.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                let result = runtime.wait_event(handle, 500).expect("event wait");
                sender.send(result).expect("result channel");
            }));
        }
        barrier.wait();
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(runtime.set_event(&[handle]).expect("set event"), 1);
        for _ in 0..3 {
            assert_eq!(
                receiver
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .expect("waiter result"),
                WAIT_OBJECT_0,
                "a manual-reset signal is observed by every waiter"
            );
        }
        for worker in workers {
            worker.join().expect("waiter");
        }
    }

    #[test]
    fn invalid_and_destroyed_event_handles_fail_without_a_fake_wait_result() {
        let runtime = ThreadRuntime::new(Arc::new(Vec::<Route>::new()));
        assert!(runtime.wait_event(0xdead, 10).is_err());
        assert_eq!(runtime.set_event(&[0xdead]).expect("set"), 0);
        assert_eq!(runtime.reset_event(&[0xdead]).expect("reset"), 0);
        assert_eq!(runtime.close(&[0xdead]).expect("close"), 0);

        let handle = test_event(&runtime, false, false);
        assert_eq!(runtime.close(&[handle]).expect("close live event"), 1);
        assert!(
            runtime.wait_event(handle, 10).is_err(),
            "a closed event handle is not a live event"
        );
        assert_eq!(runtime.set_event(&[handle]).expect("set closed"), 0);
        assert_eq!(runtime.reset_event(&[handle]).expect("reset closed"), 0);
        assert_eq!(runtime.close(&[handle]).expect("double close"), 0);
    }

    #[test]
    fn an_unobserved_command_list_slot_is_resolved_from_its_token() {
        assert_eq!(
            gdk::d3d12_command_list_slot(gdk::d3d12_command_list_token(130)),
            130,
            "dispatch resolves the slot from the token, not the fallback symbol"
        );
        let gdk = Arc::new(Mutex::new(Gdk::new(0x1234_5678, 0x1_0000, 0x4_0000)));
        let mut handler = GdkImport {
            module: "d3d12_xs.dll".to_owned(),
            function: "D3D12CommandListUnsupported".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        let mut state = GuestState::at(0x1000);
        let mut memory = Bytes(vec![0_u8; 0x10_0000]);
        gdk.lock().expect("gdk").note_command_list_unsupported(130);
        let _ =
            handler.call_with_memory(gdk::d3d12_command_list_token(130), &mut state, &mut memory);
        assert_eq!(
            gdk.lock()
                .expect("gdk")
                .pending_command_list_unsupported_slot(),
            None,
            "a fallback call with no live list must not leave a stale slot pending"
        );
    }

    #[test]
    fn an_unobserved_queue_slot_is_resolved_from_its_token() {
        assert_eq!(
            gdk::d3d12_queue_slot(gdk::d3d12_queue_token(14)),
            14,
            "dispatch resolves the console queue slot from the token"
        );
        let gdk = Arc::new(Mutex::new(Gdk::new(0x1234_5678, 0x1_0000, 0x4_0000)));
        let mut handler = GdkImport {
            module: "d3d12_xs.dll".to_owned(),
            function: "D3D12CommandQueueUnsupported".to_owned(),
            gdk: Arc::clone(&gdk),
            runtime: None,
            routes: Arc::new(Vec::<Route>::new()),
        };
        let mut state = GuestState::at(0x1000);
        let mut memory = Bytes(vec![0_u8; 0x10_0000]);
        gdk.lock().expect("gdk").note_queue_unsupported(14);
        let _ = handler.call_with_memory(gdk::d3d12_queue_token(14), &mut state, &mut memory);
        assert_eq!(
            gdk.lock().expect("gdk").pending_queue_unsupported_slot(),
            None,
            "a fallback call with no live queue must not leave a stale slot pending"
        );
    }

    #[test]
    fn a_crt_style_worker_wait_is_released_only_by_the_main_thread_signal() {
        use std::sync::mpsc;

        let runtime = Arc::new(ThreadRuntime::new(Arc::new(Vec::<Route>::new())));
        let handle = test_event(&runtime, false, false);
        let (started, started_receiver) = mpsc::channel();
        let worker = {
            let runtime = Arc::clone(&runtime);
            std::thread::spawn(move || {
                started.send(()).expect("started");
                let began = std::time::Instant::now();
                let result = runtime.wait_event(handle, 2_000).expect("worker wait");
                (result, began.elapsed())
            })
        };
        started_receiver
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("worker entered wait");
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(runtime.set_event(&[handle]).expect("main signal"), 1);
        let (result, elapsed) = worker.join().expect("worker");
        assert_eq!(result, WAIT_OBJECT_0);
        assert!(
            elapsed >= std::time::Duration::from_millis(20),
            "the wait was not auto-satisfied before the signal: {elapsed:?}"
        );
    }
}
