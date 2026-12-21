//! Host implementations of the Xbox GDK modules a title imports.
//!
//! The original three modules:
//!
//! | module | what is real | what is not |
//! | --- | --- | --- |
//! | `xgameruntime` | runtime state, title id, activation counters | Xbox Live, suspend/resume |
//! | `xmem` | a bounded guest heap with 64 KiB allocation granularity, statistics, and physical-page sections owned by the GPU page manager | GPU-memory mapping and transfer APIs |
//! | `d3d12_xs` | call accounting and a structured refusal | device, queues, swap chains |
//!
//! The same layer also provides the six documented `xgameruntime.dll` API-impl exports and an
//! `XThreadingImpl` COM object, Winsock startup, app-state notification registration and the CRT
//! `argv` globals. Those are provider implementations with their own tests, not module names
//! counted as support.
//!
//! Nothing here fakes success. A call that has no implementation returns
//! [`GdkStatus::NotSupported`] or [`GdkStatus::NotImplemented`] with a stable reason, and the
//! call is recorded so the driver can print exactly where the title stopped.
//!
//! The GDK heap is not a second arena: the loader reserves it inside the unified guest space and
//! hands its range to this layer. Every pointer `XMemVirtualAlloc` returns is therefore a normal
//! guest address that the interpreter, a TLS callback and a guest thread can dereference under the
//! space's protections.

use crate::custom_runtime::{GpuPageManager, PageError, DEFAULT_GPU_VA_BASE, GPU_PAGE_BYTES};
#[cfg(target_os = "macos")]
use crate::d3d12::{FenceRecord, MetalBuffer, ResourceRecord};
use arcane_cpu::Memory;
use arcane_mem::{Protection, RegionKind, SharedSpace};
#[cfg(target_os = "macos")]
use arcane_platform::gpu::MetalBackend;
#[cfg(target_os = "macos")]
use arcane_platform::residency::resolve_budget_bytes;
use arcane_platform::residency::ResidencyPolicy;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::Instant;

/// The guest event table seen by fence completion handlers. `contains` lets a registration
/// reject a stale handle before it is queued; `signal` is called from a Metal completion thread
/// and must never take the GDK mutex.
pub(crate) trait GuestEventSink: Send + Sync {
    fn contains(&self, handle: u64) -> bool;
    fn signal(&self, handle: u64) -> bool;
}

/// Optional GPU working-set budget override in MiB. The default comes from Metal's
/// `recommendedMaxWorkingSetSize`; a positive value here lets a low-memory profile or test
/// tighten or simulate a smaller device.
#[cfg(target_os = "macos")]
const GPU_BUDGET_OVERRIDE_ENV: &str = "ELVORA_ARCANE_GPU_BUDGET_MB";
/// Bounded supported operations recorded on one guest command list.
#[cfg(target_os = "macos")]
const D3D12_MAX_COMMAND_LIST_OPERATIONS: usize = 1024;

/// Optional, environment-controlled diagnostics, matching `arcane_xbox::dispatch`.
fn trace_enabled() -> bool {
    std::env::var_os("ARCANE_TRACE").is_some()
}

/// Conventional base for a detached GDK heap (the driver's `xbox-map` path). Loaded games use
/// the heap the loader reserved inside their own guest space.
pub const HEAP_GUEST_BASE: u64 = 0x7f00_0000_0000;
/// GDK allocations are naturally 64 KiB aligned.
pub const ALLOCATION_GRANULARITY: u64 = 0x1_0000;
/// Requests at or above this size are GPU virtual-address reservations, not ordinary heap
/// allocations. The title asks for 16/24 GiB windows before device creation.
const GPU_RESERVATION_THRESHOLD: u64 = 1024 * 1024 * 1024;

/// `XThreadingImpl` class and interface ID (`073b7dcb-1fcf-4030-94be-e3c9eb623428`) from the
/// clean-room xgameruntime documentation. A Windows GUID is stored as little-endian
/// `data1`/`data2`/`data3` followed by the eight `data4` bytes.
pub(crate) const XTHREADING_ID: [u8; 16] = [
    0xcb, 0x7d, 0x3b, 0x07, 0xcf, 0x1f, 0x30, 0x40, 0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28,
];
/// `IID_IUnknown`, the identity every COM object must answer.
pub(crate) const IID_IUNKNOWN: [u8; 16] = [
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];
/// `HRESULT_FROM_WIN32(ERROR_NOT_SUPPORTED)`, the documented refusal for an API class or
/// initialization option this runtime does not provide.
const ERROR_NOT_SUPPORTED: u64 = 0x8007_0032;
/// `E_INVALIDARG`, returned for a malformed resolver argument or options record.
const E_INVALIDARG: u64 = 0x8007_0057;
/// `E_POINTER`, the COM failure for a required output-pointer argument that is null.
const E_POINTER: u64 = 0x8000_4003;
const E_NOINTERFACE: u64 = 0x8000_4002;
const E_NOTIMPL: u64 = 0x8000_4001;
const E_FAIL: u64 = 0x8000_4005;
/// Size of one `D3D12XBOX_FRAME_STATISTICS` record written by `GetFrameStatisticsX`.
const FRAME_STATISTICS_RECORD_BYTES: usize = 0x40;
/// `DXGI_ERROR_UNSUPPORTED`: the host cannot create the requested graphics device.
const DXGI_ERROR_UNSUPPORTED: u64 = 0x887A_0004;
/// `DXGI_ERROR_DEVICE_REMOVED`: a native Metal command buffer completed with an error.
const DXGI_ERROR_DEVICE_REMOVED: u64 = 0x887A_0005;
const E_OUTOFMEMORY: u64 = 0x8007_000e;

/// The documented `InitializeApiImplEx2` options record. `unknown` is always 1; `is_inline` is
/// set only for inline game configuration, and `game_config` is then the UTF-8 config pointer. A
/// non-inline non-null pointer is a config file path, which this runtime also does not load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApiImplOptions {
    pub unknown: u32,
    pub is_inline: bool,
    pub game_config: u64,
}
/// Tokens for the methods of the runtime's COM objects. The object vtable stores these in place
/// of function pointers; the interpreter treats them as host calls, exactly like an IAT token.
pub(crate) const OBJECT_TOKEN_BASE: u64 = 0xe1fd_0000_0000_0000;
/// `IID_IGameInput` for the legacy v0 interface
/// (`11be2a7e-4254-445a-9c09-ffc40f006918`). The raw `GameInputCreate` export returns this
/// interface. The v2 header instead returns the same legacy object from its raw overload and
/// asks it for the newer `bbaa66d2-...` interface, whose vtable has a different callback layout.
/// GTA VI calls the raw export and then uses v0 callback slots, so the provider must expose v0
/// rather than silently handing it a v2 vtable.
pub(crate) const GAMEINPUT_ID: [u8; 16] = [
    0x7e, 0x2a, 0xbe, 0x11, 0x54, 0x42, 0x5a, 0x44, 0x9c, 0x09, 0xff, 0xc4, 0x0f, 0x00, 0x69, 0x18,
];
/// The documented legacy v0 `IGameInput` vtable: IUnknown's three slots, then nineteen
/// interface methods from `include/v0/GameInput.h`. This is deliberately not the v2 table: v0
/// has `GetTemporalReading`, `RegisterGuideButtonCallback`, `CreateAggregateDevice`, the
/// handle/object lookups, `EnableOemDeviceSupport`, and a two-argument `UnregisterCallback`.
pub(crate) const GAMEINPUT_METHODS: [&str; 22] = [
    "QueryInterface",
    "AddRef",
    "Release",
    "GetCurrentTimestamp",
    "GetCurrentReading",
    "GetNextReading",
    "GetPreviousReading",
    "GetTemporalReading",
    "RegisterReadingCallback",
    "RegisterDeviceCallback",
    "RegisterGuideButtonCallback",
    "RegisterKeyboardLayoutCallback",
    "StopCallback",
    "UnregisterCallback",
    "CreateDispatcher",
    "CreateAggregateDevice",
    "FindDeviceFromId",
    "FindDeviceFromObject",
    "FindDeviceFromPlatformHandle",
    "FindDeviceFromPlatformString",
    "EnableOemDeviceSupport",
    "SetFocusPolicy",
];
/// The documented `IXThreadingImpl` layout: IUnknown's three slots, then 28 methods in order.
pub(crate) const XTHREADING_METHODS: [&str; 31] = [
    "QueryInterface",
    "AddRef",
    "Release",
    "XAsyncGetStatus",
    "XAsyncGetResultSize",
    "XAsyncCancel",
    "XAsyncRun",
    "XAsyncBegin",
    "XAsyncBeginAlloc",
    "XAsyncSchedule",
    "XAsyncComplete",
    "XAsyncGetResult",
    "XTaskQueueCreate",
    "XTaskQueueCreateComposite",
    "XTaskQueueGetPort",
    "XTaskQueueDuplicateHandle",
    "XTaskQueueDispatch",
    "XTaskQueueCloseHandle",
    "XTaskQueueSubmitCallback",
    "XTaskQueueSubmitDelayedCallback",
    "XTaskQueueRegisterWaiter",
    "XTaskQueueUnregisterWaiter",
    "XTaskQueueTerminate",
    "XTaskQueueRegisterMonitor",
    "XTaskQueueUnregisterMonitor",
    "XTaskQueueGetCurrentProcessTaskQueue",
    "XTaskQueueSetCurrentProcessTaskQueue",
    "XThreadSetTimeSensitive",
    "XTaskQueueIsEmpty",
    "XThreadAssertNotTimeSensitive",
    "XThreadIsTimeSensitive",
];

/// The guest-callable token for one `XThreadingImpl` vtable slot.
pub(crate) fn object_token(index: usize) -> u64 {
    OBJECT_TOKEN_BASE + (index as u64) * 0x10
}

/// Separate token range for the `IGameInput` object so its methods dispatch to GameInput
/// handlers, not the XThreading table.
pub(crate) const GAMEINPUT_TOKEN_BASE: u64 = OBJECT_TOKEN_BASE + 0x10_000;

pub(crate) fn gameinput_token(index: usize) -> u64 {
    GAMEINPUT_TOKEN_BASE + (index as u64) * 0x10
}

/// Argument counts for the `IGameInput` vtable methods, including `this`.
pub(crate) fn gameinput_argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "QueryInterface" => 3,
        "AddRef" | "Release" => 1,
        "GetCurrentTimestamp" => 1,
        "GetCurrentReading" => 4,
        "GetNextReading" | "GetPreviousReading" => 5,
        "GetTemporalReading" => 4,
        // These counts include `this`. The callback token is an additional `_Out_opt_` argument;
        // omitting it shifted the token read onto the callback pointer and produced the real-title
        // failure at guest address 0x2. v0's reading callback also has an analog threshold, and
        // its unregister call takes the legacy timeout argument.
        "RegisterReadingCallback" => 7,
        "RegisterDeviceCallback" => 8,
        "RegisterGuideButtonCallback" | "RegisterKeyboardLayoutCallback" => 5,
        "StopCallback" | "CreateDispatcher" | "SetFocusPolicy" => 2,
        "CreateAggregateDevice" => 3,
        "UnregisterCallback" => 3,
        "FindDeviceFromId"
        | "FindDeviceFromObject"
        | "FindDeviceFromPlatformHandle"
        | "FindDeviceFromPlatformString" => 3,
        "EnableOemDeviceSupport" => 5,
        _ => return None,
    })
}

/// The modules this layer answers for, in import-table spelling.
pub const GDK_MODULES: [&str; 5] = [
    "xgameruntime.dll",
    "xmem.dll",
    "d3d12_xs.dll",
    "xcrdapi.dll",
    "kernel32.dll",
];

/// `IDStorageFactoryX2` IID observed at the real title's `DStorageGetFactory` call site
/// (`62959d11-d45f-4884-a0a3-f7862ea243ae`). The title's factory object is a guest-visible COM
/// object; only the observed `SetStagingBufferSize` slot (vtable offset `0x40`, slot 8) is
/// implemented. Every other factory slot is an explicit unsupported result.
pub(crate) const DSTORAGE_FACTORY_ID: [u8; 16] = [
    0x11, 0x9d, 0x95, 0x62, 0x5f, 0xd4, 0x84, 0x48, 0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae,
];
/// The observed factory slot has 32 available entries. Slot 8 is verified by the title's
/// `call qword ptr [rax+0x40]`; the remaining entries have no claimed identity.
pub(crate) const DSTORAGE_FACTORY_SLOT_COUNT: usize = 32;
pub(crate) const DSTORAGE_STAGING_SLOT: usize = 8;
pub(crate) const DSTORAGE_METHODS: [&str; DSTORAGE_FACTORY_SLOT_COUNT] = {
    let mut methods = ["DStorageUnsupported"; DSTORAGE_FACTORY_SLOT_COUNT];
    methods[0] = "QueryInterface";
    methods[1] = "AddRef";
    methods[2] = "Release";
    methods[4] = "OpenFile";
    methods[DSTORAGE_STAGING_SLOT] = "SetStagingBufferSize";
    methods
};
/// Separate token range for DirectStorage factory methods.
pub(crate) const DSTORAGE_TOKEN_BASE: u64 = GAMEINPUT_TOKEN_BASE + 0x10_000;

/// `IDStorageFileX` IID requested by the title when it opens `G:\\appdata0.rpf`. The observed
/// `OpenFile` call is factory vtable slot 4; its path argument is a UTF-16 `G:` path.
pub(crate) const DSTORAGE_FILE_ID: [u8; 16] = [
    0x9f, 0x4f, 0x70, 0x43, 0xc6, 0x27, 0x9f, 0x4a, 0x88, 0x15, 0xd1, 0x65, 0x27, 0x89, 0x4d, 0xf4,
];
/// The console `IDStorageFileX` interface documents exactly two methods after `IUnknown`:
/// `Close` then `GetHandle`. It is not the desktop `IDStorageFile` interface, which has
/// `GetFileInformation` at slot 4; conflating the two would write a 52-byte structure through a
/// `GetHandle` call that takes no arguments. The vtable therefore ends at slot 4.
pub(crate) const DSTORAGE_FILE_SLOT_COUNT: usize = 5;
pub(crate) const DSTORAGE_FILE_TOKEN_BASE: u64 = DSTORAGE_TOKEN_BASE + 0x10_000;
pub(crate) const DSTORAGE_FILE_METHODS: [&str; DSTORAGE_FILE_SLOT_COUNT] =
    ["QueryInterface", "AddRef", "Release", "Close", "GetHandle"];

pub(crate) fn dstorage_file_token(index: usize) -> u64 {
    DSTORAGE_FILE_TOKEN_BASE + (index as u64) * 0x10
}

pub(crate) fn dstorage_token(index: usize) -> u64 {
    DSTORAGE_TOKEN_BASE + (index as u64) * 0x10
}

/// Separate token range for the D3D12.X device's guest vtable. The device object stores these
/// tokens in its slots; an indirect guest call then lands in the existing host-call dispatcher.
pub(crate) const D3D12_TOKEN_BASE: u64 = DSTORAGE_FILE_TOKEN_BASE + 0x10_000;

pub(crate) fn d3d12_token(index: usize) -> u64 {
    D3D12_TOKEN_BASE + (index as u64) * 0x10
}

/// Guest resource objects use a separate token range from the device so a resource call can be
/// distinguished even when it arrives through the same `d3d12_xs.dll` module route.
pub(crate) const D3D12_RESOURCE_TOKEN_BASE: u64 = D3D12_TOKEN_BASE + 0x10_000;

pub(crate) fn d3d12_resource_token(index: usize) -> u64 {
    D3D12_RESOURCE_TOKEN_BASE + (index as u64) * 0x10
}

/// Guest command-queue objects have their own token range. The queue's vtable entries must not
/// be mistaken for device or resource methods when the same module route dispatches them.
pub(crate) const D3D12_QUEUE_TOKEN_BASE: u64 = D3D12_RESOURCE_TOKEN_BASE + 0x10_000;

pub(crate) fn d3d12_queue_token(index: usize) -> u64 {
    D3D12_QUEUE_TOKEN_BASE + (index as u64) * 0x10
}

/// Guest fence objects have their own token range, separate from queues, resources and the
/// device. A released fence handle therefore cannot be mistaken for another object table.
pub(crate) const D3D12_FENCE_TOKEN_BASE: u64 = D3D12_QUEUE_TOKEN_BASE + 0x10_000;

pub(crate) fn d3d12_fence_token(index: usize) -> u64 {
    D3D12_FENCE_TOKEN_BASE + (index as u64) * 0x10
}

/// Guest command-allocator objects have their own token range. A vtable token therefore cannot
/// be dispatched as a device, queue, fence or resource method even after object reuse.
pub(crate) const D3D12_ALLOCATOR_TOKEN_BASE: u64 = D3D12_FENCE_TOKEN_BASE + 0x10_000;

pub(crate) fn d3d12_allocator_token(index: usize) -> u64 {
    D3D12_ALLOCATOR_TOKEN_BASE + (index as u64) * 0x10
}

/// Guest command-list objects have their own token range, separate from allocators and all
/// earlier object families.
pub(crate) const D3D12_COMMAND_LIST_TOKEN_BASE: u64 = D3D12_ALLOCATOR_TOKEN_BASE + 0x10_000;

pub(crate) fn d3d12_command_list_token(index: usize) -> u64 {
    D3D12_COMMAND_LIST_TOKEN_BASE + (index as u64) * 0x10
}

/// Resolves a command-list vtable token back to its slot. Dispatch uses this so the shared
/// `D3D12CommandListUnsupported` fallback still reports the exact unobserved method.
pub(crate) fn d3d12_command_list_slot(token: u64) -> usize {
    usize::try_from(token.saturating_sub(D3D12_COMMAND_LIST_TOKEN_BASE) / 0x10)
        .unwrap_or(usize::MAX)
}

/// Resolves a command-queue vtable token back to its slot for the shared unsupported fallback.
pub(crate) fn d3d12_queue_slot(token: u64) -> usize {
    usize::try_from(token.saturating_sub(D3D12_QUEUE_TOKEN_BASE) / 0x10).unwrap_or(usize::MAX)
}

#[cfg(target_os = "macos")]
pub(crate) fn d3d12_argument_count(function: &str) -> Option<usize> {
    crate::d3d12::argument_count(function)
        .or_else(|| crate::d3d12::resource_argument_count(function))
        .or_else(|| crate::d3d12::queue_argument_count(function))
        .or_else(|| crate::d3d12::fence_argument_count(function))
        .or_else(|| crate::d3d12::allocator_argument_count(function))
        .or_else(|| crate::d3d12::command_list_argument_count(function))
}

/// Argument counts for the DirectStorage methods this layer handles, including `this`.
pub(crate) fn dstorage_argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "DStorageGetFactory" => 2,
        "OpenFile" => 4,
        "QueryInterface" => 3,
        "AddRef" | "Release" => 1,
        "Close" | "GetHandle" => 1,
        "SetStagingBufferSize" => 2,
        // Unknown factory slots are observed with all Microsoft x64 argument slots so the next
        // real-title run can identify the interface instead of guessing its signature.
        "DStorageUnsupported" => 8,
        "DStorageFileUnsupported" => 8,
        _ => return None,
    })
}

/// The synthetic OEM `ConsoleMode` DWORD the CRT probes during startup. The guest helper at
/// `0x1455deb88` classifies it and its caller at `0x141e1cf60` accepts only statuses whose bit is
/// set in `0x1c2` (1, 6, 7 and 8). `0` and `0x10` are rejected there and trap at `0x141e1d574`,
/// so this answers the lowest value whose returned status the caller accepts (`0x60`, status 6).
/// It is a synthetic value, not a reading of a real registry.
pub const OEM_CONSOLE_MODE: u32 = 0x60;

/// Bound the retained diagnostic history. Live allocations are never discarded because the
/// guest must still be able to free them; only already-freed history is trimmed.
const MAX_CALL_RECORDS: usize = 2_048;
const MAX_ALLOCATION_RECORDS: usize = 2_048;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TaskQueueState {
    work_mode: u32,
    completion_mode: u32,
    refs: u32,
    work_port: u64,
    completion_port: u64,
    terminated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GdkStatus {
    Success,
    InvalidParameter,
    OutOfMemory,
    /// The call completed but the API contract says it failed (for example a null thread handle).
    Failure,
    /// The operation is correct but must wait for another host thread; the dispatcher releases
    /// the GDK mutex, yields and retries instead of blocking while holding it.
    Contended,
    /// A real implementation is possible but is not written yet.
    NotSupported(&'static str),
    /// The export is not in this layer's table.
    NotImplemented(&'static str),
}

impl GdkStatus {
    pub fn is_success(self) -> bool {
        matches!(self, Self::Success)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::InvalidParameter => "invalid-parameter",
            Self::OutOfMemory => "out-of-memory",
            Self::Failure => "failure",
            Self::Contended => "contended",
            Self::NotSupported(_) => "not-supported",
            Self::NotImplemented(_) => "not-implemented",
        }
    }

    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::NotSupported(reason) | Self::NotImplemented(reason) => Some(reason),
            // Failure is a real API result, not an unsupported export.
            _ => None,
        }
    }
}

/// One dispatched call. The order is the guest's call order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallRecord {
    pub module: String,
    pub function: String,
    pub status: GdkStatus,
}

/// One `XMemVirtualAlloc` result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allocation {
    pub guest: u64,
    pub offset: u64,
    pub size: u64,
    pub freed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeapStats {
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub largest_free: u64,
    /// High-water mark of simultaneously live allocations.
    pub peak_used: u64,
    /// Every `XMemVirtualAlloc` request, including refused ones.
    pub allocation_requests: u64,
    /// Every successful `XMemVirtualFree`.
    pub free_requests: u64,
    /// Refused allocations: invalid parameters, fixed-address conflicts and exhaustion.
    pub allocation_failures: u64,
    /// Contiguous free runs. One means the free memory is not externally fragmented.
    pub free_fragments: u64,
}

/// A contiguous free range inside the GDK heap, measured from its base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FreeRun {
    offset: u64,
    size: u64,
}

/// A guest-visible top-level window. The title needs a stable HWND and geometry before it can
/// create a graphics device; native presentation is a separate implementation.
#[derive(Clone, Debug)]
struct VirtualWindow {
    class: String,
    title: String,
    ex_style: u32,
    style: u32,
    width: i32,
    height: i32,
}

/// A registered window class. The atom is what the guest passes back to `CreateWindowEx`; the
/// window procedure is retained because `GetWindowLongPtr(GWLP_WNDPROC)` must report it.
#[derive(Clone, Debug)]
struct RegisteredClass {
    atom: u64,
    wnd_proc: u64,
}

/// `WS_VISIBLE`: `CreateWindowEx` makes a window visible from the start when this style is set.
const WS_VISIBLE: u32 = 0x1000_0000;

/// CRT `malloc` blocks carry a 16-byte header immediately before the returned pointer. The
/// header stores the whole block size (including itself) and a magic value so `free` can reject
/// pointers that did not come from this allocator and catch a double free.
const CRT_HEADER_BYTES: u64 = 16;
const CRT_ALIGNMENT: u64 = 16;
const CRT_MAGIC: u64 = 0x454c_5643_5254_3031; // "ELVCRT01"
const CRT_ARENA_MIN: u64 = 0x4_0000; // 256 KiB of virtual address space per arena
const CRT_ARENA_ALIGN: u64 = ALLOCATION_GRANULARITY;

/// A CRT arena. Its free list is in arena-relative offsets, so a block can be freed without
/// knowing which page it came from.
#[derive(Default)]
struct CrtArena {
    base: u64,
    size: u64,
    free: Vec<FreeRun>,
}

impl CrtArena {
    fn take(&mut self, total: u64) -> Option<u64> {
        let index = self.free.iter().position(|run| run.size >= total)?;
        let run = self.free[index];
        if run.size == total {
            self.free.remove(index);
        } else {
            self.free[index].offset += total;
            self.free[index].size -= total;
        }
        Some(run.offset)
    }

    fn release(&mut self, offset: u64, total: u64) {
        self.free.push(FreeRun {
            offset,
            size: total,
        });
        self.free.sort_by_key(|run| run.offset);
        let mut merged: Vec<FreeRun> = Vec::with_capacity(self.free.len());
        for run in self.free.drain(..) {
            if let Some(previous) = merged.last_mut() {
                if previous.offset + previous.size == run.offset {
                    previous.size += run.size;
                    continue;
                }
            }
            merged.push(run);
        }
        self.free = merged;
    }
}

/// The CRT heap. It is deliberately separate from `XMemVirtualAlloc`: CRT small-object
/// allocations must not consume the GDK heap's 64 KiB granularity or its bounded 8 MiB budget.
#[derive(Default)]
struct CrtHeap {
    arenas: Vec<CrtArena>,
}

impl CrtHeap {
    fn allocate(&mut self, memory: &mut dyn Memory, total: u64) -> Result<Option<u64>, GdkError> {
        for arena in &mut self.arenas {
            let Some(offset) = arena.take(total) else {
                continue;
            };
            let block = arena.base + offset;
            let mut header = [0_u8; CRT_HEADER_BYTES as usize];
            header[..8].copy_from_slice(&total.to_le_bytes());
            header[8..].copy_from_slice(&CRT_MAGIC.to_le_bytes());
            memory
                .write(block, &header)
                .map_err(|_| GdkError::GuestMemory(block, CRT_HEADER_BYTES as usize))?;
            return Ok(Some(block + CRT_HEADER_BYTES));
        }
        Ok(None)
    }

    fn block_total(&self, memory: &dyn Memory, pointer: u64) -> Option<u64> {
        for arena in &self.arenas {
            let Some(relative) = pointer.checked_sub(arena.base + CRT_HEADER_BYTES) else {
                continue;
            };
            if relative >= arena.size {
                continue;
            }
            let block = pointer - CRT_HEADER_BYTES;
            let mut header = [0_u8; CRT_HEADER_BYTES as usize];
            memory.read(block, &mut header).ok()?;
            let total = u64::from_le_bytes(header[..8].try_into().ok()?);
            let magic = u64::from_le_bytes(header[8..].try_into().ok()?);
            if magic == CRT_MAGIC
                && total >= CRT_HEADER_BYTES
                && relative
                    .checked_add(total)
                    .is_some_and(|end| end <= arena.size)
            {
                return Some(total);
            }
            return None;
        }
        None
    }

    fn release(&mut self, memory: &mut dyn Memory, pointer: u64) -> Result<bool, GdkError> {
        for arena in &mut self.arenas {
            let Some(relative) = pointer.checked_sub(arena.base + CRT_HEADER_BYTES) else {
                continue;
            };
            if relative >= arena.size {
                continue;
            }
            let block = pointer - CRT_HEADER_BYTES;
            let mut header = [0_u8; CRT_HEADER_BYTES as usize];
            if memory.read(block, &mut header).is_err() {
                return Ok(false);
            }
            let total = u64::from_le_bytes(header[..8].try_into().expect("CRT size field"));
            let magic = u64::from_le_bytes(header[8..].try_into().expect("CRT magic field"));
            if magic != CRT_MAGIC
                || total < CRT_HEADER_BYTES
                || relative
                    .checked_add(total)
                    .is_none_or(|end| end > arena.size)
            {
                return Ok(false);
            }
            // Invalidate the header before releasing the range. A second free of the same
            // pointer is rejected instead of creating two overlapping free runs.
            memory
                .write(block, &[0_u8; CRT_HEADER_BYTES as usize])
                .map_err(|_| GdkError::GuestMemory(block, CRT_HEADER_BYTES as usize))?;
            arena.release(relative, total);
            return Ok(true);
        }
        Ok(false)
    }
}

#[derive(Default)]
struct CriticalSectionState {
    owner: Option<ThreadId>,
    recursion: u32,
}

/// Host-side state for one `SRWLOCK`. The guest word stays zero: Windows treats the lock as
/// opaque and requires callers to use the APIs, so ownership lives here.
#[derive(Default)]
struct SrwLockState {
    exclusive: Option<ThreadId>,
    shared: u32,
}

/// One live GameInput callback registration. The provider has no devices or readings, so none
/// of these can fire; the record exists so registration, unregistration and token lifetime are
/// real rather than fabricated success with an untracked token.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GameInputCallback {
    method: &'static str,
    device: u64,
    context: u64,
    function: u64,
    /// `StopCallback` prevents delivery but leaves the token allocated until
    /// `UnregisterCallback`; with no devices it can never be delivered either way.
    stopped: bool,
}

/// Host state for one real file opened through the observed DirectStorage `OpenFile` slot.
pub(crate) struct DStorageFile {
    file: Option<std::fs::File>,
    refs: u32,
}

/// A real read-only Win32 file handle. Guest-visible handle values are opaque tokens into this
/// table; no host file descriptor is ever exposed to the guest.
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

pub(crate) struct HostFile {
    file: std::fs::File,
    offset: u64,
    /// The title opens asset files with no-buffering and passes a local `OVERLAPPED` carrying the
    /// archive block offset. Win32 only uses that offset for overlapped handles, but the observed
    /// Xbox guest path relies on it for both forms. Ordinary synchronous handles keep Win32's
    /// file-position semantics.
    explicit_offsets: bool,
}

/// The result of one guest import call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GdkCall {
    pub value: u64,
    pub status: GdkStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GdkError {
    UnknownModule(String),
    GuestMemory(u64, usize),
    /// A guest value is structurally valid but would make the host allocate or format an
    /// unreasonable amount. The caller reports this as a provider error, never as success.
    InvalidParameter(String),
}

impl fmt::Display for GdkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownModule(module) => {
                write!(f, "no GDK layer handles module {module}")
            }
            Self::GuestMemory(address, length) => write!(
                f,
                "the title passed guest address 0x{address:x}, which cannot supply {length} byte(s)"
            ),
            Self::InvalidParameter(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for GdkError {}

/// The GDK host layer: runtime state, a bounded heap and a call log.
pub struct Gdk {
    heap_base: u64,
    heap_size: u64,
    free: Vec<FreeRun>,
    allocations: Vec<Allocation>,
    calls: Vec<CallRecord>,
    calls_dropped: u64,
    allocation_history_dropped: u64,
    unsupported_calls: u64,
    used: u64,
    title_id: u32,
    initialized: bool,
    active: bool,
    peak_used: u64,
    allocation_requests: u64,
    free_requests: u64,
    allocation_failures: u64,
    commode: Option<u64>,
    fmode: Option<u64>,
    onexit: Vec<u64>,
    /// Per-thread exit callbacks. They are separate from the process-exit list: Windows runs
    /// them when the registering thread exits, not when the process does.
    tls_atexit: Vec<u64>,
    thread_locale: u32,
    image_base: u64,
    modules: Vec<(String, u64)>,
    dynamic_requests: Vec<(String, String)>,
    /// Dynamic exports with a registered host-call token. `GetProcAddress` returns only these
    /// tokens; an unknown name still fails with ERROR_PROC_NOT_FOUND.
    dynamic_exports: HashMap<(String, String), u64>,
    /// Export tables of the support DLLs the loader mapped. A dynamic lookup against a shipped
    /// image returns the export's real guest address, not a host token.
    support_exports: Option<Arc<crate::exports::ExportIndex>>,
    critical_sections: HashMap<u64, CriticalSectionState>,
    srw_locks: HashMap<u64, SrwLockState>,
    registry_requests: Vec<(u64, String)>,
    /// Synthetic registry handles mapped back to the key they were opened for.
    registry_handles: HashMap<u64, (u64, String)>,
    /// Next never-zero handle handed to the guest, independent of any output pointer.
    next_registry_handle: u64,
    command_line: String,
    /// Path of the main image, returned by `GetModuleFileNameA/W`. It is separate from the
    /// command line because a Windows process can be launched with arguments that are not part
    /// of its module path.
    image_path: Option<String>,
    command_line_a: Option<u64>,
    command_line_w: Option<u64>,
    /// The ANSI command line with the program name removed, as the CRT hands it to WinMain.
    winmain_command_line_a: Option<u64>,
    /// The CRT's `argv` block: a `char**` array cell returned by `__p___argv`, and the `int`
    /// returned by `__p___argc`. Both are materialised lazily from the command line.
    argv_cell: Option<u64>,
    argc_cell: Option<u64>,
    virtual_memory_config: Option<u32>,
    /// The unified guest space, used for reservations larger than the small GDK heap. The loader
    /// installs it once; a detached `Gdk` has none and refuses large requests instead of
    /// returning an address it cannot map.
    space: Option<Arc<SharedSpace>>,
    /// GPU-scale reservations made directly in the guest space, keyed by their guest base.
    virtual_allocations: Vec<(u64, u64)>,
    /// Single owner of GPU pages, GDK physical-page sections and their 4 KiB frame numbers.
    gpu_pages: GpuPageManager,
    /// Window classes registered through the ANSI/Unicode `RegisterClassEx` pair. The guest
    /// sees a stable atom; the window procedure is retained for queries and later dispatch.
    window_classes: HashMap<String, RegisteredClass>,
    next_window_atom: u64,
    /// Virtual top-level windows created from registered classes. They have stable guest handles
    /// and geometry for the title's message path, but no native AppKit window yet.
    windows: HashMap<u64, VirtualWindow>,
    next_window_handle: u64,
    /// The six `xgameruntime.dll` API-implementation exports. They are documented clean-room
    /// entry points, not ordinary GDK functions: the initializers record the title's requested
    /// runtime version and `QueryApiImpl` hands out COM objects for the classes this layer
    /// actually models.
    api_impl_initialized: bool,
    api_impl_gdk_version: u64,
    api_impl_gs_version: u64,
    api_impl_flags: u64,
    api_impl_options: Option<ApiImplOptions>,
    /// Winsock startup state. `WSAStartup` reports a real Winsock 2.0 environment; no socket
    /// provider is modelled yet, so the BSD socket exports stay explicitly unresolved.
    winsock_started: u32,
    wsa_last_error: u32,
    threading_object: Option<u64>,
    threading_refs: u32,
    gameinput_object: Option<u64>,
    gameinput_refs: u32,
    gameinput_callbacks: HashMap<u64, GameInputCallback>,
    next_gameinput_callback_token: u64,
    gameinput_focus_policy: u64,
    gameinput_epoch: Instant,
    dstorage_object: Option<u64>,
    dstorage_refs: u32,
    /// A real, bounded host-side staging allocation configured through the observed
    /// `SetStagingBufferSize` slot. No queue consumes it yet, so it is not presented as a
    /// working DirectStorage pipeline.
    dstorage_staging: Option<Vec<u8>>,
    /// Guest `IDStorageFileX` objects opened from real files beneath the package root.
    dstorage_files: HashMap<u64, DStorageFile>,
    /// The D3D12.X device object, its retained Metal backend and the last creation result. It is
    /// absent only before `xbox_start` installs the Part 1 backend.
    #[cfg(target_os = "macos")]
    d3d12: crate::d3d12::State,
    /// The guest event table installed by the dispatcher after it creates the thread runtime.
    /// A fence completion handler calls this without taking the GDK lock; keeping the sink here
    /// lets `SetEventOnCompletion` register a non-blocking notification from inside a GDK call.
    #[cfg(target_os = "macos")]
    guest_event_signal: Option<Arc<dyn GuestEventSink>>,
    /// Number of real fence completion handlers that actually signalled a guest event. The
    /// counter is shared with callbacks so diagnostics can read it without locking GDK.
    #[cfg(target_os = "macos")]
    fence_event_count: Arc<std::sync::atomic::AtomicU64>,
    /// Real read-only Win32 handles opened by the title's asset path.
    host_files: HashMap<u64, HostFile>,
    next_host_file_handle: u64,
    /// The package directory that the title's `G:` drive names. It is discovered from the image
    /// location and never guessed; file APIs refuse access when it is absent or when a path
    /// escapes it.
    game_root: Option<PathBuf>,
    /// Guest threads whose thread-local time-sensitive bit is set. Guest threads run on real host
    /// threads, and `windows::current_thread_id` assigns each host thread the same id the guest
    /// observes through `GetCurrentThreadId`, so this matches the GDK's per-thread contract.
    time_sensitive_threads: HashSet<u32>,
    current_task_queue: u64,
    /// Task queues created through the XThreading object, keyed by their opaque guest handle.
    /// No worker threads or callback submissions exist yet, so an empty queue is the only
    /// state a created queue can be in.
    /// Ranges in the GDK heap owned by the runtime itself (the COM object, the CRT argv
    /// block). The title can see their addresses but must not be able to free them back into
    /// the heap and have them reused while a vtable or the argv array still points there.
    internal_allocations: Vec<(u64, u64)>,
    /// Small-object allocations made through the CRT heap (`malloc`, `calloc`, `realloc`).
    crt: CrtHeap,
    /// One queue object per created queue, keyed by an internal id, plus the guest handles that
    /// refer to it. Duplicating a handle must not clone the queue: both handles have to observe
    /// the same ports, termination state and lifetime.
    task_queues: HashMap<u64, TaskQueueState>,
    task_queue_handles: HashMap<u64, u64>,
    next_task_queue_handle: u64,
    /// App-state notification registrations. A desktop runtime has no suspend/resume state
    /// machine, so the callback is recorded and never fired; the registration itself is real.
    app_state_notifications: HashMap<u64, (u64, u64)>,
    app_constrained_notifications: HashMap<u64, (u64, u64)>,
    next_app_state_handle: u64,
}

impl Gdk {
    /// Binds the GDK allocator to a heap range that is already mapped in the guest space.
    ///
    /// `heap_bytes` is truncated to the allocation granularity; the loader reserves at least one
    /// granularity. No memory is allocated here, so `XMemVirtualAlloc` results are addresses the
    /// guest can dereference through the same [`Memory`] the interpreter uses.
    pub fn new(title_id: u32, heap_base: u64, heap_bytes: usize) -> Self {
        // Never advertise more memory than the loader actually reserved: a short heap maps to
        // zero usable granularities rather than a range that would fault outside the mapping.
        let heap_size = (u64::try_from(heap_bytes).unwrap_or(0) / ALLOCATION_GRANULARITY)
            * ALLOCATION_GRANULARITY;
        let free = if heap_size == 0 {
            Vec::new()
        } else {
            vec![FreeRun {
                offset: 0,
                size: heap_size,
            }]
        };
        Self {
            heap_base,
            heap_size,
            free,
            allocations: Vec::new(),
            calls: Vec::new(),
            calls_dropped: 0,
            allocation_history_dropped: 0,
            unsupported_calls: 0,
            used: 0,
            title_id,
            initialized: false,
            active: false,
            peak_used: 0,
            allocation_requests: 0,
            free_requests: 0,
            allocation_failures: 0,
            commode: None,
            fmode: None,
            onexit: Vec::new(),
            tls_atexit: Vec::new(),
            thread_locale: 0,
            image_base: 0,
            modules: Vec::new(),
            dynamic_requests: Vec::new(),
            dynamic_exports: HashMap::new(),
            support_exports: None,
            critical_sections: HashMap::new(),
            srw_locks: HashMap::new(),
            registry_requests: Vec::new(),
            registry_handles: HashMap::new(),
            next_registry_handle: 1,
            command_line: String::new(),
            image_path: None,
            command_line_a: None,
            command_line_w: None,
            winmain_command_line_a: None,
            argv_cell: None,
            argc_cell: None,
            virtual_memory_config: None,
            space: None,
            virtual_allocations: Vec::new(),
            gpu_pages: GpuPageManager::new(ResidencyPolicy::disabled(), DEFAULT_GPU_VA_BASE),
            window_classes: HashMap::new(),
            next_window_atom: 0x1000,
            windows: HashMap::new(),
            next_window_handle: 0x6b00_0000_0000,
            api_impl_initialized: false,
            api_impl_gdk_version: 0,
            api_impl_gs_version: 0,
            api_impl_flags: 0,
            api_impl_options: None,
            winsock_started: 0,
            wsa_last_error: 0,
            threading_object: None,
            threading_refs: 0,
            gameinput_object: None,
            gameinput_refs: 0,
            gameinput_callbacks: HashMap::new(),
            next_gameinput_callback_token: 1,
            gameinput_focus_policy: 0,
            gameinput_epoch: Instant::now(),
            dstorage_object: None,
            dstorage_refs: 0,
            dstorage_staging: None,
            dstorage_files: HashMap::new(),
            #[cfg(target_os = "macos")]
            d3d12: crate::d3d12::State::new(),
            #[cfg(target_os = "macos")]
            guest_event_signal: None,
            #[cfg(target_os = "macos")]
            fence_event_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            host_files: HashMap::new(),
            // File handles occupy their own high namespace. Thread runtime event/semaphore handles
            // start at 0x1000, so sharing that base would let CloseHandle close the wrong object.
            next_host_file_handle: 0x7100_0000_0000,
            game_root: None,
            time_sensitive_threads: HashSet::new(),
            current_task_queue: 0,
            internal_allocations: Vec::new(),
            crt: CrtHeap::default(),
            task_queues: HashMap::new(),
            task_queue_handles: HashMap::new(),
            next_task_queue_handle: 0x6a00_0000_0000,
            app_state_notifications: HashMap::new(),
            app_constrained_notifications: HashMap::new(),
            next_app_state_handle: 1,
        }
    }

    /// Binds the guest space used for GPU-scale virtual reservations. The loader calls this for
    /// every loaded image; the range itself is reserved by the loader.
    pub fn bind_guest_space(&mut self, space: Arc<SharedSpace>) {
        self.space = Some(space);
    }

    /// Installs the one Metal device created by `xbox-start`. The D3D12.X device object retains
    /// this Arc, and the GPU page manager uses the same device for shared page buffers; a device
    /// create call never creates a second `MTLDevice`.
    #[cfg(target_os = "macos")]
    pub fn set_metal_backend(&mut self, metal: Arc<MetalBackend>) {
        let info = metal.info();
        self.gpu_pages.set_metal_backend(Arc::clone(&metal));
        self.d3d12.set_metal(metal);
        let override_text = std::env::var(GPU_BUDGET_OVERRIDE_ENV).ok();
        let budget = resolve_budget_bytes(
            info.recommended_max_working_set_size,
            override_text.as_deref(),
        );
        self.d3d12
            .set_residency_policy(ResidencyPolicy::from_budget(budget));
    }

    /// Installs the dispatcher's guest event table. The callback is called from a Metal
    /// completion thread and must only touch that table, never this `Gdk` mutex.
    #[cfg(target_os = "macos")]
    pub(crate) fn set_guest_event_signal(&mut self, signal: Arc<dyn GuestEventSink>) {
        self.guest_event_signal = Some(signal);
    }

    /// Number of guest event notifications delivered by real fence completion handlers.
    #[cfg(target_os = "macos")]
    pub(crate) fn fence_event_count(&self) -> u64 {
        self.fence_event_count
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// What happened at the D3D12.X device boundary, for `xbox-start`'s H GFX line and tests.
    #[cfg(target_os = "macos")]
    pub fn d3d12_status(&self) -> crate::d3d12::Status {
        self.d3d12.status()
    }

    /// Records the command-list slot dispatch resolved from the host token, so a shared fallback
    /// symbol still reports the exact unobserved method.
    #[cfg(target_os = "macos")]
    pub(crate) fn note_command_list_unsupported(&mut self, slot: usize) {
        self.d3d12.note_command_list_unsupported(slot);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn note_queue_unsupported(&mut self, slot: usize) {
        self.d3d12.note_queue_unsupported(slot);
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn pending_command_list_unsupported_slot(&self) -> Option<usize> {
        self.d3d12.pending_command_list_unsupported_slot
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn pending_queue_unsupported_slot(&self) -> Option<usize> {
        self.d3d12.pending_queue_unsupported_slot
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn device_refs(&self) -> u32 {
        self.d3d12.refs
    }

    /// Sets the process command line returned by `GetCommandLineA`/`GetCommandLineW`. The loader
    /// passes the image path the host actually opened; the buffers are materialised lazily in
    /// guest memory on the first call, so a guest can read and modify them like any other buffer.
    pub fn set_command_line(&mut self, line: impl Into<String>) {
        self.command_line = line.into();
        self.command_line_a = None;
        self.command_line_w = None;
        self.winmain_command_line_a = None;
        self.argv_cell = None;
        self.argc_cell = None;
    }

    pub fn command_line(&self) -> &str {
        &self.command_line
    }

    /// Records the main image path used by `GetModuleFileNameA/W`.
    pub fn set_image_path(&mut self, path: impl Into<String>) {
        self.image_path = Some(path.into());
    }

    /// Writes the main image's path into the caller's buffer. Only the main image is a loaded
    /// module here, so any other handle reports ERROR_MOD_NOT_FOUND rather than inventing a
    /// path. Windows truncates to `nSize - 1` characters and returns `nSize` when the buffer is
    /// too small; that exact convention is reproduced.
    fn module_file_name(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
        wide: bool,
    ) -> Result<(u64, GdkStatus), GdkError> {
        const ERROR_MOD_NOT_FOUND: u32 = 126;
        let module = arguments.first().copied().unwrap_or(0);
        let buffer = arguments.get(1).copied().unwrap_or(0);
        let size = arguments.get(2).copied().unwrap_or(0) as u32;
        if buffer == 0 || size == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let Some(path) = self.image_path.as_deref() else {
            crate::windows::set_last_error(ERROR_MOD_NOT_FOUND);
            return Ok((0, GdkStatus::Success));
        };
        if module != 0 && module != self.image_base {
            crate::windows::set_last_error(ERROR_MOD_NOT_FOUND);
            return Ok((0, GdkStatus::Success));
        }
        let capacity = size as usize;
        if wide {
            let units: Vec<u16> = path.encode_utf16().collect();
            let count = units.len().min(capacity.saturating_sub(1));
            let mut bytes = Vec::with_capacity(count * 2 + 2);
            for unit in &units[..count] {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes.extend_from_slice(&0_u16.to_le_bytes());
            memory
                .write(buffer, &bytes)
                .map_err(|_| GdkError::GuestMemory(buffer, bytes.len()))?;
            if units.len() < capacity {
                Ok((count as u64, GdkStatus::Success))
            } else {
                Ok((u64::from(size), GdkStatus::Success))
            }
        } else {
            let bytes = path.as_bytes();
            let count = bytes.len().min(capacity.saturating_sub(1));
            let mut out = bytes[..count].to_vec();
            out.push(0);
            memory
                .write(buffer, &out)
                .map_err(|_| GdkError::GuestMemory(buffer, out.len()))?;
            if bytes.len() < capacity {
                Ok((count as u64, GdkStatus::Success))
            } else {
                Ok((u64::from(size), GdkStatus::Success))
            }
        }
    }

    pub fn heap_range(&self) -> (u64, u64) {
        (self.heap_base, self.heap_size)
    }

    pub fn title_id(&self) -> u32 {
        self.title_id
    }

    pub fn initialized(&self) -> bool {
        self.initialized
    }

    pub fn active(&self) -> bool {
        self.active
    }

    pub fn calls(&self) -> &[CallRecord] {
        &self.calls
    }

    /// Calls evicted from the bounded diagnostic history. The call counters still count every
    /// dispatch; only the retained records are capped.
    pub fn calls_dropped(&self) -> u64 {
        self.calls_dropped
    }

    pub fn allocations(&self) -> &[Allocation] {
        &self.allocations
    }

    pub fn allocation_history_dropped(&self) -> u64 {
        self.allocation_history_dropped
    }

    /// How many calls reached an export this layer does not implement. This counts the whole
    /// run, not only the retained diagnostic window.
    pub fn unsupported(&self) -> usize {
        usize::try_from(self.unsupported_calls).unwrap_or(usize::MAX)
    }

    pub fn heap_stats(&self) -> HeapStats {
        let free: u64 = self.free.iter().map(|run| run.size).sum();
        HeapStats {
            total: self.heap_size,
            used: self.used,
            free,
            largest_free: self.free.iter().map(|run| run.size).max().unwrap_or(0),
            peak_used: self.peak_used,
            allocation_requests: self.allocation_requests,
            free_requests: self.free_requests,
            allocation_failures: self.allocation_failures,
            free_fragments: self.free.len() as u64,
        }
    }

    /// Allocates one CRT block. New arenas come from the unified guest space when one is bound
    /// (the real loader path); the detached test path falls back to the bounded GDK heap. The
    /// two paths never share bookkeeping: a CRT arena is marked runtime-owned, so a stray
    /// `XMemVirtualFree` cannot release it underneath live `malloc` pointers.
    fn crt_allocate(
        &mut self,
        memory: &mut dyn Memory,
        size: u64,
    ) -> Result<Option<u64>, GdkError> {
        let Some(total) = crt_total(size) else {
            return Ok(None);
        };
        if let Some(pointer) = self.crt.allocate(memory, total)? {
            return Ok(Some(pointer));
        }
        let Some(arena_size) = crt_arena_size(total) else {
            return Ok(None);
        };
        let Some((base, length)) = self.crt_new_arena(memory, arena_size)? else {
            return Ok(None);
        };
        self.crt.arenas.push(CrtArena {
            base,
            size: length,
            free: vec![FreeRun {
                offset: 0,
                size: length,
            }],
        });
        self.crt.allocate(memory, total)
    }

    fn crt_new_arena(
        &mut self,
        memory: &mut dyn Memory,
        size: u64,
    ) -> Result<Option<(u64, u64)>, GdkError> {
        let Some(aligned) = size
            .checked_add(CRT_ARENA_ALIGN - 1)
            .map(|value| value & !(CRT_ARENA_ALIGN - 1))
        else {
            return Ok(None);
        };
        if let Some(space) = self.space.clone() {
            let result = space
                .with(|space| {
                    space.allocate(
                        aligned,
                        0x1000,
                        Protection::ReadWrite,
                        RegionKind::Heap,
                        "crt heap",
                    )
                })
                .map_err(|_| {
                    GdkError::InvalidParameter("the guest address space lock is unavailable".into())
                })?;
            let Ok(region) = result else {
                return Ok(None);
            };
            self.internal_allocations.push((region.start, region.len));
            return Ok(Some((region.start, region.len)));
        }
        let (base, status) = self.virtual_alloc(memory, &[0, aligned, 0, 0])?;
        if !status.is_success() || base == 0 {
            return Ok(None);
        }
        self.internal_allocations.push((base, aligned));
        Ok(Some((base, aligned)))
    }

    fn crt_malloc(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let size = arguments.first().copied().unwrap_or(0);
        let Some(pointer) = self.crt_allocate(memory, size)? else {
            return Ok((0, GdkStatus::OutOfMemory));
        };
        if trace_enabled() {
            eprintln!("[CRT] malloc size=0x{size:x} -> 0x{pointer:x}");
        }
        Ok((pointer, GdkStatus::Success))
    }

    fn crt_calloc(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let count = arguments.first().copied().unwrap_or(0);
        let size = arguments.get(1).copied().unwrap_or(0);
        let Some(total) = count.checked_mul(size) else {
            return Ok((0, GdkStatus::InvalidParameter));
        };
        let Some(pointer) = self.crt_allocate(memory, total)? else {
            return Ok((0, GdkStatus::OutOfMemory));
        };
        zero_guest(memory, pointer, total)?;
        if trace_enabled() {
            eprintln!("[CRT] calloc count=0x{count:x} size=0x{size:x} -> 0x{pointer:x}");
        }
        Ok((pointer, GdkStatus::Success))
    }

    fn crt_realloc(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let pointer = arguments.first().copied().unwrap_or(0);
        let size = arguments.get(1).copied().unwrap_or(0);
        if pointer == 0 {
            return self.crt_malloc(memory, &[size]);
        }
        if size == 0 {
            return Ok((0, self.crt_free(memory, pointer)?));
        }
        let Some(total) = self.crt.block_total(memory, pointer) else {
            return Ok((0, GdkStatus::InvalidParameter));
        };
        let payload = total - CRT_HEADER_BYTES;
        if size <= payload {
            return Ok((pointer, GdkStatus::Success));
        }
        let Some(new_pointer) = self.crt_allocate(memory, size)? else {
            return Ok((0, GdkStatus::OutOfMemory));
        };
        copy_guest(memory, pointer, new_pointer, payload)?;
        if !self.crt.release(memory, pointer)? {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        if trace_enabled() {
            eprintln!("[CRT] realloc 0x{pointer:x} -> 0x{new_pointer:x} size=0x{size:x}");
        }
        Ok((new_pointer, GdkStatus::Success))
    }

    fn crt_free(&mut self, memory: &mut dyn Memory, pointer: u64) -> Result<GdkStatus, GdkError> {
        if pointer == 0 {
            return Ok(GdkStatus::Success);
        }
        if self.crt.release(memory, pointer)? {
            Ok(GdkStatus::Success)
        } else {
            Ok(GdkStatus::InvalidParameter)
        }
    }

    /// Dispatches one guest import call.
    ///
    /// `memory` is the unified guest space, used for out-parameters the title passes by pointer
    /// and for every heap address an allocation returns.
    pub fn call(
        &mut self,
        memory: &mut dyn Memory,
        module: &str,
        function: &str,
        arguments: &[u64],
    ) -> Result<GdkCall, GdkError> {
        if function == "RegOpenKeyW" && trace_enabled() {
            eprintln!("[GDKCALL] module={} function={}", module, function);
        }
        let module = normalize_module(module);
        if !is_gdk_module(&module) {
            return Err(GdkError::UnknownModule(module));
        }
        if module == "gameinput" {
            let call = self.gameinput_call(memory, function, arguments)?;
            // GameInput methods are reachable through vtable host tokens rather than the IAT, so
            // they must be recorded here instead of being lost behind the early return. Keep the
            // method name and arguments visible under the existing diagnostic switch: this is how
            // a real-title run distinguishes a bound `GameInputCreate` from an invoked object.
            if trace_enabled() {
                let shown = arguments.len().min(8);
                eprintln!(
                    "[GAMEINPUT] {} args={:x?} -> 0x{:x} ({})",
                    function,
                    &arguments[..shown],
                    call.value,
                    call.status.label()
                );
            }
            self.push_call(module, function.to_owned(), call.status);
            return Ok(call);
        }
        if module == "xcrdapi" {
            let call = self.dstorage_call(memory, function, arguments)?;
            if trace_enabled() {
                let shown = arguments.len().min(8);
                eprintln!(
                    "[DSTORAGE] {} args={:x?} -> 0x{:x} ({})",
                    function,
                    &arguments[..shown],
                    call.value,
                    call.status.label()
                );
            }
            self.push_call(module, function.to_owned(), call.status);
            return Ok(call);
        }
        if module == "kernel32" || module.starts_with("api-ms-win-core-file") {
            if let Some(call) = self.file_call(memory, function, arguments)? {
                if trace_enabled() {
                    eprintln!(
                        "[WINFILE] {} args={:x?} -> 0x{:x} ({})",
                        function,
                        &arguments[..arguments.len().min(8)],
                        call.value,
                        call.status.label()
                    );
                }
                self.push_call(module, function.to_owned(), call.status);
                return Ok(call);
            }
        }
        let windows = crate::windows::call(memory, &module, function, arguments)?;
        let (value, status) = match windows {
            Some(call) => call,
            None => {
                if trace_enabled() {
                    eprintln!("[GDKNONE] module={} function={}", module, function);
                }
                match (module.as_str(), function) {
                (_, "__p__commode") => self.crt_global(memory, true)?,
                (_, "__p__fmode") => self.crt_global(memory, false)?,
                (_, "_register_onexit_function") => self.register_onexit(arguments),
                (_, "_crt_atexit") => self.register_crt_atexit(arguments),
                (_, "_register_thread_local_exe_atexit_callback") => {
                    self.register_thread_local_exe_atexit(arguments)
                }
                (_, "_get_narrow_winmain_command_line") => {
                    (self.winmain_command_line_pointer(memory)?, GdkStatus::Success)
                }
                (_, "AcquireSRWLockExclusive") => {
                    self.acquire_srw_lock(arguments, true, false)
                }
                (_, "AcquireSRWLockShared") => {
                    self.acquire_srw_lock(arguments, false, false)
                }
                (_, "TryAcquireSRWLockExclusive") => {
                    self.acquire_srw_lock(arguments, true, true)
                }
                (_, "TryAcquireSRWLockShared") => {
                    self.acquire_srw_lock(arguments, false, true)
                }
                (_, "ReleaseSRWLockExclusive") => self.release_srw_lock(arguments, true),
                (_, "ReleaseSRWLockShared") => self.release_srw_lock(arguments, false),
                (_, "GetModuleFileNameW") => {
                    self.module_file_name(memory, arguments, true)?
                }
                (_, "GetModuleFileNameA") => {
                    self.module_file_name(memory, arguments, false)?
                }
                (_, "LoadLibraryExW") => self.load_library_ex(memory, arguments)?,
                (_, "LoadLibraryW") => self.load_library_w(memory, arguments)?,
                (_, "LoadLibraryA") => self.load_library_a(memory, arguments)?,
                (_, "GetCommandLineA") => {
                    (self.command_line_pointer(memory, false)?, GdkStatus::Success)
                }
                (_, "GetCommandLineW") => {
                    (self.command_line_pointer(memory, true)?, GdkStatus::Success)
                }
                (_, "_configthreadlocale") => self.config_thread_locale(arguments),
                (_, "GetModuleHandleW") => self.get_module_handle(memory, arguments, true)?,
                (_, "GetModuleHandleA") => self.get_module_handle(memory, arguments, false)?,
                (_, "GetProcAddress") => self.get_proc_address(memory, arguments)?,
                (_, "EnterCriticalSection") => self.enter_critical_section(memory, arguments)?,
                (_, "LeaveCriticalSection") => self.leave_critical_section(memory, arguments)?,
                (_, "DeleteCriticalSection") => self.delete_critical_section(memory, arguments)?,
                (_, "RegOpenKeyW") => {
                    if trace_enabled() { eprintln!("[ARM] RegOpenKeyW"); }
                    self.reg_open_key(memory, arguments)?
                }
                (_, "RegQueryValueExW") => {
                    if trace_enabled() { eprintln!("[ARM] RegQueryValueExW"); }
                    self.reg_query_value(memory, arguments)?
                }
                (_, "RegCloseKey") => self.reg_close_key(arguments)?,
                ("xgameruntime", "XGameRuntimeInitialize") => {
                    // The high-level entry point and `InitializeApiImpl*` must share one state:
                    // `QueryApiImpl` gates on `api_impl_initialized`, not on the older flag.
                    self.api_impl_initialized = true;
                    self.initialized = true;
                    (0, GdkStatus::Success)
                }
                ("xgameruntime", "XGameRuntimeUninitialize") => self.uninitialize_api_impl(),
                ("xgameruntime", "XGameRuntimeIsInitialized") => {
                    (u64::from(self.initialized), GdkStatus::Success)
                }
                ("xgameruntime", "XGameGetXboxTitleId") => {
                    let pointer = arguments.first().copied().unwrap_or(0);
                    self.write_title_id(memory, pointer)?
                }
                ("xgameruntime", "XGameIsCurrentGameActive") => {
                    (u64::from(self.active), GdkStatus::Success)
                }
                ("xgameruntime", "XGameActivate") => {
                    self.active = true;
                    (0, GdkStatus::Success)
                }
                ("xgameruntime", "XGameDeactivate") => {
                    self.active = false;
                    (0, GdkStatus::Success)
                }
                ("xgameruntime", "InitializeApiImpl") => {
                    self.initialize_api_impl(memory, arguments, false)
                }
                ("xgameruntime", "InitializeApiImplEx") => {
                    self.initialize_api_impl(memory, arguments, false)
                }
                ("xgameruntime", "InitializeApiImplEx2") => {
                    self.initialize_api_impl(memory, arguments, true)
                }
                ("xgameruntime", "UninitializeApiImpl") => self.uninitialize_api_impl(),
                ("xgameruntime", "QueryApiImpl") => self.query_api_impl(memory, arguments)?,
                ("xgameruntime", "XErrorReport") => self.xerror_report(memory, arguments),
                ("xgameruntime", "QueryInterface") => {
                    self.object_query_interface(memory, arguments)?
                }
                ("xgameruntime", "AddRef") => self.object_add_ref(arguments),
                ("xgameruntime", "Release") => self.object_release(arguments),
                ("xgameruntime", "XThreadSetTimeSensitive") => self.set_time_sensitive(arguments),
                ("xgameruntime", "XThreadIsTimeSensitive") => {
                    self.is_time_sensitive(arguments)
                }
                ("xgameruntime", "XThreadAssertNotTimeSensitive") => {
                    self.assert_not_time_sensitive(arguments)
                }
                ("xgameruntime", "XTaskQueueCreate") => {
                    self.task_queue_create(memory, arguments)?
                }
                ("xgameruntime", "XTaskQueueGetPort") => {
                    self.task_queue_get_port(memory, arguments)?
                }
                ("xgameruntime", "XTaskQueueDuplicateHandle") => {
                    self.task_queue_duplicate(memory, arguments)?
                }
                ("xgameruntime", "XTaskQueueDispatch") => self.task_queue_dispatch(arguments),
                ("xgameruntime", "XTaskQueueCloseHandle") => self.task_queue_close(arguments),
                ("xgameruntime", "XTaskQueueTerminate") => self.task_queue_terminate(arguments),
                ("xgameruntime", "XTaskQueueGetCurrentProcessTaskQueue") => {
                    self.current_task_queue(memory, arguments)?
                }
                ("xgameruntime", "XTaskQueueSetCurrentProcessTaskQueue") => {
                    self.set_current_task_queue(arguments)
                }
                ("xgameruntime", "XTaskQueueIsEmpty") => self.task_queue_is_empty(arguments),
                (_, "RegisterAppStateChangeNotification") => {
                    self.register_app_state_notification(memory, arguments)?
                }
                (_, "UnregisterAppStateChangeNotification") => {
                    self.unregister_app_state_notification(arguments)
                }
                (_, "RegisterAppConstrainedChangeNotification") => {
                    self.register_app_constrained_notification(memory, arguments)?
                }
                (_, "UnregisterAppConstrainedChangeNotification") => {
                    self.unregister_app_constrained_notification(arguments)
                }
                (_, "__p___argv") => (self.crt_argv(memory)?, GdkStatus::Success),
                (_, "__p___argc") => (self.crt_argc(memory)?, GdkStatus::Success),
                (_, "malloc") | (_, "_malloc_base") => self.crt_malloc(memory, arguments)?,
                (_, "calloc") | (_, "_calloc_base") => self.crt_calloc(memory, arguments)?,
                (_, "realloc") | (_, "_realloc_base") => self.crt_realloc(memory, arguments)?,
                (_, "free") | (_, "_free_base") => {
                    let pointer = arguments.first().copied().unwrap_or(0);
                    (0, self.crt_free(memory, pointer)?)
                }
                (_, "WSAStartup") => self.wsa_startup(memory, arguments)?,
                (_, "WSACleanup") => self.wsa_cleanup(),
                (_, "WSAGetLastError") => (u64::from(self.wsa_last_error), GdkStatus::Success),
                (_, "WSASetLastError") => self.wsa_set_last_error(arguments),
                ("xgameruntime", function) if XTHREADING_METHODS.contains(&function) => (
                    0,
                    GdkStatus::NotSupported(
                        "the requested IXThreadingImpl method is not modelled",
                    ),
                ),
                ("xmem", "XMemVirtualAlloc") => self.virtual_alloc(memory, arguments)?,
                ("xmem", "XMemVirtualFree") => self.virtual_free(arguments),
                ("xmem", "XMemAllocatePhysicalPages") => {
                    self.allocate_physical_pages(memory, arguments)?
                }
                ("xmem", "XMemFreePhysicalPages") => self.free_physical_pages(memory, arguments)?,
                // UCRT and the game's allocator reach the Windows virtual-memory API directly.
                // `VirtualAlloc` has four arguments instead of XMem's five; the shared heap
                // implementation already provides committed, zeroed, guest-addressable pages.
                (_, "VirtualAlloc") => self.virtual_alloc(memory, arguments)?,
                (_, "VirtualFree") => self.virtual_free(arguments),
                (_, "RegisterClassExA") => self.register_class_ex(memory, arguments, false)?,
                (_, "RegisterClassExW") => self.register_class_ex(memory, arguments, true)?,
                (_, "CreateWindowExA") => self.create_window_ex(memory, arguments, false)?,
                (_, "CreateWindowExW") => self.create_window_ex(memory, arguments, true)?,
                (_, "ShowWindow") => self.show_window(arguments)?,
                (_, "GetClientRect") => self.get_client_rect(memory, arguments)?,
                (_, "GetWindowTextA") => self.get_window_text(memory, arguments, false)?,
                (_, "GetWindowTextW") => self.get_window_text(memory, arguments, true)?,
                (_, "GetWindowTextLengthA") => self.get_window_text_length(arguments, false),
                (_, "GetWindowTextLengthW") => self.get_window_text_length(arguments, true),
                (_, "GetClassNameA") => self.get_class_name(memory, arguments, false)?,
                (_, "GetClassNameW") => self.get_class_name(memory, arguments, true)?,
                (_, "GetWindowLongPtrA") => self.get_window_long_ptr(arguments),
                (_, "GetWindowLongPtrW") => self.get_window_long_ptr(arguments),
                ("xmem", "XMemAlloc") | ("xmem", "XMemAllocDefault") => {
                    self.default_xmem_alloc(memory, arguments)?
                }
                ("xmem", "XMemFree") | ("xmem", "XMemFreeDefault") => {
                    self.default_xmem_free(arguments)
                }
                ("xmem", "XMemGetStats") => self.get_stats(memory, arguments)?,
                ("d3d12_xs", "D3D12ConfigureVirtualMemoryX") => {
                    self.configure_virtual_memory(memory, arguments)?
                }
                #[cfg(target_os = "macos")]
                ("d3d12_xs", "D3D12XboxCreateDevice") => {
                    let result = self.d3d12_create_device(memory, arguments)?;
                    if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                        eprintln!(
                            "[D3D12] D3D12XboxCreateDevice args={arguments:x?} -> hr=0x{:08x} status={} object=0x{:x}",
                            result.0 as u32,
                            result.1.label(),
                            self.d3d12.object.unwrap_or(0)
                        );
                    }
                    result
                }
                #[cfg(target_os = "macos")]
                ("d3d12_xs", function) if crate::d3d12::is_queue_method(function) => {
                    let result = self.d3d12_queue_call(memory, function, arguments)?;
                    if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                        eprintln!(
                            "[D3D12] {function} args={arguments:x?} -> value=0x{:x} status={}",
                            result.0,
                            result.1.label()
                        );
                    }
                    result
                }
                #[cfg(target_os = "macos")]
                ("d3d12_xs", function) if crate::d3d12::is_fence_method(function) => {
                    let result = self.d3d12_fence_call(memory, function, arguments)?;
                    if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                        eprintln!(
                            "[D3D12] {function} args={arguments:x?} -> value=0x{:x} status={}",
                            result.0,
                            result.1.label()
                        );
                    }
                    result
                }
                #[cfg(target_os = "macos")]
                ("d3d12_xs", function) if crate::d3d12::is_allocator_method(function) => {
                    let result = self.d3d12_allocator_call(memory, function, arguments)?;
                    if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                        eprintln!(
                            "[D3D12] {function} args={arguments:x?} -> value=0x{:x} status={}",
                            result.0,
                            result.1.label()
                        );
                    }
                    result
                }
                #[cfg(target_os = "macos")]
                ("d3d12_xs", function) if crate::d3d12::is_command_list_method(function) => {
                    let result = self.d3d12_command_list_call(memory, function, arguments)?;
                    if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                        eprintln!(
                            "[D3D12] {function} args={arguments:x?} -> value=0x{:x} status={}",
                            result.0,
                            result.1.label()
                        );
                    }
                    result
                }
                #[cfg(target_os = "macos")]
                ("d3d12_xs", function) if crate::d3d12::is_resource_method(function) => {
                    let result = self.d3d12_resource_call(memory, function, arguments)?;
                    if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                        eprintln!(
                            "[D3D12] {function} args={arguments:x?} -> value=0x{:x} status={}",
                            result.0,
                            result.1.label()
                        );
                    }
                    result
                }
                #[cfg(target_os = "macos")]
                ("d3d12_xs", function) if crate::d3d12::is_device_method(function) => {
                    let result = self.d3d12_device_call(memory, function, arguments)?;
                    if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
                        eprintln!(
                            "[D3D12] {function} args={arguments:x?} -> value=0x{:x} status={}",
                            result.0,
                            result.1.label()
                        );
                    }
                    result
                }
                ("d3d12_xs", function) if function.starts_with("D3D12X") => (
                    0,
                    GdkStatus::NotSupported(
                        "the requested D3D12.X export is not implemented; no fake device is \
                     returned",
                    ),
                ),
                ("d3d12_xs", "D3D12SerializeVersionedRootSignature") => (
                    0,
                    GdkStatus::NotSupported(
                        "D3D12 root-signature serialization is not implemented; no fake descriptor \
                     is returned",
                    ),
                ),
                ("d3d12_xs", "D3D12CreateRootSignatureDeserializer") => (
                    0,
                    GdkStatus::NotSupported(
                        "D3D12 root-signature deserialization is not implemented; no fake object \
                     is returned",
                    ),
                ),
                _ => (
                    0,
                    GdkStatus::NotImplemented("export is not in the Elvora GDK table"),
                ),
            }
            }
        };
        if status != GdkStatus::Contended {
            self.push_call(module, function.to_owned(), status);
        }
        Ok(GdkCall { value, status })
    }

    /// `InitializeApiImpl`, `InitializeApiImplEx` and `InitializeApiImplEx2`. The versions are
    /// recorded rather than validated: they describe the title's GDK build, and the surface this
    /// runtime actually provides is decided by `QueryApiImpl`, one class at a time.
    fn initialize_api_impl(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
        ex2: bool,
    ) -> (u64, GdkStatus) {
        let gdk_version = arguments.first().copied().unwrap_or(0);
        let gs_version = arguments.get(1).copied().unwrap_or(0);
        let flags = arguments.get(2).copied().unwrap_or(0);
        let options = arguments.get(3).copied().unwrap_or(0);
        // Ex2's fourth argument is the documented `{ unknown, isInline, gameConfig }` record.
        // The default (non-inline, null config) needs no configuration and is accepted. Inline or
        // file configuration is not implemented and is refused rather than silently ignored.
        let mut parsed_options = None;
        if ex2 && options != 0 {
            let mut bytes = [0_u8; 16];
            if memory.read(options, &mut bytes).is_err() {
                return (E_INVALIDARG, GdkStatus::Success);
            }
            let unknown = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let is_inline = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) != 0;
            let game_config = u64::from_le_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ]);
            if unknown != 1 {
                return (E_INVALIDARG, GdkStatus::Success);
            }
            if is_inline || game_config != 0 {
                return (ERROR_NOT_SUPPORTED, GdkStatus::Success);
            }
            parsed_options = Some(ApiImplOptions {
                unknown,
                is_inline,
                game_config,
            });
        }
        // The first two values are the GDK and GS version records from the public documentation.
        // Their exact packing belongs to the title's build; they are recorded verbatim and never
        // validated, because `QueryApiImpl` decides the surface this layer actually provides.
        self.api_impl_gdk_version = gdk_version;
        self.api_impl_gs_version = gs_version;
        self.api_impl_flags = flags;
        self.api_impl_options = parsed_options;
        self.api_impl_initialized = true;
        self.initialized = true;
        if trace_enabled() {
            eprintln!(
                "[GDKAPI] InitializeApiImpl{} gdk=0x{gdk_version:x} gs=0x{gs_version:x} \
                 flags=0x{flags:x} options=0x{options:x}",
                if ex2 { "Ex2" } else { "" }
            );
        }
        (0, GdkStatus::Success)
    }

    /// The versions and flags the title passed to the most recent initializer. Exposed so the
    /// values are observable evidence, not write-only state.
    pub fn api_impl_versions(&self) -> Option<(u64, u64, u64)> {
        self.api_impl_initialized.then_some((
            self.api_impl_gdk_version,
            self.api_impl_gs_version,
            self.api_impl_flags,
        ))
    }

    /// The parsed options record passed to `InitializeApiImplEx2`, if that form used a non-null
    /// pointer. `None` is the documented default configuration.
    pub fn api_impl_options(&self) -> Option<ApiImplOptions> {
        self.api_impl_options
    }

    /// The last legacy `SetFocusPolicy` value accepted by the live GameInput object. It is
    /// retained for observability; there are no devices for the policy to affect yet.
    pub fn gameinput_focus_policy(&self) -> u64 {
        self.gameinput_focus_policy
    }

    /// Bytes actually allocated in the host staging buffer configured through the verified
    /// DirectStorage factory slot. This is observability only; no queue uses the buffer yet.
    pub fn dstorage_staging_bytes(&self) -> usize {
        self.dstorage_staging.as_ref().map_or(0, Vec::len)
    }

    /// Sets the read-only package root used for the title's `G:` drive. The driver discovers it
    /// from the image's package layout; this layer never invents a root when none is supplied.
    pub fn set_game_root(&mut self, root: PathBuf) {
        self.game_root = Some(root);
    }

    /// Observability for a live GameInput callback token: registration method, device filter,
    /// context, guest callback address and whether delivery has been stopped.
    pub fn gameinput_callback(&self, token: u64) -> Option<(&'static str, u64, u64, u64, bool)> {
        self.gameinput_callbacks.get(&token).map(|callback| {
            (
                callback.method,
                callback.device,
                callback.context,
                callback.function,
                callback.stopped,
            )
        })
    }

    /// The work/completion dispatch modes of a live task queue.
    pub fn task_queue_modes(&self, handle: u64) -> Option<(u32, u32)> {
        self.task_queue(handle)
            .map(|queue| (queue.work_mode, queue.completion_mode))
    }

    /// Whether a live task queue has been terminated.
    pub fn task_queue_terminated(&self, handle: u64) -> Option<bool> {
        self.task_queue(handle).map(|queue| queue.terminated)
    }

    /// Number of live app-state and app-constrained-change registrations.
    pub fn app_state_registration_counts(&self) -> (usize, usize) {
        (
            self.app_state_notifications.len(),
            self.app_constrained_notifications.len(),
        )
    }

    fn task_queue(&self, handle: u64) -> Option<&TaskQueueState> {
        let id = self.task_queue_handles.get(&handle)?;
        self.task_queues.get(id)
    }

    fn task_queue_mut(&mut self, handle: u64) -> Option<&mut TaskQueueState> {
        let id = *self.task_queue_handles.get(&handle)?;
        self.task_queues.get_mut(&id)
    }

    fn uninitialize_api_impl(&mut self) -> (u64, GdkStatus) {
        self.api_impl_initialized = false;
        self.initialized = false;
        self.api_impl_options = None;
        self.threading_object = None;
        self.threading_refs = 0;
        self.time_sensitive_threads.clear();
        self.current_task_queue = 0;
        self.task_queues.clear();
        self.task_queue_handles.clear();
        // The retired object page stays reserved for the life of the runtime; uninitialize is not
        // a hot path, and zeroing threading_object makes every stale guest pointer fail validation.
        (0, GdkStatus::Success)
    }

    /// `XErrorReport(status, message)`: returns the status unchanged and records the message
    /// under `ARCANE_TRACE`. It deliberately does not read the message unless tracing is on.
    fn xerror_report(&self, memory: &dyn Memory, arguments: &[u64]) -> (u64, GdkStatus) {
        let status = arguments.first().copied().unwrap_or(0) as u32;
        if trace_enabled() {
            let message_pointer = arguments.get(1).copied().unwrap_or(0);
            let message = if message_pointer == 0 {
                String::new()
            } else {
                read_ansi_string(memory, message_pointer).unwrap_or_default()
            };
            eprintln!("[GDKAPI] XErrorReport hr=0x{status:08x} message={message}");
        }
        (u64::from(status), GdkStatus::Success)
    }

    /// `QueryApiImpl(classId, interfaceId, out)`. Only classes this layer models are handed out;
    /// an unknown class returns the documented `HRESULT_FROM_WIN32(ERROR_NOT_SUPPORTED)` and a
    /// null object, and an unknown interface on a known class returns `E_NOINTERFACE`.
    fn query_api_impl(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const E_NOINTERFACE: u64 = 0x8000_4002;
        let class_pointer = arguments.first().copied().unwrap_or(0);
        let interface_pointer = arguments.get(1).copied().unwrap_or(0);
        let out_pointer = arguments.get(2).copied().unwrap_or(0);
        if class_pointer == 0 || interface_pointer == 0 || out_pointer == 0 {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let class_id = read_guid(memory, class_pointer)?;
        let interface_id = read_guid(memory, interface_pointer)?;
        if trace_enabled() {
            eprintln!(
                "[GDKAPI] QueryApiImpl class={} interface={}",
                guid_text(&class_id),
                guid_text(&interface_id)
            );
        }
        if !self.api_impl_initialized {
            write_pointer(memory, out_pointer, 0)?;
            return Ok((ERROR_NOT_SUPPORTED, GdkStatus::Success));
        }
        if class_id != XTHREADING_ID {
            write_pointer(memory, out_pointer, 0)?;
            return Ok((ERROR_NOT_SUPPORTED, GdkStatus::Success));
        }
        if interface_id != XTHREADING_ID && interface_id != IID_IUNKNOWN {
            write_pointer(memory, out_pointer, 0)?;
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        let object = self.ensure_threading_object(memory)?;
        self.threading_refs = self.threading_refs.saturating_add(1);
        write_pointer(memory, out_pointer, object)?;
        Ok((0, GdkStatus::Success))
    }

    /// Builds the single `XThreadingImpl` object and its vtable in the guest heap. The vtable
    /// entries are host-call tokens, so a guest indirect call lands in this layer without any
    /// executable guest page being synthesized.
    fn ensure_threading_object(&mut self, memory: &mut dyn Memory) -> Result<u64, GdkError> {
        if let Some(object) = self.threading_object {
            return Ok(object);
        }
        let vtable_bytes = (XTHREADING_METHODS.len() as u64) * 8;
        let (storage, status) = self.virtual_alloc(memory, &[0, 16 + vtable_bytes])?;
        if !status.is_success() {
            return Err(GdkError::InvalidParameter(
                "the GDK heap cannot hold the XThreading object".to_owned(),
            ));
        }
        let vtable = storage + 16;
        for (index, _) in XTHREADING_METHODS.iter().enumerate() {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &object_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        memory
            .write(storage + 8, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 8, 4))?;
        let page = (16 + vtable_bytes).saturating_add(ALLOCATION_GRANULARITY - 1)
            & !(ALLOCATION_GRANULARITY - 1);
        self.internal_allocations.push((storage, page));
        self.threading_object = Some(storage);
        self.threading_refs = 0;
        Ok(storage)
    }

    /// Resolves a guest `G:` path beneath the discovered read-only package root. Drive letters
    /// other than `G:`, parent traversal and any path whose canonical form leaves the root are
    /// refused; no fallback path is invented.
    fn package_path(&self, guest: &str) -> Option<PathBuf> {
        let mut rest = guest.strip_prefix("\\\\?\\").unwrap_or(guest);
        if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
            if !rest[..1].eq_ignore_ascii_case("g") {
                return None;
            }
            rest = &rest[2..];
        }
        if rest.contains(':') {
            return None;
        }
        let root = self.game_root.as_ref()?;
        let canonical_root = root.canonicalize().ok()?;
        let mut relative = PathBuf::new();
        for component in rest.split(['\\', '/']) {
            if component.is_empty() || component == "." {
                continue;
            }
            if component == ".." {
                return None;
            }
            relative.push(component);
        }
        let canonical = canonical_root.join(relative).canonicalize().ok()?;
        canonical.starts_with(&canonical_root).then_some(canonical)
    }

    /// `GetFileAttributesW` for the package's read-only `G:` drive. It reports only attributes
    /// that the real filesystem has: directory or normal file. Missing or out-of-root paths get
    /// `INVALID_FILE_ATTRIBUTES`, never a fabricated package entry.
    fn get_file_attributes(
        &self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<GdkCall, GdkError> {
        const INVALID_FILE_ATTRIBUTES: u64 = 0xffff_ffff;
        const FILE_ATTRIBUTE_DIRECTORY: u64 = 0x10;
        const FILE_ATTRIBUTE_NORMAL: u64 = 0x80;
        let pointer = arguments.first().copied().unwrap_or(0);
        if pointer == 0 {
            crate::windows::set_last_error(87);
            return Ok(GdkCall {
                value: INVALID_FILE_ATTRIBUTES,
                status: GdkStatus::Success,
            });
        }
        let guest_path = crate::windows::read_guest_wide_string(memory, pointer, 32_768)?;
        let Some(host_path) = self.package_path(&guest_path) else {
            if trace_enabled() {
                eprintln!("[WINFILE] {guest_path:?} -> outside the package root or unavailable");
            }
            crate::windows::set_last_error(2);
            return Ok(GdkCall {
                value: INVALID_FILE_ATTRIBUTES,
                status: GdkStatus::Success,
            });
        };
        let value = match std::fs::metadata(&host_path) {
            Ok(metadata) if metadata.is_dir() => FILE_ATTRIBUTE_DIRECTORY,
            Ok(metadata) if metadata.is_file() => FILE_ATTRIBUTE_NORMAL,
            _ => {
                crate::windows::set_last_error(2);
                INVALID_FILE_ATTRIBUTES
            }
        };
        if value != INVALID_FILE_ATTRIBUTES {
            crate::windows::set_last_error(0);
        }
        if trace_enabled() {
            eprintln!(
                "[WINFILE] {guest_path:?} -> {} attributes=0x{value:x}",
                host_path.display()
            );
        }
        Ok(GdkCall {
            value,
            status: GdkStatus::Success,
        })
    }

    /// Dispatches the read-only Win32 file calls used by the title's asset path. A handle is an
    /// opaque token into `host_files`; no host descriptor is exposed to guest code.
    fn file_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<Option<GdkCall>, GdkError> {
        let result = match function {
            "GetFileAttributesW" => Some(self.get_file_attributes(memory, arguments)?),
            "CreateFileW" => {
                let (value, status) = self.create_file_w(memory, arguments)?;
                Some(GdkCall { value, status })
            }
            "ReadFile" => {
                let (value, status) = self.read_file(memory, arguments)?;
                Some(GdkCall { value, status })
            }
            "GetFileSizeEx" => {
                let (value, status) = self.get_file_size_ex(memory, arguments)?;
                Some(GdkCall { value, status })
            }
            "GetFileSize" => {
                let (value, status) = self.get_file_size(memory, arguments)?;
                Some(GdkCall { value, status })
            }
            "GetFileTime" => {
                let (value, status) = self.get_file_time(memory, arguments)?;
                Some(GdkCall { value, status })
            }
            "SetFilePointerEx" => {
                let (value, status) = self.set_file_pointer_ex(memory, arguments)?;
                Some(GdkCall { value, status })
            }
            _ => None,
        };
        Ok(result)
    }

    fn create_file_w(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const INVALID_HANDLE_VALUE: u64 = 0xffff_ffff_ffff_ffff;
        let path_pointer = arguments.first().copied().unwrap_or(0);
        let access = arguments.get(1).copied().unwrap_or(0) as u32;
        let disposition = arguments.get(4).copied().unwrap_or(u32::MAX as u64) as u32;
        let flags = arguments.get(5).copied().unwrap_or(0) as u32;
        if path_pointer == 0 {
            crate::windows::set_last_error(87);
            return Ok((INVALID_HANDLE_VALUE, GdkStatus::Success));
        }
        // This provider is read-only. Refuse write/append access and every creation mode instead
        // of opening a file with broader semantics than the guest asked for.
        if access & 0x4000_0000 != 0 || access & 0x0000_0006 != 0 {
            crate::windows::set_last_error(5);
            return Ok((INVALID_HANDLE_VALUE, GdkStatus::Success));
        }
        if disposition != 3 {
            crate::windows::set_last_error(87);
            return Ok((INVALID_HANDLE_VALUE, GdkStatus::Success));
        }
        // This provider has no asynchronous completion machinery. Opening an overlapped handle
        // would require real async ReadFile semantics, so refuse it rather than completing requests
        // synchronously and pretending they were asynchronous.
        if flags & FILE_FLAG_OVERLAPPED != 0 {
            crate::windows::set_last_error(87);
            return Ok((INVALID_HANDLE_VALUE, GdkStatus::Success));
        }
        let guest_path = crate::windows::read_guest_wide_string(memory, path_pointer, 32_768)?;
        let Some(host_path) = self.package_path(&guest_path) else {
            crate::windows::set_last_error(2);
            return Ok((INVALID_HANDLE_VALUE, GdkStatus::Success));
        };
        let file = match std::fs::File::open(&host_path) {
            Ok(file) => file,
            Err(error) => {
                let code = match error.kind() {
                    std::io::ErrorKind::NotFound => 2,
                    std::io::ErrorKind::PermissionDenied => 5,
                    _ => 2,
                };
                crate::windows::set_last_error(code);
                return Ok((INVALID_HANDLE_VALUE, GdkStatus::Success));
            }
        };
        if !file
            .metadata()
            .map(|metadata| metadata.is_file())
            .unwrap_or(false)
        {
            crate::windows::set_last_error(5);
            return Ok((INVALID_HANDLE_VALUE, GdkStatus::Success));
        }
        let handle = self.next_host_file_handle;
        self.next_host_file_handle = self.next_host_file_handle.saturating_add(0x10);
        if self.next_host_file_handle == 0 || self.next_host_file_handle == INVALID_HANDLE_VALUE {
            crate::windows::set_last_error(8);
            return Ok((INVALID_HANDLE_VALUE, GdkStatus::Success));
        }
        self.host_files.insert(
            handle,
            HostFile {
                file,
                offset: 0,
                explicit_offsets: flags & FILE_FLAG_NO_BUFFERING != 0,
            },
        );
        crate::windows::set_last_error(0);
        Ok((handle, GdkStatus::Success))
    }

    fn read_file(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let buffer = arguments.get(1).copied().unwrap_or(0);
        let length = arguments.get(2).copied().unwrap_or(0) as u32;
        let read_pointer = arguments.get(3).copied().unwrap_or(0);
        let overlapped = arguments.get(4).copied().unwrap_or(0);
        if read_pointer == 0 || (buffer == 0 && length != 0) {
            crate::windows::set_last_error(87);
            return Ok((0, GdkStatus::Success));
        }
        if u64::from(length) > 256 * 1024 * 1024 {
            crate::windows::set_last_error(87);
            return Ok((0, GdkStatus::Success));
        }
        let Some(host) = self.host_files.get_mut(&handle) else {
            crate::windows::set_last_error(6);
            return Ok((0, GdkStatus::Success));
        };
        // Win32 uses `OVERLAPPED.Offset` only on an explicit-offset handle, and leaves the file
        // position unchanged for that read. The title's pack cache supplies a real local
        // `OVERLAPPED` on the handles it opens with no-buffering; those handles carry the archive
        // block offset there while the host position has already advanced. Ordinary synchronous
        // handles keep the file-position path. Garbage or unreadable pointers are ignored instead
        // of faulting or fabricating an offset.
        let explicit_offset = if host.explicit_offsets && overlapped != 0 {
            let mut raw = [0_u8; 8];
            memory
                .read(overlapped + 0x10, &mut raw)
                .ok()
                .map(|()| u64::from_le_bytes(raw))
        } else {
            None
        };
        let read_offset = explicit_offset.unwrap_or(host.offset);
        if trace_enabled() {
            eprintln!(
                "[WINFILE] ReadFile offset=0x{read_offset:x} length=0x{length:x} overlapped={overlapped:x}"
            );
        }
        if host.file.seek(SeekFrom::Start(read_offset)).is_err() {
            crate::windows::set_last_error(29);
            return Ok((0, GdkStatus::Success));
        }
        let mut bytes = vec![0_u8; length as usize];
        let read = match host.file.read(&mut bytes) {
            Ok(read) => read,
            Err(_) => {
                crate::windows::set_last_error(29);
                return Ok((0, GdkStatus::Success));
            }
        };
        if explicit_offset.is_none() {
            host.offset = host.offset.saturating_add(read as u64);
        }
        if read != 0 {
            memory
                .write(buffer, &bytes[..read])
                .map_err(|_| GdkError::GuestMemory(buffer, read))?;
        }
        memory
            .write(read_pointer, &(read as u32).to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(read_pointer, 4))?;
        crate::windows::set_last_error(0);
        Ok((1, GdkStatus::Success))
    }

    fn get_file_size_ex(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let out = arguments.get(1).copied().unwrap_or(0);
        if out == 0 {
            crate::windows::set_last_error(87);
            return Ok((0, GdkStatus::Success));
        }
        let Some(host) = self.host_files.get(&handle) else {
            crate::windows::set_last_error(6);
            return Ok((0, GdkStatus::Success));
        };
        let size = match host.file.metadata() {
            Ok(metadata) => metadata.len(),
            Err(_) => {
                crate::windows::set_last_error(29);
                return Ok((0, GdkStatus::Success));
            }
        };
        memory
            .write(out, &size.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(out, 8))?;
        crate::windows::set_last_error(0);
        Ok((1, GdkStatus::Success))
    }

    fn get_file_size(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let high_pointer = arguments.get(1).copied().unwrap_or(0);
        let Some(host) = self.host_files.get(&handle) else {
            crate::windows::set_last_error(6);
            return Ok((0xffff_ffff, GdkStatus::Success));
        };
        let size = match host.file.metadata() {
            Ok(metadata) => metadata.len(),
            Err(_) => {
                crate::windows::set_last_error(29);
                return Ok((0xffff_ffff, GdkStatus::Success));
            }
        };
        if high_pointer != 0 {
            // GetFileSize takes an LPDWORD high half, not a 64-bit pointer.
            memory
                .write(high_pointer, &((size >> 32) as u32).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(high_pointer, 4))?;
        }
        crate::windows::set_last_error(0);
        Ok((size & 0xffff_ffff, GdkStatus::Success))
    }

    fn get_file_time(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let creation_pointer = arguments.get(1).copied().unwrap_or(0);
        let access_pointer = arguments.get(2).copied().unwrap_or(0);
        let write_pointer = arguments.get(3).copied().unwrap_or(0);
        let Some(host) = self.host_files.get(&handle) else {
            crate::windows::set_last_error(6);
            return Ok((0, GdkStatus::Success));
        };
        let metadata = match host.file.metadata() {
            Ok(metadata) => metadata,
            Err(_) => {
                crate::windows::set_last_error(29);
                return Ok((0, GdkStatus::Success));
            }
        };
        let filetime = |time: Option<std::time::SystemTime>| -> u64 {
            let Some(time) = time else {
                return 0;
            };
            let Ok(duration) = time.duration_since(std::time::UNIX_EPOCH) else {
                return 0;
            };
            duration
                .as_secs()
                .saturating_add(11_644_473_600)
                .saturating_mul(10_000_000)
                .saturating_add(u64::from(duration.subsec_nanos() / 100))
        };
        let modified = filetime(metadata.modified().ok());
        let values = [
            filetime(metadata.created().ok()),
            filetime(metadata.accessed().ok()),
            modified,
        ];
        for (pointer, value) in [creation_pointer, access_pointer, write_pointer]
            .into_iter()
            .zip(values)
        {
            if pointer != 0 {
                memory
                    .write(pointer, &value.to_le_bytes())
                    .map_err(|_| GdkError::GuestMemory(pointer, 8))?;
            }
        }
        crate::windows::set_last_error(0);
        Ok((1, GdkStatus::Success))
    }

    fn set_file_pointer_ex(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let distance = arguments.get(1).copied().unwrap_or(0) as i64;
        let new_pointer = arguments.get(2).copied().unwrap_or(0);
        let method = arguments.get(3).copied().unwrap_or(u32::MAX as u64) as u32;
        let Some(host) = self.host_files.get_mut(&handle) else {
            crate::windows::set_last_error(6);
            return Ok((0, GdkStatus::Success));
        };
        let base = match method {
            0 => 0_u128,
            1 => u128::from(host.offset),
            2 => match host.file.metadata() {
                Ok(metadata) => u128::from(metadata.len()),
                Err(_) => {
                    crate::windows::set_last_error(29);
                    return Ok((0, GdkStatus::Success));
                }
            },
            _ => {
                crate::windows::set_last_error(87);
                return Ok((0, GdkStatus::Success));
            }
        };
        let new = base as i128 + i128::from(distance);
        if new < 0 || new > i128::from(u64::MAX) {
            crate::windows::set_last_error(87);
            return Ok((0, GdkStatus::Success));
        }
        let new = new as u64;
        host.offset = new;
        if new_pointer != 0 {
            memory
                .write(new_pointer, &new.to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(new_pointer, 8))?;
        }
        crate::windows::set_last_error(0);
        Ok((1, GdkStatus::Success))
    }

    /// Closes a handle opened by this provider. Returns false when the value is not a file
    /// handle, letting the existing thread-handle table answer its own handles.
    pub fn close_host_file(&mut self, handle: u64) -> bool {
        self.host_files.remove(&handle).is_some()
    }

    /// Minimal `XCRDAPI.dll` DirectStorage surface. The title's factory IID, its staging-buffer
    /// slot and its `OpenFile` slot were recovered from the executable itself. The file object
    /// wraps a real read-only host file; unverified methods return `E_NOTIMPL` and are not named
    /// as implemented methods.
    /// Creates the guest-visible `ID3D12Device11` over the Metal backend already owned by this
    /// process. The call validates every guest pointer before allocating, writes a null result on
    /// every failure, and never substitutes a device when Metal is absent.
    #[cfg(target_os = "macos")]
    fn d3d12_create_device(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let adapter = arguments.first().copied().unwrap_or(0);
        let parameters = arguments.get(1).copied().unwrap_or(0);
        let iid = arguments.get(2).copied().unwrap_or(0);
        let out = arguments.get(3).copied().unwrap_or(0);
        self.d3d12.create_calls = self.d3d12.create_calls.saturating_add(1);

        let fail = |state: &mut crate::d3d12::State, hresult: u64| {
            state.last_create_hresult = Some(hresult as u32);
            state.note("D3D12XboxCreateDevice", hresult as u32);
            (hresult, GdkStatus::Success)
        };
        if out == 0 {
            return Ok(fail(&mut self.d3d12, E_POINTER));
        }
        // Publish the null result before validating anything else. A rejected create call must
        // never leave the title holding an old or fabricated device pointer.
        if write_pointer(memory, out, 0).is_err() {
            return Ok(fail(&mut self.d3d12, E_POINTER));
        }
        if adapter != 0 {
            return Ok(fail(&mut self.d3d12, E_INVALIDARG));
        }
        if parameters == 0 {
            return Ok(fail(&mut self.d3d12, E_INVALIDARG));
        }
        if iid == 0 {
            return Ok(fail(&mut self.d3d12, E_POINTER));
        }
        let mut raw_parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        if memory.read(parameters, &mut raw_parameters).is_err() {
            return Ok(fail(&mut self.d3d12, E_INVALIDARG));
        }
        let parameters = crate::d3d12::CreateParameters::parse(&raw_parameters);
        if parameters.version != crate::d3d12::SDK_VERSION {
            return Ok(fail(&mut self.d3d12, E_INVALIDARG));
        }
        let Ok(interface_id) = read_guid(memory, iid) else {
            return Ok(fail(&mut self.d3d12, E_POINTER));
        };
        if interface_id != crate::d3d12::ID3D12_DEVICE11
            && interface_id != crate::d3d12::ID3D12_DEVICE
        {
            return Ok(fail(&mut self.d3d12, E_NOINTERFACE));
        }
        if self.d3d12.metal.is_none() {
            self.d3d12.restore_metal();
        }
        if self.d3d12.metal.is_none() {
            return Ok(fail(&mut self.d3d12, DXGI_ERROR_UNSUPPORTED));
        }

        if let Some(object) = self.d3d12.object {
            write_pointer(memory, out, object)?;
            if self.d3d12.refs == 0 {
                self.d3d12.adopt(object);
            } else {
                self.d3d12.add_ref();
            }
            self.d3d12.last_create_hresult = Some(0);
            self.d3d12.note("D3D12XboxCreateDevice", 0);
            return Ok((0, GdkStatus::Success));
        }

        let vtable_bytes = (crate::d3d12::DEVICE_SLOT_COUNT as u64) * 8;
        let (storage, status) = self.virtual_alloc(memory, &[0, 16 + vtable_bytes])?;
        if !status.is_success() {
            return Ok(fail(&mut self.d3d12, E_OUTOFMEMORY));
        }
        let vtable = storage + 16;
        for index in 0..crate::d3d12::DEVICE_SLOT_COUNT {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &d3d12_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        memory
            .write(storage + 8, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 8, 4))?;
        memory
            .write(storage + 12, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 12, 4))?;
        let page = (16 + vtable_bytes).saturating_add(ALLOCATION_GRANULARITY - 1)
            & !(ALLOCATION_GRANULARITY - 1);
        self.internal_allocations.push((storage, page));
        write_pointer(memory, out, storage)?;
        self.d3d12.adopt(storage);
        self.d3d12.last_create_hresult = Some(0);
        self.d3d12.note("D3D12XboxCreateDevice", 0);
        Ok((0, GdkStatus::Success))
    }

    /// Creates a guest-visible `ID3D12CommandQueue` over one real `MTLCommandQueue` from the
    /// device's existing Metal backend. The visible descriptor and IID are validated first; a
    /// rejected request clears the output and never leaves a fabricated queue.
    #[cfg(target_os = "macos")]
    fn d3d12_create_command_queue(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        self.d3d12_create_command_queue_inner(memory, arguments, false, "D3D12CreateCommandQueue")
    }

    /// The console's slot-48 queue creation. Its descriptor is 32 bytes; the first 16 are the
    /// desktop fields and the remaining four words are console metadata. The queue is still a
    /// real `MTLCommandQueue`; only the guest descriptor/type mapping differs.
    #[cfg(target_os = "macos")]
    fn d3d12_create_command_queue_x(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        self.d3d12_create_command_queue_inner(memory, arguments, true, "D3D12CreateCommandQueueX")
    }

    #[cfg(target_os = "macos")]
    fn d3d12_create_command_queue_inner(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
        console: bool,
        method: &str,
    ) -> Result<(u64, GdkStatus), GdkError> {
        use crate::d3d12::{QueueDesc, QueueRecord};
        let desc_pointer = arguments.get(1).copied().unwrap_or(0);
        let iid = arguments.get(2).copied().unwrap_or(0);
        let out = arguments.get(3).copied().unwrap_or(0);
        if out == 0 {
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if write_pointer(memory, out, 0).is_err() {
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if desc_pointer == 0 || iid == 0 {
            let result = if desc_pointer == 0 {
                E_INVALIDARG
            } else {
                E_POINTER
            };
            self.d3d12.note(method, result as u32);
            return Ok((result, GdkStatus::Success));
        }
        let mut raw_desc = [0_u8; 32];
        let desc_bytes = if console {
            32
        } else {
            crate::d3d12::QUEUE_DESC_BYTES
        };
        if memory
            .read(desc_pointer, &mut raw_desc[..desc_bytes])
            .is_err()
        {
            self.d3d12.note(method, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let desc = if console {
            QueueDesc::parse_console(&raw_desc)
        } else {
            let mut base = [0_u8; crate::d3d12::QUEUE_DESC_BYTES];
            base.copy_from_slice(&raw_desc[..crate::d3d12::QUEUE_DESC_BYTES]);
            QueueDesc::parse(&base)
        };
        if let Err(message) = desc.validate() {
            self.d3d12.last_queue_error = Some(message.to_owned());
            self.d3d12.note(method, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let Ok(interface_id) = read_guid(memory, iid) else {
            self.d3d12.note(method, E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        };
        if interface_id != crate::d3d12::ID3D12_COMMAND_QUEUE
            && interface_id != crate::d3d12::IID_IUNKNOWN
        {
            self.d3d12.note(method, E_NOINTERFACE as u32);
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        if std::env::var_os("ARCANE_TRACE_D3D12").is_some()
            || std::env::var_os("ELVORA_ARCANE_QUEUE_TRACE").is_some()
        {
            eprintln!(
                "[D3D12] {method} desc={raw_desc:x?} type={} priority={} flags=0x{:x} node={} iid={interface_id:x?}",
                desc.type_name(),
                desc.priority,
                desc.flags,
                desc.node_mask
            );
        }
        if self.d3d12.metal.is_none() {
            self.d3d12.restore_metal();
        }
        let Some(metal) = self.d3d12.metal.clone() else {
            self.d3d12.note(method, DXGI_ERROR_UNSUPPORTED as u32);
            return Ok((DXGI_ERROR_UNSUPPORTED, GdkStatus::Success));
        };
        let native = match metal.create_command_queue() {
            Ok(queue) => queue,
            Err(error) => {
                self.d3d12.last_queue_error = Some(error.to_string());
                self.d3d12.note(method, DXGI_ERROR_UNSUPPORTED as u32);
                return Ok((DXGI_ERROR_UNSUPPORTED, GdkStatus::Success));
            }
        };
        let vtable_bytes = (crate::d3d12::QUEUE_SLOT_COUNT as u64) * 8;
        let (storage, reused) = if let Some(storage) = self.d3d12.free_queue_objects.pop() {
            (storage, true)
        } else {
            let (storage, status) = self.virtual_alloc(memory, &[0, 16 + vtable_bytes])?;
            if !status.is_success() {
                self.d3d12.note(method, E_OUTOFMEMORY as u32);
                return Ok((E_OUTOFMEMORY, GdkStatus::Success));
            }
            (storage, false)
        };
        let vtable = storage + 16;
        for index in 0..crate::d3d12::QUEUE_SLOT_COUNT {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &d3d12_queue_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        memory
            .write(storage + 8, &1_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 8, 4))?;
        memory
            .write(storage + 12, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 12, 4))?;
        if write_pointer(memory, out, storage).is_err() {
            self.d3d12.note(method, E_POINTER as u32);
            self.d3d12.last_queue_error = Some("queue output pointer is not writable".to_owned());
            if reused {
                self.d3d12.free_queue_objects.push(storage);
            } else {
                let _ = self.virtual_free(&[storage, 0, 0]);
            }
            return Ok((E_POINTER, GdkStatus::Success));
        }
        self.d3d12.add_queue(
            storage,
            QueueRecord {
                refs: 1,
                desc,
                native: Arc::new(native),
                submissions: 0,
                last_submission: None,
                suspended: false,
                last_frame_token: None,
                last_submit_flags: None,
            },
        );
        self.d3d12.add_ref();
        self.d3d12.last_queue_error = None;
        self.d3d12.note(method, 0);
        Ok((0, GdkStatus::Success))
    }

    /// Creates a genuine guest-visible `ID3D12Fence` backed by one `MTLSharedEvent`. Creation
    /// validates flags and interface before allocating guest storage and never publishes a
    /// pointer if the native event could not be created.
    #[cfg(target_os = "macos")]
    fn d3d12_create_fence(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let initial = arguments.get(1).copied().unwrap_or(0);
        let flags = arguments.get(2).copied().unwrap_or(0) as u32;
        let iid = arguments.get(3).copied().unwrap_or(0);
        let out = arguments.get(4).copied().unwrap_or(0);
        if out == 0 {
            self.d3d12.note("D3D12CreateFence", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if write_pointer(memory, out, 0).is_err() {
            self.d3d12.note("D3D12CreateFence", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if iid == 0 {
            self.d3d12.note("D3D12CreateFence", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if flags & !crate::d3d12::FENCE_FLAG_SHARED != 0 {
            self.d3d12.note("D3D12CreateFence", E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let Ok(interface_id) = read_guid(memory, iid) else {
            self.d3d12.note("D3D12CreateFence", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        };
        if interface_id != crate::d3d12::ID3D12_FENCE && interface_id != crate::d3d12::IID_IUNKNOWN
        {
            self.d3d12.note("D3D12CreateFence", E_NOINTERFACE as u32);
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        if self.d3d12.metal.is_none() {
            self.d3d12.restore_metal();
        }
        let Some(metal) = self.d3d12.metal.clone() else {
            self.d3d12
                .note("D3D12CreateFence", DXGI_ERROR_UNSUPPORTED as u32);
            return Ok((DXGI_ERROR_UNSUPPORTED, GdkStatus::Success));
        };
        if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
            eprintln!("[D3D12] D3D12CreateFence initial={initial} flags=0x{flags:x} iid={interface_id:x?}");
        }
        let native = match metal.create_fence(initial, flags & crate::d3d12::FENCE_FLAG_SHARED != 0)
        {
            Ok(fence) => fence,
            Err(error) => {
                self.d3d12.note_fence_error(error.to_string());
                self.d3d12
                    .note("D3D12CreateFence", DXGI_ERROR_UNSUPPORTED as u32);
                return Ok((DXGI_ERROR_UNSUPPORTED, GdkStatus::Success));
            }
        };
        let vtable_bytes = (crate::d3d12::FENCE_SLOT_COUNT as u64) * 8;
        let (storage, _reused) = if let Some(storage) = self.d3d12.free_fence_objects.pop() {
            (storage, true)
        } else {
            let (storage, status) = self.virtual_alloc(memory, &[0, 16 + vtable_bytes])?;
            if !status.is_success() {
                self.d3d12.note("D3D12CreateFence", E_OUTOFMEMORY as u32);
                return Ok((E_OUTOFMEMORY, GdkStatus::Success));
            }
            (storage, false)
        };
        let vtable = storage + 16;
        for index in 0..crate::d3d12::FENCE_SLOT_COUNT {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &d3d12_fence_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        memory
            .write(storage + 8, &1_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 8, 4))?;
        memory
            .write(storage + 12, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 12, 4))?;
        if write_pointer(memory, out, storage).is_err() {
            self.d3d12.note("D3D12CreateFence", E_POINTER as u32);
            self.d3d12.free_fence_objects.push(storage);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        self.d3d12.add_fence(
            storage,
            FenceRecord {
                refs: 1,
                flags,
                native,
            },
        );
        self.d3d12.add_ref();
        self.d3d12.last_fence_error = None;
        self.d3d12.note("D3D12CreateFence", 0);
        Ok((0, GdkStatus::Success))
    }

    /// Creates one guest-visible `ID3D12CommandAllocator`. The object is allocated in the guest
    /// heap with a real token vtable, but it owns no Metal allocation until a command list records
    /// supported work. Invalid type/IID/view requests are rejected before an object is published.
    #[cfg(target_os = "macos")]
    fn d3d12_create_command_allocator(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let raw_list_type = arguments.get(1).copied().unwrap_or(0) as u32;
        let list_type = crate::d3d12::normalize_command_list_type(raw_list_type);
        let iid = arguments.get(2).copied().unwrap_or(0);
        let out = arguments.get(3).copied().unwrap_or(0);
        if out == 0 {
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if write_pointer(memory, out, 0).is_err() {
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if matches!(list_type, 4..=6) {
            self.d3d12.note_allocator_error(format!(
                "D3D12 command-list type {list_type} (raw {raw_list_type}) is valid but video command allocators are not implemented"
            ));
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_NOTIMPL as u32);
            return Ok((E_NOTIMPL, GdkStatus::Success));
        }
        if !matches!(list_type, 0..=3) {
            self.d3d12.note_allocator_error(format!(
                "D3D12CreateCommandAllocator received unpublished command-list type {list_type}"
            ));
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if iid == 0 {
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        let Ok(interface_id) = read_guid(memory, iid) else {
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        };
        if interface_id != crate::d3d12::ID3D12_COMMAND_ALLOCATOR
            && interface_id != crate::d3d12::IID_IUNKNOWN
        {
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_NOINTERFACE as u32);
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        if self.d3d12.metal.is_none() {
            self.d3d12.restore_metal();
        }
        if self.d3d12.metal.is_none() {
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_FAIL as u32);
            return Ok((E_FAIL, GdkStatus::Success));
        }
        let vtable_bytes = (crate::d3d12::ALLOCATOR_SLOT_COUNT as u64) * 8;
        let (storage, _reused) = if let Some(storage) = self.d3d12.free_allocator_objects.pop() {
            (storage, true)
        } else {
            let (storage, status) = self.virtual_alloc(memory, &[0, 16 + vtable_bytes])?;
            if !status.is_success() {
                self.d3d12
                    .note("D3D12CreateCommandAllocator", E_OUTOFMEMORY as u32);
                return Ok((E_OUTOFMEMORY, GdkStatus::Success));
            }
            (storage, false)
        };
        let vtable = storage + 16;
        for index in 0..crate::d3d12::ALLOCATOR_SLOT_COUNT {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &d3d12_allocator_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        memory
            .write(storage + 8, &1_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 8, 4))?;
        memory
            .write(storage + 12, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 12, 4))?;
        if write_pointer(memory, out, storage).is_err() {
            self.d3d12.free_allocator_objects.push(storage);
            self.d3d12
                .note("D3D12CreateCommandAllocator", E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        self.d3d12.add_allocator(
            storage,
            crate::d3d12::AllocatorRecord {
                external_refs: 1,
                list_refs: 0,
                list_type,
                open_lists: 0,
                generation: 0,
            },
        );
        self.d3d12.add_ref();
        self.d3d12.note("D3D12CreateCommandAllocator", 0);
        Ok((0, GdkStatus::Success))
    }

    /// Allocates one guest command-list object from the reusable free pool or a 64 KiB command-list
    /// arena. The arena keeps a large title pool from consuming one guest page per 1 KiB object.
    #[cfg(target_os = "macos")]
    fn allocate_command_list_storage(
        &mut self,
        memory: &mut dyn Memory,
    ) -> Result<Option<u64>, GdkError> {
        const ARENA_BYTES: u64 = 64 * 1024;
        const OBJECT_BYTES: u64 =
            (16 + (crate::d3d12::COMMAND_LIST_SLOT_COUNT as u64) * 8 + 15) & !15;
        if let Some(storage) = self.d3d12.free_command_list_objects.pop() {
            return Ok(Some(storage));
        }
        if self.d3d12.command_list_arena_next == 0
            || self.d3d12.command_list_arena_next + OBJECT_BYTES > self.d3d12.command_list_arena_end
        {
            let (base, status) = self.virtual_alloc(memory, &[0, ARENA_BYTES])?;
            if !status.is_success() {
                return Ok(None);
            }
            self.d3d12.command_list_arena_next = base;
            self.d3d12.command_list_arena_end = base + ARENA_BYTES;
        }
        let storage = self.d3d12.command_list_arena_next;
        self.d3d12.command_list_arena_next += OBJECT_BYTES;
        Ok(Some(storage))
    }

    /// Creates the console command list at the observed device slot 73. The 16-byte descriptor's
    /// type and node mask are validated, the initial PSO must be null because no PSO path exists
    /// yet, and the allocator must be live and of the same type. The returned object has the real
    /// 133-slot console vtable observed at the title's call site.
    #[cfg(target_os = "macos")]
    fn d3d12_create_command_list_x(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        use crate::d3d12::{CommandListRecord, ConsoleCommandListDesc};
        let desc_pointer = arguments.get(1).copied().unwrap_or(0);
        let allocator = arguments.get(2).copied().unwrap_or(0);
        let initial_state = arguments.get(3).copied().unwrap_or(0);
        let iid = arguments.get(4).copied().unwrap_or(0);
        let out = arguments.get(5).copied().unwrap_or(0);
        let method = "D3D12CreateCommandListX";
        if out == 0 {
            self.d3d12.note(method, E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if write_pointer(memory, out, 0).is_err() {
            self.d3d12.note(method, E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if desc_pointer == 0 {
            self.d3d12.note(method, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let mut raw_desc = [0_u8; crate::d3d12::CONSOLE_COMMAND_LIST_DESC_BYTES];
        if memory.read(desc_pointer, &mut raw_desc).is_err() {
            self.d3d12.note(method, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let desc = ConsoleCommandListDesc::parse(&raw_desc);
        if let Err(message) = desc.validate() {
            self.d3d12.note_command_list_error(message.to_owned());
            self.d3d12.note(method, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if desc.is_video() {
            self.d3d12.note_command_list_error(format!(
                "{} command lists are valid but video command recording is not implemented",
                desc.type_name()
            ));
            self.d3d12.note(method, E_NOTIMPL as u32);
            return Ok((E_NOTIMPL, GdkStatus::Success));
        }
        if std::env::var_os("ARCANE_TRACE_D3D12").is_some() {
            eprintln!(
                "[D3D12] {method} desc={raw_desc:x?} type={} node={}",
                desc.type_name(),
                desc.node_mask
            );
        }
        let Some(allocator_record) = self.d3d12.allocator(allocator) else {
            self.d3d12.note(method, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        };
        if allocator_record.list_type != desc.list_type {
            self.d3d12.note_command_list_error(format!(
                "allocator type {} does not match command-list type {}",
                allocator_record.list_type, desc.list_type
            ));
            self.d3d12.note(method, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if allocator_record.open_lists != 0 {
            self.d3d12.note_command_list_error(format!(
                "allocator already has {} recording command list(s); D3D12 allows one",
                allocator_record.open_lists
            ));
            self.d3d12.note(method, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if initial_state != 0 {
            self.d3d12.note_command_list_error(
                "a non-null initial pipeline state is not implemented; no PSO is fabricated"
                    .to_owned(),
            );
            self.d3d12.note(method, E_NOTIMPL as u32);
            return Ok((E_NOTIMPL, GdkStatus::Success));
        }
        if iid == 0 {
            self.d3d12.note(method, E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        let Ok(interface_id) = read_guid(memory, iid) else {
            self.d3d12.note(method, E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        };
        let wants_dma = interface_id == crate::d3d12::ID3D12_DMA_COMMAND_LIST;
        if wants_dma && !desc.is_copy() {
            self.d3d12.note_command_list_error(format!(
                "DMA command-list IID requires a COPY list, but the descriptor type is {}",
                desc.type_name()
            ));
            self.d3d12.note(method, E_NOINTERFACE as u32);
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        if interface_id != crate::d3d12::ID3D12_COMMAND_LIST_X
            && interface_id != crate::d3d12::ID3D12_GRAPHICS_COMMAND_LIST
            && interface_id != crate::d3d12::ID3D12_DMA_COMMAND_LIST
            && interface_id != crate::d3d12::IID_IUNKNOWN
        {
            self.d3d12.note(method, E_NOINTERFACE as u32);
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        let Some(storage) = self.allocate_command_list_storage(memory)? else {
            self.d3d12.note(method, E_OUTOFMEMORY as u32);
            return Ok((E_OUTOFMEMORY, GdkStatus::Success));
        };
        let vtable = storage + 16;
        for index in 0..crate::d3d12::COMMAND_LIST_SLOT_COUNT {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &d3d12_command_list_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        memory
            .write(storage + 8, &1_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 8, 4))?;
        memory
            .write(storage + 12, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 12, 4))?;
        if write_pointer(memory, out, storage).is_err() {
            self.d3d12.free_command_list_objects.push(storage);
            self.d3d12.note(method, E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        // The list holds one allocator reference for its lifetime. The allocator's open-list
        // count is the D3D12 Reset guard, and its generation is pinned into the new recording.
        let allocator_generation = {
            let record = self
                .d3d12
                .allocator_mut(allocator)
                .expect("checked live allocator");
            record.list_refs = record.list_refs.saturating_add(1);
            record.open_lists = record.open_lists.saturating_add(1);
            record.generation
        };
        self.d3d12.add_command_list(
            storage,
            CommandListRecord {
                refs: 1,
                allocator,
                list_type: desc.list_type,
                allocator_generation,
                closed: false,
                commands: Vec::new(),
                operations: Vec::new(),
                dropped_commands: 0,
            },
        );
        self.d3d12.add_ref();
        self.d3d12.note(method, 0);
        Ok((0, GdkStatus::Success))
    }

    /// Creates one guest-visible committed resource backed by a real Metal allocation. The
    /// descriptor is validated before any Metal object is created; the output pointer is cleared
    /// first so a rejected request cannot leave an old resource handle behind.
    #[cfg(target_os = "macos")]
    fn d3d12_create_committed_resource(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        use crate::d3d12::{NativeResource, ResourceKind, ResourceRecord};
        let out = arguments.get(7).copied().unwrap_or(0);
        if out == 0 {
            return Ok(self.d3d12_resource_failure("null resource output pointer", E_POINTER));
        }
        if write_pointer(memory, out, 0).is_err() {
            return Ok(
                self.d3d12_resource_failure("resource output pointer is not writable", E_POINTER)
            );
        }
        let heap_ptr = arguments.get(1).copied().unwrap_or(0);
        let heap_flags = arguments.get(2).copied().unwrap_or(0);
        let desc_ptr = arguments.get(3).copied().unwrap_or(0);
        let _initial_state = arguments.get(4).copied().unwrap_or(0) as u32;
        let clear = arguments.get(5).copied().unwrap_or(0);
        let iid = arguments.get(6).copied().unwrap_or(0);
        if heap_ptr == 0 || desc_ptr == 0 {
            return Ok(self.d3d12_resource_failure(
                "committed resource has a null heap or descriptor",
                E_INVALIDARG,
            ));
        }
        if iid == 0 {
            return Ok(self.d3d12_resource_failure("committed resource has a null RIID", E_POINTER));
        }
        if heap_flags != 0 {
            return Ok(self.d3d12_resource_failure(
                format!("heap flags 0x{heap_flags:x} are not supported"),
                E_INVALIDARG,
            ));
        }
        let mut raw_heap = [0_u8; crate::d3d12::HEAP_PROPERTIES_BYTES];
        if memory.read(heap_ptr, &mut raw_heap).is_err() {
            return Ok(
                self.d3d12_resource_failure("heap properties are not readable", E_INVALIDARG)
            );
        }
        let heap = crate::d3d12::HeapProperties::parse(&raw_heap);
        if !(1..=4).contains(&heap.kind) || heap.pool != 0 {
            return Ok(self.d3d12_resource_failure(
                format!(
                    "heap type {} or pool {} is not supported",
                    heap.kind, heap.pool
                ),
                E_INVALIDARG,
            ));
        }
        if heap.kind == 4 && !(1..=3).contains(&heap.cpu_pages) {
            return Ok(self.d3d12_resource_failure(
                format!(
                    "custom heap CPU page property {} is not supported",
                    heap.cpu_pages
                ),
                E_INVALIDARG,
            ));
        }
        let mut raw_desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
        if memory.read(desc_ptr, &mut raw_desc).is_err() {
            return Ok(
                self.d3d12_resource_failure("resource descriptor is not readable", E_INVALIDARG)
            );
        }
        let desc = crate::d3d12::ResourceDesc::parse(&raw_desc);
        let initial_state_raw = arguments.get(4).copied().unwrap_or(0);
        let initial_state = u32::try_from(initial_state_raw).unwrap_or(u32::MAX);
        if initial_state_raw > u64::from(u32::MAX)
            || !crate::d3d12::resource_state_is_valid(initial_state)
        {
            return Ok(self.d3d12_resource_failure(
                format!("initial resource state 0x{initial_state_raw:x} is not a known state mask"),
                E_INVALIDARG,
            ));
        }
        let interface = read_guid(memory, iid).ok();
        if interface != Some(crate::d3d12::ID3D12_RESOURCE)
            && interface != Some(crate::d3d12::IID_IUNKNOWN)
        {
            return Ok(self.d3d12_resource_failure(
                "committed resource was asked for an unsupported interface",
                E_NOINTERFACE,
            ));
        }
        if desc.alignment != 0 && desc.alignment != ALLOCATION_GRANULARITY {
            return Ok(self.d3d12_resource_failure(
                format!("resource alignment {} is not supported", desc.alignment),
                E_INVALIDARG,
            ));
        }
        if desc.layout > 1 {
            return Ok(self.d3d12_resource_failure(
                format!(
                    "resource layout {} is not row-major or unknown",
                    desc.layout
                ),
                E_INVALIDARG,
            ));
        }
        if desc.flags & !crate::d3d12::RESOURCE_FLAGS_KNOWN_MASK != 0 {
            return Ok(self.d3d12_resource_failure(
                format!("resource flags 0x{:x} are not supported", desc.flags),
                E_INVALIDARG,
            ));
        }
        if desc.is_buffer() {
            if desc.width == 0
                || desc.width
                    > self
                        .d3d12
                        .info
                        .as_ref()
                        .map_or(0, |info| info.max_buffer_length)
                || desc.format != 0
                || desc.height > 1
                || desc.depth_or_array > 1
                || desc.depth_or_array == 0
                || desc.mip_levels != 1
                || desc.sample_count != 1
                || desc.sample_quality != 0
                || desc.flags & 0x3 != 0
                || desc.layout != 0
            {
                return Ok(
                    self.d3d12_resource_failure("buffer descriptor is invalid", E_INVALIDARG)
                );
            }
        } else if desc.format == 0
            || crate::d3d12::format_pixel_format(desc.format).is_none()
            || !matches!(desc.dimension, 2..=4)
            || desc.width == 0
            || desc.height == 0
            || desc.width > 16_384
            || desc.height > 16_384
            || desc.depth_or_array == 0
            || desc.depth_or_array > 2_048
            || desc.mip_levels == 0
            || desc.mip_levels > 16
            || desc.sample_count == 0
            || desc.sample_count > 4
            || desc.sample_quality != 0
            || (desc.sample_count > 1 && (desc.mip_levels > 1 || desc.depth_or_array > 1))
            || (desc.sample_count > 1
                && crate::d3d12::format_blocks(desc.format)
                    .is_some_and(|(_, _, block_height)| block_height > 1))
            || (desc.dimension == 2 && desc.height != 1)
        {
            return Ok(self.d3d12_resource_failure("texture descriptor is invalid", E_INVALIDARG));
        }
        if let Err(reason) = desc.validate_usage() {
            return Ok(self.d3d12_resource_failure(reason, E_INVALIDARG));
        }
        if desc.is_buffer() && !crate::d3d12::buffer_state_is_valid(initial_state) {
            return Ok(self.d3d12_resource_failure(
                format!("buffer initial state 0x{initial_state:x} is not a buffer state"),
                E_INVALIDARG,
            ));
        }
        let Some(backend) = self.d3d12.metal.clone() else {
            return Ok(
                self.d3d12_resource_failure("Metal device is unavailable", DXGI_ERROR_UNSUPPORTED)
            );
        };
        let cpu_visible = match heap.kind {
            2 | 3 => true,
            4 => heap.cpu_pages != 1,
            _ => false,
        };
        let storage = if cpu_visible {
            crate::d3d12::MetalResourceStorage::Shared
        } else {
            crate::d3d12::MetalResourceStorage::Private
        };
        let key = crate::d3d12::ResourceCacheKey::new(desc, heap, storage);
        let (native, kind, bytes) = if let Some((native, bytes)) =
            self.d3d12.take_cached_resource(&key)
        {
            (
                native,
                if desc.is_buffer() {
                    ResourceKind::Buffer
                } else {
                    ResourceKind::Texture
                },
                bytes,
            )
        } else {
            if desc.is_buffer() {
                self.d3d12.trim_resources_for(desc.width);
                let buffer = match backend.allocate_buffer(desc.width, storage) {
                    Ok(buffer) => buffer,
                    Err(error) => {
                        return Ok(self.d3d12_resource_failure(
                            format!("Metal buffer allocation failed: {error}"),
                            E_OUTOFMEMORY,
                        ))
                    }
                };
                let len = buffer.len();
                (NativeResource::Buffer(buffer), ResourceKind::Buffer, len)
            } else {
                let texture_type = match desc.dimension {
                    2 if desc.depth_or_array.max(1) == 1 => crate::d3d12::MetalTextureType::D1,
                    2 => crate::d3d12::MetalTextureType::D1Array,
                    3 if desc.depth_or_array.max(1) == 1 => crate::d3d12::MetalTextureType::D2,
                    3 => crate::d3d12::MetalTextureType::D2Array,
                    4 => crate::d3d12::MetalTextureType::D3,
                    _ => {
                        return Ok(self
                            .d3d12_resource_failure("resource dimension is invalid", E_INVALIDARG))
                    }
                };
                let slice_count = u32::from(desc.depth_or_array.max(1));
                let spec = crate::d3d12::MetalTextureSpec {
                    texture_type,
                    width: u32::try_from(desc.width).unwrap_or(0),
                    height: desc.height,
                    depth: if texture_type == crate::d3d12::MetalTextureType::D3 {
                        slice_count
                    } else {
                        1
                    },
                    mip_levels: u32::from(desc.mip_levels.max(1)),
                    array_length: if texture_type == crate::d3d12::MetalTextureType::D3 {
                        1
                    } else {
                        slice_count
                    },
                    sample_count: desc.sample_count.max(1),
                    pixel_format: match crate::d3d12::format_pixel_format(desc.format) {
                        Some(format) => format,
                        None => {
                            return Ok(self.d3d12_resource_failure(
                                "texture format is unsupported",
                                E_INVALIDARG,
                            ))
                        }
                    },
                    storage,
                    render_target: desc.flags & 0x3 != 0,
                    shader_write: desc.flags & 0x4 != 0,
                };
                let estimated_bytes = desc.estimated_bytes();
                self.d3d12.trim_resources_for(estimated_bytes);
                let texture = match backend.allocate_texture(&spec) {
                    Ok(texture) => texture,
                    Err(error) => {
                        return Ok(self.d3d12_resource_failure(
                            format!("Metal texture allocation failed: {error}"),
                            E_OUTOFMEMORY,
                        ))
                    }
                };
                (
                    NativeResource::Texture(texture),
                    ResourceKind::Texture,
                    estimated_bytes,
                )
            }
        };
        if trace_enabled() {
            match &native {
                NativeResource::Buffer(buffer) => eprintln!(
                    "[D3D12] committed buffer heap={} bytes={} gpu=0x{:x}",
                    heap.kind,
                    buffer.len(),
                    buffer.gpu_address()
                ),
                NativeResource::Texture(texture) => eprintln!(
                    "[D3D12] committed texture heap={} {}x{}x{} mips={} array={} samples={} format={:?} estimated_bytes={}",
                    heap.kind,
                    texture.width(),
                    texture.height(),
                    texture.depth(),
                    texture.mip_levels(),
                    texture.array_length(),
                    texture.sample_count(),
                    texture.pixel_format(),
                    bytes
                ),
            }
        }
        let object_bytes = 16 + (crate::d3d12::RESOURCE_SLOT_COUNT as u64) * 8;
        let object_storage = if let Some(storage) = self.d3d12.free_resource_objects.pop() {
            storage
        } else {
            let (storage, status) = self.virtual_alloc(memory, &[0, object_bytes])?;
            if !status.is_success() {
                return Ok(
                    self.d3d12_resource_failure("resource object allocation failed", E_OUTOFMEMORY)
                );
            }
            let page = object_bytes.saturating_add(ALLOCATION_GRANULARITY - 1)
                & !(ALLOCATION_GRANULARITY - 1);
            self.internal_allocations.push((storage, page));
            storage
        };
        let vtable = object_storage + 16;
        for index in 0..crate::d3d12::RESOURCE_SLOT_COUNT {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &d3d12_resource_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(object_storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(object_storage, 8))?;
        memory
            .write(object_storage + 8, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(object_storage + 8, 4))?;
        memory
            .write(object_storage + 12, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(object_storage + 12, 4))?;
        if let NativeResource::Buffer(buffer) = &native {
            if let Err(message) =
                self.d3d12
                    .register_gpu_range(object_storage, buffer.gpu_address(), buffer.len())
            {
                self.d3d12.free_resource_objects.push(object_storage);
                return Ok(self.d3d12_resource_failure(
                    format!("buffer GPU range is invalid: {message}"),
                    E_FAIL,
                ));
            }
        }
        if write_pointer(memory, out, object_storage).is_err() {
            if kind == crate::d3d12::ResourceKind::Buffer {
                self.d3d12.unregister_gpu_range(object_storage);
            }
            self.d3d12.free_resource_objects.push(object_storage);
            return Ok(
                self.d3d12_resource_failure("resource output pointer is not writable", E_POINTER)
            );
        }
        let record = ResourceRecord {
            refs: 1,
            kind,
            key,
            desc,
            heap,
            mapped: None,
            native,
            bytes,
            state: initial_state,
        };
        self.d3d12.add_resource(object_storage, record);
        self.d3d12.add_ref();
        self.d3d12.last_resource_error = None;
        self.d3d12.note("D3D12CreateCommittedResource", 0);
        let _ = clear;
        Ok((0, GdkStatus::Success))
    }

    #[cfg(target_os = "macos")]
    fn d3d12_resource_failure(
        &mut self,
        message: impl Into<String>,
        hresult: u64,
    ) -> (u64, GdkStatus) {
        self.d3d12.note_resource_error(message);
        self.d3d12
            .note("D3D12CreateCommittedResource", hresult as u32);
        (hresult, GdkStatus::Success)
    }

    #[cfg(target_os = "macos")]
    fn probe_alloc(&mut self, memory: &mut dyn Memory, size: u64) -> Result<u64, String> {
        let (pointer, status) = self
            .virtual_alloc(memory, &[0, size])
            .map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!(
                "guest probe allocation of {size} bytes failed: {status:?}"
            ));
        }
        Ok(pointer)
    }

    /// Development diagnostic used by `xbox-start` when `ELVORA_ARCANE_RESOURCE_PROBE=1` is set.
    /// It drives the same host-call routes and guest memory a title uses, but it is not a title
    /// execution path: it exists to prove the real resource backend before queues exist. The
    /// normal GTA path is not modified by this method.
    #[cfg(target_os = "macos")]
    pub fn d3d12_resource_probe(&mut self, memory: &mut dyn Memory) -> Result<String, String> {
        let mut probe_device = 0_u64;
        let mut created_resources: Vec<u64> = Vec::new();
        let result = (|| -> Result<String, String> {
            let params = self.probe_alloc(memory, crate::d3d12::CREATE_PARAMETERS_BYTES)?;
            let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
            parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
            memory
                .write(params, &parameters)
                .map_err(|error| error.to_string())?;
            let iid = self.probe_alloc(memory, 16)?;
            memory
                .write(iid, &crate::d3d12::ID3D12_DEVICE11)
                .map_err(|error| error.to_string())?;
            let device_out = self.probe_alloc(memory, 8)?;
            let create = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12XboxCreateDevice",
                    &[0, params, iid, device_out],
                )
                .map_err(|error| error.to_string())?;
            if create.value != 0 {
                return Err(format!("device creation returned 0x{:x}", create.value));
            }
            let mut device_bytes = [0_u8; 8];
            memory
                .read(device_out, &mut device_bytes)
                .map_err(|error| error.to_string())?;
            let device = u64::from_le_bytes(device_bytes);
            if device == 0 {
                return Err("device creation published a null device".to_owned());
            }
            probe_device = device;
            let heap = self.probe_alloc(memory, crate::d3d12::HEAP_PROPERTIES_BYTES as u64)?;
            memory
                .write(
                    heap,
                    &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
                )
                .map_err(|error| error.to_string())?;
            let desc = self.probe_alloc(memory, crate::d3d12::RESOURCE_DESC_BYTES as u64)?;
            let mut buffer_desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
            buffer_desc[0..4].copy_from_slice(&1_u32.to_le_bytes());
            buffer_desc[16..24].copy_from_slice(&4096_u64.to_le_bytes());
            buffer_desc[24..28].copy_from_slice(&1_u32.to_le_bytes());
            buffer_desc[28..30].copy_from_slice(&1_u16.to_le_bytes());
            buffer_desc[30..32].copy_from_slice(&1_u16.to_le_bytes());
            buffer_desc[36..40].copy_from_slice(&1_u32.to_le_bytes());
            memory
                .write(desc, &buffer_desc)
                .map_err(|error| error.to_string())?;
            let resource_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(resource_iid, &crate::d3d12::ID3D12_RESOURCE)
                .map_err(|error| error.to_string())?;
            let resource_out = self.probe_alloc(memory, 8)?;
            let created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[device, heap, 0, desc, 0, 0, resource_iid, resource_out],
                )
                .map_err(|error| error.to_string())?;
            if created.value != 0 {
                return Err(format!("buffer creation returned 0x{:x}", created.value));
            }
            let mut buffer_bytes = [0_u8; 8];
            memory
                .read(resource_out, &mut buffer_bytes)
                .map_err(|error| error.to_string())?;
            let buffer = u64::from_le_bytes(buffer_bytes);
            created_resources.push(buffer);
            let address = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12ResourceGetGPUVirtualAddress",
                    &[buffer],
                )
                .map_err(|error| error.to_string())?;
            if address.value == 0 {
                return Err("the created buffer has no Metal GPU address".to_owned());
            }
            let map_out = self.probe_alloc(memory, 8)?;
            memory
                .write(
                    heap,
                    &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
                )
                .map_err(|error| error.to_string())?;
            let upload_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[device, heap, 0, desc, 0, 0, resource_iid, resource_out],
                )
                .map_err(|error| error.to_string())?;
            if upload_created.value != 0 {
                return Err(format!(
                    "upload buffer creation returned 0x{:x}",
                    upload_created.value
                ));
            }
            let mut upload_bytes = [0_u8; 8];
            memory
                .read(resource_out, &mut upload_bytes)
                .map_err(|error| error.to_string())?;
            let upload = u64::from_le_bytes(upload_bytes);
            created_resources.push(upload);
            let mapped = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12ResourceMap",
                    &[upload, 0, 0, map_out],
                )
                .map_err(|error| error.to_string())?;
            if mapped.value != 0 {
                return Err(format!("upload Map returned 0x{:x}", mapped.value));
            }
            let mut mapped_bytes = [0_u8; 8];
            memory
                .read(map_out, &mut mapped_bytes)
                .map_err(|error| error.to_string())?;
            let mapped_pointer = u64::from_le_bytes(mapped_bytes);
            if mapped_pointer == 0 {
                return Err("upload Map published a null pointer".to_owned());
            }
            memory
                .write(mapped_pointer, b"PART3MAP")
                .map_err(|error| error.to_string())?;
            self.call(
                memory,
                "d3d12_xs.dll",
                "D3D12ResourceUnmap",
                &[upload, 0, 0],
            )
            .map_err(|error| error.to_string())?;
            let uploaded = self
                .d3d12
                .resource(upload)
                .and_then(ResourceRecord::buffer)
                .and_then(|buffer| buffer.contents())
                .map(|contents| unsafe {
                    std::slice::from_raw_parts(contents.cast::<u8>(), 8) == b"PART3MAP"
                })
                .unwrap_or(false);
            if !uploaded {
                return Err("upload Map/Unmap did not reach the Metal buffer".to_owned());
            }
            self.call(memory, "d3d12_xs.dll", "D3D12ResourceRelease", &[upload])
                .map_err(|error| error.to_string())?;
            created_resources.retain(|resource| *resource != upload);
            memory
                .write(
                    heap,
                    &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
                )
                .map_err(|error| error.to_string())?;
            let mut texture_desc = buffer_desc;
            texture_desc[0..4].copy_from_slice(&3_u32.to_le_bytes());
            texture_desc[16..24].copy_from_slice(&64_u64.to_le_bytes());
            texture_desc[24..28].copy_from_slice(&64_u32.to_le_bytes());
            texture_desc[32..36].copy_from_slice(&28_u32.to_le_bytes());
            memory
                .write(desc, &texture_desc)
                .map_err(|error| error.to_string())?;
            let texture_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[device, heap, 0, desc, 0, 0, resource_iid, resource_out],
                )
                .map_err(|error| error.to_string())?;
            if texture_created.value != 0 {
                return Err(format!(
                    "texture creation returned 0x{:x}",
                    texture_created.value
                ));
            }
            let mut texture_bytes = [0_u8; 8];
            memory
                .read(resource_out, &mut texture_bytes)
                .map_err(|error| error.to_string())?;
            let texture = u64::from_le_bytes(texture_bytes);
            created_resources.push(texture);
            let texture_info = self
                .d3d12
                .resource(texture)
                .and_then(|record| match &record.native {
                    crate::d3d12::NativeResource::Texture(texture) => Some(format!(
                        "{}x{} RGBA8 ({:?})",
                        texture.width(),
                        texture.height(),
                        texture.pixel_format()
                    )),
                    crate::d3d12::NativeResource::Buffer(_) => None,
                })
                .ok_or_else(|| "texture record is not a Metal texture".to_owned())?;
            self.call(memory, "d3d12_xs.dll", "D3D12ResourceRelease", &[texture])
                .map_err(|error| error.to_string())?;
            self.call(memory, "d3d12_xs.dll", "D3D12ResourceRelease", &[buffer])
                .map_err(|error| error.to_string())?;
            self.call(memory, "d3d12_xs.dll", "D3D12Release", &[device])
                .map_err(|error| error.to_string())?;
            let status = self.d3d12_status();
            if !self.d3d12.resources.is_empty() {
                return Err("resource probe completed with live resources".to_owned());
            }
            Ok(format!(
            "real Metal buffer 4096 bytes gpu=0x{:x}; upload Map/Unmap verified; real Metal texture {texture_info}; resources_created={} failures={} live=0",
            address.value, status.resources_created, status.resource_failures
        ))
        })();
        if result.is_err() {
            for resource in created_resources.iter().rev().copied() {
                let _ = self.call(memory, "d3d12_xs.dll", "D3D12ResourceRelease", &[resource]);
            }
            if probe_device != 0 {
                let _ = self.call(memory, "d3d12_xs.dll", "D3D12Release", &[probe_device]);
            }
        }
        result
    }

    /// Dispatches one guest indirect call through the D3D12.X device vtable. The only guest
    /// Development diagnostic used by `xbox-start` when `ELVORA_ARCANE_QUEUE_PROBE=1` is set.
    /// It creates a real queue through the guest ABI, verifies that `ExecuteCommandLists(0, null)`
    /// is a no-work call that creates no native submission, then submits a real blit fill through
    /// that queue and verifies the bytes. It is an app-level diagnostic, not a GTA guest
    /// submission.
    #[cfg(target_os = "macos")]
    pub fn d3d12_queue_probe(&mut self, memory: &mut dyn Memory) -> Result<String, String> {
        let mut probe_device = 0_u64;
        let mut probe_queue = 0_u64;
        let mut probe_buffer = 0_u64;
        let result = (|| -> Result<String, String> {
            let params = self.probe_alloc(memory, crate::d3d12::CREATE_PARAMETERS_BYTES)?;
            let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
            parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
            memory
                .write(params, &parameters)
                .map_err(|error| error.to_string())?;
            let device_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(device_iid, &crate::d3d12::ID3D12_DEVICE11)
                .map_err(|error| error.to_string())?;
            let device_out = self.probe_alloc(memory, 8)?;
            let created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12XboxCreateDevice",
                    &[0, params, device_iid, device_out],
                )
                .map_err(|error| error.to_string())?;
            if created.value != 0 {
                return Err(format!("device creation returned 0x{:x}", created.value));
            }
            let mut bytes = [0_u8; 8];
            memory
                .read(device_out, &mut bytes)
                .map_err(|error| error.to_string())?;
            probe_device = u64::from_le_bytes(bytes);
            if probe_device == 0 {
                return Err("device creation published a null device".to_owned());
            }

            let desc = self.probe_alloc(memory, crate::d3d12::QUEUE_DESC_BYTES as u64)?;
            memory
                .write(desc, &[0_u8; crate::d3d12::QUEUE_DESC_BYTES])
                .map_err(|error| error.to_string())?;
            let queue_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(queue_iid, &crate::d3d12::ID3D12_COMMAND_QUEUE)
                .map_err(|error| error.to_string())?;
            let queue_out = self.probe_alloc(memory, 8)?;
            let queue_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommandQueue",
                    &[probe_device, desc, queue_iid, queue_out],
                )
                .map_err(|error| error.to_string())?;
            if queue_created.value != 0 {
                return Err(format!(
                    "queue creation returned 0x{:x}",
                    queue_created.value
                ));
            }
            memory
                .read(queue_out, &mut bytes)
                .map_err(|error| error.to_string())?;
            probe_queue = u64::from_le_bytes(bytes);
            if probe_queue == 0 {
                return Err("queue creation published a null queue".to_owned());
            }
            let desc_out = self.probe_alloc(memory, crate::d3d12::QUEUE_DESC_BYTES as u64)?;
            let desc_read = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueGetDesc",
                    &[probe_queue, desc_out],
                )
                .map_err(|error| error.to_string())?;
            if desc_read.value != 0 {
                return Err(format!("queue GetDesc returned 0x{:x}", desc_read.value));
            }
            let empty = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueExecuteCommandLists",
                    &[probe_queue, 0, 0],
                )
                .map_err(|error| error.to_string())?;
            if empty.value != 0 {
                return Err(format!(
                    "empty queue submission returned 0x{:x}",
                    empty.value
                ));
            }
            let empty_record = self
                .d3d12
                .queue(probe_queue)
                .ok_or_else(|| "queue record disappeared after the no-work call".to_owned())?;
            if empty_record.submissions != 0 || empty_record.last_submission.is_some() {
                return Err("a zero-list submission created native GPU work".to_owned());
            }
            if empty_record.native.pending_submissions() != 0 {
                return Err("a zero-list submission left native queue work pending".to_owned());
            }
            if self.d3d12.queue_submissions != 0 {
                return Err(
                    "a zero-list submission advanced the native submission counter".to_owned(),
                );
            }
            if self.d3d12.last_queue_submission.as_deref() != Some("NoWork") {
                return Err("a zero-list submission was not recorded as NoWork".to_owned());
            }

            let heap = self.probe_alloc(memory, crate::d3d12::HEAP_PROPERTIES_BYTES as u64)?;
            memory
                .write(
                    heap,
                    &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
                )
                .map_err(|error| error.to_string())?;
            let resource_desc =
                self.probe_alloc(memory, crate::d3d12::RESOURCE_DESC_BYTES as u64)?;
            let mut buffer_desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
            buffer_desc[0..4].copy_from_slice(&1_u32.to_le_bytes());
            buffer_desc[16..24].copy_from_slice(&64_u64.to_le_bytes());
            buffer_desc[24..28].copy_from_slice(&1_u32.to_le_bytes());
            buffer_desc[28..30].copy_from_slice(&1_u16.to_le_bytes());
            buffer_desc[30..32].copy_from_slice(&1_u16.to_le_bytes());
            buffer_desc[36..40].copy_from_slice(&1_u32.to_le_bytes());
            memory
                .write(resource_desc, &buffer_desc)
                .map_err(|error| error.to_string())?;
            let resource_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(resource_iid, &crate::d3d12::ID3D12_RESOURCE)
                .map_err(|error| error.to_string())?;
            let resource_out = self.probe_alloc(memory, 8)?;
            let resource_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[
                        probe_device,
                        heap,
                        0,
                        resource_desc,
                        0,
                        0,
                        resource_iid,
                        resource_out,
                    ],
                )
                .map_err(|error| error.to_string())?;
            if resource_created.value != 0 {
                return Err(format!(
                    "queue probe buffer creation returned 0x{:x}",
                    resource_created.value
                ));
            }
            memory
                .read(resource_out, &mut bytes)
                .map_err(|error| error.to_string())?;
            probe_buffer = u64::from_le_bytes(bytes);
            if probe_buffer == 0 {
                return Err("queue probe buffer creation published a null resource".to_owned());
            }
            let submission = {
                let record = self
                    .d3d12
                    .queue(probe_queue)
                    .ok_or_else(|| "queue record disappeared before submission".to_owned())?;
                let buffer = self
                    .d3d12
                    .resource(probe_buffer)
                    .and_then(ResourceRecord::buffer)
                    .ok_or_else(|| "queue probe buffer is not a Metal buffer".to_owned())?;
                record
                    .native
                    .submit_fill(buffer, 0..64, 0x5a)
                    .map_err(|error| error.to_string())?
            };
            if !submission.is_completed() {
                return Err(format!(
                    "Metal fill submission ended in {}",
                    submission.label()
                ));
            }
            let filled = self
                .d3d12
                .resource(probe_buffer)
                .and_then(ResourceRecord::buffer)
                .and_then(|buffer| buffer.contents())
                .map(|contents| unsafe {
                    std::slice::from_raw_parts(contents.cast::<u8>(), 64)
                        .iter()
                        .all(|byte| *byte == 0x5a)
                })
                .unwrap_or(false);
            if !filled {
                return Err("Metal blit fill did not write all 64 bytes".to_owned());
            }
            if let Some(record) = self.d3d12.queue_mut(probe_queue) {
                record.submissions = record.submissions.saturating_add(1);
                record.last_submission = Some(submission);
            }
            self.d3d12.queue_submissions = self.d3d12.queue_submissions.saturating_add(1);
            self.d3d12.last_queue_submission = Some(submission.label().to_owned());

            self.call(
                memory,
                "d3d12_xs.dll",
                "D3D12ResourceRelease",
                &[probe_buffer],
            )
            .map_err(|error| error.to_string())?;
            probe_buffer = 0;
            self.call(
                memory,
                "d3d12_xs.dll",
                "D3D12CommandQueueRelease",
                &[probe_queue],
            )
            .map_err(|error| error.to_string())?;
            probe_queue = 0;
            self.call(memory, "d3d12_xs.dll", "D3D12Release", &[probe_device])
                .map_err(|error| error.to_string())?;
            probe_device = 0;
            let status = self.d3d12_status();
            if status.queues_live != 0 || !self.d3d12.queues.is_empty() {
                return Err("queue probe completed with live queues".to_owned());
            }
            if !self.d3d12.resources.is_empty() {
                return Err("queue probe completed with live resources".to_owned());
            }
            Ok(format!(
                "real Metal queue type=DIRECT submissions={} empty=NoWork fill=Completed filled=64/64 queues_created={} live=0",
                status.queue_submissions, status.queues_created
            ))
        })();
        if result.is_err() {
            if probe_buffer != 0 {
                let _ = self.call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12ResourceRelease",
                    &[probe_buffer],
                );
            }
            if probe_queue != 0 {
                let _ = self.call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueRelease",
                    &[probe_queue],
                );
            }
            if probe_device != 0 {
                let _ = self.call(memory, "d3d12_xs.dll", "D3D12Release", &[probe_device]);
            }
        }
        result
    }

    /// App-level first-frame probe. It creates a real 16x16 RGBA8 render-target resource on a
    /// guest device, fills a known four-colour frame, sets up one `PresentX` plane block in guest
    /// memory, and calls `PresentX` through the same queue vtable path as the title. The trace
    /// names the guest queue/resource and the checksum of pixels sampled by Metal's present pass.
    #[cfg(target_os = "macos")]
    pub fn d3d12_present_probe(&mut self, memory: &mut dyn Memory) -> Result<String, String> {
        self.d3d12_present_probe_with_token(memory, 0x6A75_0001)
    }

    /// The same real-Metal present pass as [`Self::d3d12_present_probe`], with a caller-chosen
    /// frame token in the plane block. The frame clock test uses this to present a token issued
    /// by `WaitFrameEventX` and then read its flip time through `GetFrameStatisticsX`.
    #[cfg(target_os = "macos")]
    fn d3d12_present_probe_with_token(
        &mut self,
        memory: &mut dyn Memory,
        frame_token: u64,
    ) -> Result<String, String> {
        const WIDTH: u32 = 16;
        const HEIGHT: u32 = 16;
        let mut probe_device = 0_u64;
        let mut probe_queue = 0_u64;
        let mut probe_resource = 0_u64;
        let result = (|| -> Result<String, String> {
            let params = self.probe_alloc(memory, crate::d3d12::CREATE_PARAMETERS_BYTES)?;
            let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
            parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
            memory
                .write(params, &parameters)
                .map_err(|error| error.to_string())?;
            let device_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(device_iid, &crate::d3d12::ID3D12_DEVICE11)
                .map_err(|error| error.to_string())?;
            let device_out = self.probe_alloc(memory, 8)?;
            let created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12XboxCreateDevice",
                    &[0, params, device_iid, device_out],
                )
                .map_err(|error| error.to_string())?;
            if created.value != 0 {
                return Err(format!("device creation returned 0x{:x}", created.value));
            }
            let mut handle = [0_u8; 8];
            memory
                .read(device_out, &mut handle)
                .map_err(|error| error.to_string())?;
            probe_device = u64::from_le_bytes(handle);
            if probe_device == 0 {
                return Err("device creation published a null device".to_owned());
            }

            let queue_desc = self.probe_alloc(memory, crate::d3d12::QUEUE_DESC_BYTES as u64)?;
            memory
                .write(queue_desc, &[0_u8; crate::d3d12::QUEUE_DESC_BYTES])
                .map_err(|error| error.to_string())?;
            let queue_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(queue_iid, &crate::d3d12::ID3D12_COMMAND_QUEUE)
                .map_err(|error| error.to_string())?;
            let queue_out = self.probe_alloc(memory, 8)?;
            let queue_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommandQueue",
                    &[probe_device, queue_desc, queue_iid, queue_out],
                )
                .map_err(|error| error.to_string())?;
            if queue_created.value != 0 {
                return Err(format!(
                    "queue creation returned 0x{:x}",
                    queue_created.value
                ));
            }
            memory
                .read(queue_out, &mut handle)
                .map_err(|error| error.to_string())?;
            probe_queue = u64::from_le_bytes(handle);
            if probe_queue == 0 {
                return Err("queue creation published a null queue".to_owned());
            }

            let heap = self.probe_alloc(memory, crate::d3d12::HEAP_PROPERTIES_BYTES as u64)?;
            memory
                .write(
                    heap,
                    &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
                )
                .map_err(|error| error.to_string())?;
            let desc = self.probe_alloc(memory, crate::d3d12::RESOURCE_DESC_BYTES as u64)?;
            let resource_desc = crate::d3d12::ResourceDesc {
                dimension: 3,
                alignment: 0,
                width: u64::from(WIDTH),
                height: HEIGHT,
                depth_or_array: 1,
                mip_levels: 1,
                format: 28,
                sample_count: 1,
                sample_quality: 0,
                layout: 0,
                flags: crate::d3d12::RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            };
            memory
                .write(desc, &resource_desc.to_bytes())
                .map_err(|error| error.to_string())?;
            let resource_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(resource_iid, &crate::d3d12::ID3D12_RESOURCE)
                .map_err(|error| error.to_string())?;
            let resource_out = self.probe_alloc(memory, 8)?;
            let resource_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[
                        probe_device,
                        heap,
                        0,
                        desc,
                        0,
                        0,
                        resource_iid,
                        resource_out,
                    ],
                )
                .map_err(|error| error.to_string())?;
            if resource_created.value != 0 {
                return Err(format!(
                    "render-target creation returned 0x{:x}",
                    resource_created.value
                ));
            }
            memory
                .read(resource_out, &mut handle)
                .map_err(|error| error.to_string())?;
            probe_resource = u64::from_le_bytes(handle);
            if probe_resource == 0 {
                return Err("render-target creation published a null resource".to_owned());
            }

            // Seed a known test frame into the guest render target: red/green top row,
            // blue/white bottom row. The presentation pass samples it on the GPU.
            let mut pixels = vec![0_u8; (WIDTH * HEIGHT * 4) as usize];
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let color = match (x >= WIDTH / 2, y >= HEIGHT / 2) {
                        (false, false) => [255, 0, 0, 255],
                        (true, false) => [0, 255, 0, 255],
                        (false, true) => [0, 0, 255, 255],
                        (true, true) => [255, 255, 255, 255],
                    };
                    let at = ((y * WIDTH + x) * 4) as usize;
                    pixels[at..at + 4].copy_from_slice(&color);
                }
            }
            {
                let record = self
                    .d3d12
                    .resource_mut(probe_resource)
                    .ok_or_else(|| "probe render target disappeared".to_owned())?;
                let crate::d3d12::NativeResource::Texture(texture) = &mut record.native else {
                    return Err("probe render target has no Metal texture".to_owned());
                };
                texture
                    .upload_rgba8(&pixels)
                    .map_err(|error| format!("probe frame upload failed: {error}"))?;
            }

            let resource_array = self.probe_alloc(memory, 8)?;
            memory
                .write(resource_array, &probe_resource.to_le_bytes())
                .map_err(|error| error.to_string())?;
            // The title shape: a full-frame source rect and identity destination placement
            // {0,0,1,1}, both non-null, plus a zeroed present-parameter block.
            // One 64-byte guest block holds rect (0..16), placement (16..32) and present
            // parameters (32..64), keeping the probe within its small guest heap.
            let present_blocks = self.probe_alloc(memory, 64)?;
            let rect_ptr = present_blocks;
            let placement_ptr = present_blocks + 16;
            let present_params_ptr = present_blocks + 32;
            let mut raw_rect = [0_u8; crate::d3d12::XBOX_PRESENT_RECT_BYTES];
            raw_rect[0..4].copy_from_slice(&0_i32.to_le_bytes());
            raw_rect[4..8].copy_from_slice(&0_i32.to_le_bytes());
            raw_rect[8..12].copy_from_slice(&(WIDTH as i32).to_le_bytes());
            raw_rect[12..16].copy_from_slice(&(HEIGHT as i32).to_le_bytes());
            memory
                .write(rect_ptr, &raw_rect)
                .map_err(|error| error.to_string())?;
            let mut raw_placement = [0_u8; crate::d3d12::XBOX_PRESENT_PLACEMENT_BYTES];
            raw_placement[0..4].copy_from_slice(&0.0_f32.to_le_bytes());
            raw_placement[4..8].copy_from_slice(&0.0_f32.to_le_bytes());
            raw_placement[8..12].copy_from_slice(&1.0_f32.to_le_bytes());
            raw_placement[12..16].copy_from_slice(&1.0_f32.to_le_bytes());
            memory
                .write(placement_ptr, &raw_placement)
                .map_err(|error| error.to_string())?;
            memory
                .write(
                    present_params_ptr,
                    &[0_u8; crate::d3d12::XBOX_PRESENT_PARAMETERS_BYTES],
                )
                .map_err(|error| error.to_string())?;
            let plane_ptr =
                self.probe_alloc(memory, crate::d3d12::XBOX_PRESENT_PLANE_BYTES as u64)?;
            let mut raw_plane = [0_u8; crate::d3d12::XBOX_PRESENT_PLANE_BYTES];
            raw_plane[0..8].copy_from_slice(&frame_token.to_le_bytes());
            raw_plane[8..12].copy_from_slice(&1_u32.to_le_bytes());
            raw_plane[16..24].copy_from_slice(&resource_array.to_le_bytes());
            raw_plane[24..32].copy_from_slice(&rect_ptr.to_le_bytes());
            raw_plane[32..40].copy_from_slice(&placement_ptr.to_le_bytes());
            memory
                .write(plane_ptr, &raw_plane)
                .map_err(|error| error.to_string())?;
            let presented = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueuePresentX",
                    &[probe_queue, 1, plane_ptr, present_params_ptr],
                )
                .map_err(|error| error.to_string())?;
            if presented.value != 0 {
                let status = self.d3d12_status();
                return Err(format!(
                    "PresentX returned 0x{:x}: {}",
                    presented.value,
                    status.last_queue_error.unwrap_or_default()
                ));
            }
            let status = self.d3d12_status();
            let trace = status
                .first_present
                .clone()
                .ok_or_else(|| "PresentX succeeded without a first-present trace".to_owned())?;
            if trace.first_pixel != [255, 0, 0, 255] {
                return Err(format!(
                    "presented frame has first pixel {:?}, expected red",
                    trace.first_pixel
                ));
            }
            if status.presents != 1 || status.present_planes != 1 || status.present_attempts != 1 {
                return Err(format!(
                    "unexpected present counters: attempts={} presents={} planes={}",
                    status.present_attempts, status.presents, status.present_planes
                ));
            }
            if trace.frame_token != frame_token || trace.resource != probe_resource {
                return Err("present trace does not name the guest token and resource".to_owned());
            }
            if trace.width != WIDTH || trace.height != HEIGHT || trace.format != 28 {
                return Err("present trace geometry or format is wrong".to_owned());
            }
            let summary = trace.summary();
            self.call(
                memory,
                "d3d12_xs.dll",
                "D3D12ResourceRelease",
                &[probe_resource],
            )
            .map_err(|error| error.to_string())?;
            probe_resource = 0;
            self.call(
                memory,
                "d3d12_xs.dll",
                "D3D12CommandQueueRelease",
                &[probe_queue],
            )
            .map_err(|error| error.to_string())?;
            probe_queue = 0;
            self.call(memory, "d3d12_xs.dll", "D3D12Release", &[probe_device])
                .map_err(|error| error.to_string())?;
            probe_device = 0;
            if !self.d3d12.resources.is_empty() || !self.d3d12.queues.is_empty() {
                return Err("present probe completed with live queues or resources".to_owned());
            }
            Ok(format!("real Metal present pass {summary} live=0"))
        })();
        if result.is_err() {
            if probe_resource != 0 {
                let _ = self.call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12ResourceRelease",
                    &[probe_resource],
                );
            }
            if probe_queue != 0 {
                let _ = self.call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueRelease",
                    &[probe_queue],
                );
            }
            if probe_device != 0 {
                let _ = self.call(memory, "d3d12_xs.dll", "D3D12Release", &[probe_device]);
            }
        }
        result
    }

    /// The GPU page manager that owns GPU pages, GDK physical-page sections and frame numbers.
    pub fn gpu_page_manager(&self) -> &GpuPageManager {
        &self.gpu_pages
    }

    /// Runs the custom runtime's deterministic GPU page-manager probe with an explicit small
    /// synthetic residency policy (four 64 KiB pages of budget, one page of headroom). It
    /// exercises buddy allocation, GPU VA aliasing/remapping, protections, soft-budget LRU
    /// logical eviction, restore and overflow accounting. This is manager state, not guest
    /// memory or a title GPU workload; on macOS the installed device budget is appended as
    /// informational `device_budget=` when available.
    pub fn custom_runtime_probe(&self) -> Result<String, String> {
        use crate::custom_runtime::{page_manager_probe, DEFAULT_GPU_VA_BASE, GPU_PAGE_BYTES};
        let page = GPU_PAGE_BYTES as u64;
        let policy = arcane_platform::residency::ResidencyPolicy::new(4 * page, page, 2 * page);
        let report =
            page_manager_probe(policy, DEFAULT_GPU_VA_BASE).map_err(|error| error.to_string())?;
        #[cfg(target_os = "macos")]
        {
            let budget = self.d3d12.status().residency.budget_bytes;
            if budget > 0 {
                return Ok(format!("{report} device_budget={budget}"));
            }
        }
        Ok(report)
    }

    /// App-level negative Part 6 diagnostic. It extracts the real shader, mutates one image-load
    /// word, and verifies the translator refuses it rather than emitting MSL.
    #[cfg(target_os = "macos")]
    pub fn d3d12_shader_probe_unsupported(&mut self) -> Result<String, String> {
        let root = self
            .game_root
            .clone()
            .ok_or_else(|| "the title's game root is unavailable".to_owned())?;
        let archive = root.join("shaders.rpf");
        if !archive.is_file() {
            return Err(format!("{} is unavailable", archive.display()));
        }
        crate::shader_probe::run_unsupported(&archive)
    }

    /// App-level Part 6 diagnostic. It reads the real `shaders.rpf` beneath the title's game
    /// root, extracts the selected GTA VI RDNA code, translates it to MSL, compiles and runs a
    /// real Metal compute pipeline, then reads the destination texture back. It uses the same
    /// `Arc<MetalBackend>` retained by the D3D12.X device; it never creates a second device.
    #[cfg(target_os = "macos")]
    pub fn d3d12_shader_probe(&mut self) -> Result<String, String> {
        let root = self
            .game_root
            .clone()
            .ok_or_else(|| "the title's game root is unavailable".to_owned())?;
        let metal = self
            .d3d12
            .metal
            .clone()
            .ok_or_else(|| "the shared Metal backend is unavailable".to_owned())?;
        let archive = root.join("shaders.rpf");
        if !archive.is_file() {
            return Err(format!("{} is unavailable", archive.display()));
        }
        crate::shader_probe::run(&metal, &archive)
    }

    /// App-level Part 5 diagnostic. It creates a real guest fence and guest event, registers a
    /// completion notification, signals the fence through a real Metal queue, waits for the
    /// actual shared-event value, then checks that the guest event table was notified. It uses
    /// the same vtable tokens and GDK paths as the title; it is not a direct native shortcut.
    #[cfg(target_os = "macos")]
    pub fn d3d12_fence_probe(
        &mut self,
        memory: &mut dyn Memory,
        event: u64,
    ) -> Result<String, String> {
        if event == 0 {
            return Err("fence probe requires a real guest event handle".to_owned());
        }
        let mut probe_device = 0_u64;
        let mut probe_queue = 0_u64;
        let mut probe_fence = 0_u64;
        let mut probe_buffer = 0_u64;
        let result = (|| -> Result<String, String> {
            let params = self.probe_alloc(memory, crate::d3d12::CREATE_PARAMETERS_BYTES)?;
            let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
            parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
            memory
                .write(params, &parameters)
                .map_err(|error| error.to_string())?;
            let device_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(device_iid, &crate::d3d12::ID3D12_DEVICE11)
                .map_err(|error| error.to_string())?;
            let device_out = self.probe_alloc(memory, 8)?;
            let created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12XboxCreateDevice",
                    &[0, params, device_iid, device_out],
                )
                .map_err(|error| error.to_string())?;
            if created.value != 0 {
                return Err(format!("device creation returned 0x{:x}", created.value));
            }
            let mut bytes = [0_u8; 8];
            memory
                .read(device_out, &mut bytes)
                .map_err(|error| error.to_string())?;
            probe_device = u64::from_le_bytes(bytes);
            if probe_device == 0 {
                return Err("device creation published a null device".to_owned());
            }

            let desc = self.probe_alloc(memory, crate::d3d12::QUEUE_DESC_BYTES as u64)?;
            memory
                .write(desc, &[0_u8; crate::d3d12::QUEUE_DESC_BYTES])
                .map_err(|error| error.to_string())?;
            let queue_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(queue_iid, &crate::d3d12::ID3D12_COMMAND_QUEUE)
                .map_err(|error| error.to_string())?;
            let queue_out = self.probe_alloc(memory, 8)?;
            let queue_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommandQueue",
                    &[probe_device, desc, queue_iid, queue_out],
                )
                .map_err(|error| error.to_string())?;
            if queue_created.value != 0 {
                return Err(format!(
                    "queue creation returned 0x{:x}",
                    queue_created.value
                ));
            }
            memory
                .read(queue_out, &mut bytes)
                .map_err(|error| error.to_string())?;
            probe_queue = u64::from_le_bytes(bytes);
            if probe_queue == 0 {
                return Err("queue creation published a null queue".to_owned());
            }

            let fence_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(fence_iid, &crate::d3d12::ID3D12_FENCE)
                .map_err(|error| error.to_string())?;
            let fence_out = self.probe_alloc(memory, 8)?;
            let fence_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateFence",
                    &[probe_device, 0, 1, fence_iid, fence_out],
                )
                .map_err(|error| error.to_string())?;
            if fence_created.value != 0 {
                return Err(format!(
                    "fence creation returned 0x{:x}",
                    fence_created.value
                ));
            }
            memory
                .read(fence_out, &mut bytes)
                .map_err(|error| error.to_string())?;
            probe_fence = u64::from_le_bytes(bytes);
            if probe_fence == 0 {
                return Err("fence creation published a null fence".to_owned());
            }
            let initial = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12FenceGetCompletedValue",
                    &[probe_fence],
                )
                .map_err(|error| error.to_string())?;
            if initial.value != 0 {
                return Err(format!(
                    "new fence reported completed value {}",
                    initial.value
                ));
            }

            let before_notifications = self.fence_event_count();
            let notified = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12FenceSetEventOnCompletion",
                    &[probe_fence, 1, event],
                )
                .map_err(|error| error.to_string())?;
            if notified.value != 0 {
                return Err(format!(
                    "SetEventOnCompletion returned 0x{:x}",
                    notified.value
                ));
            }
            let signalled = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueSignal",
                    &[probe_queue, probe_fence, 1],
                )
                .map_err(|error| error.to_string())?;
            if signalled.value != 0 {
                return Err(format!("queue Signal returned 0x{:x}", signalled.value));
            }
            let native = self
                .d3d12
                .fence(probe_fence)
                .ok_or_else(|| "fence record disappeared after creation".to_owned())?
                .native
                .clone();
            if !native
                .wait_until(1, std::time::Duration::from_secs(5))
                .map_err(|error| error.to_string())?
            {
                return Err("Metal queue signal did not reach fence value 1".to_owned());
            }
            let deadline = Instant::now() + std::time::Duration::from_secs(2);
            while self.fence_event_count() <= before_notifications && Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if self.fence_event_count() <= before_notifications {
                return Err("fence completion did not notify the guest event".to_owned());
            }
            let completed = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12FenceGetCompletedValue",
                    &[probe_fence],
                )
                .map_err(|error| error.to_string())?;
            if completed.value != 1 {
                return Err(format!("GetCompletedValue returned {}", completed.value));
            }

            let waited = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueWait",
                    &[probe_queue, probe_fence, 1],
                )
                .map_err(|error| error.to_string())?;
            if waited.value != 0 {
                return Err(format!("queue Wait returned 0x{:x}", waited.value));
            }
            let second = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueSignal",
                    &[probe_queue, probe_fence, 2],
                )
                .map_err(|error| error.to_string())?;
            if second.value != 0 {
                return Err(format!("second queue Signal returned 0x{:x}", second.value));
            }
            if !native
                .wait_until(2, std::time::Duration::from_secs(5))
                .map_err(|error| error.to_string())?
            {
                return Err("Metal queue signal did not reach fence value 2".to_owned());
            }
            let final_value = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12FenceGetCompletedValue",
                    &[probe_fence],
                )
                .map_err(|error| error.to_string())?;
            if final_value.value != 2 {
                return Err(format!("GetCompletedValue returned {}", final_value.value));
            }
            if self.fence_event_count() <= before_notifications {
                return Err("fence event callback count did not increase".to_owned());
            }

            // Hold an asynchronous queue wait outstanding and verify a guest resource cannot be
            // destroyed until the fence that releases that work has actually completed.
            let heap = self.probe_alloc(memory, crate::d3d12::HEAP_PROPERTIES_BYTES as u64)?;
            memory
                .write(
                    heap,
                    &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
                )
                .map_err(|error| error.to_string())?;
            let resource_desc =
                self.probe_alloc(memory, crate::d3d12::RESOURCE_DESC_BYTES as u64)?;
            let mut buffer_desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
            buffer_desc[0..4].copy_from_slice(&1_u32.to_le_bytes());
            buffer_desc[16..24].copy_from_slice(&64_u64.to_le_bytes());
            buffer_desc[24..28].copy_from_slice(&1_u32.to_le_bytes());
            buffer_desc[28..30].copy_from_slice(&1_u16.to_le_bytes());
            buffer_desc[30..32].copy_from_slice(&1_u16.to_le_bytes());
            buffer_desc[36..40].copy_from_slice(&1_u32.to_le_bytes());
            memory
                .write(resource_desc, &buffer_desc)
                .map_err(|error| error.to_string())?;
            let resource_iid = self.probe_alloc(memory, 16)?;
            memory
                .write(resource_iid, &crate::d3d12::ID3D12_RESOURCE)
                .map_err(|error| error.to_string())?;
            let resource_out = self.probe_alloc(memory, 8)?;
            let resource_created = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[
                        probe_device,
                        heap,
                        0,
                        resource_desc,
                        0,
                        0,
                        resource_iid,
                        resource_out,
                    ],
                )
                .map_err(|error| error.to_string())?;
            if resource_created.value != 0 {
                return Err(format!(
                    "fence probe buffer creation returned 0x{:x}",
                    resource_created.value
                ));
            }
            memory
                .read(resource_out, &mut bytes)
                .map_err(|error| error.to_string())?;
            probe_buffer = u64::from_le_bytes(bytes);
            if probe_buffer == 0 {
                return Err("fence probe buffer creation published null".to_owned());
            }
            let pending_wait = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueWait",
                    &[probe_queue, probe_fence, 3],
                )
                .map_err(|error| error.to_string())?;
            if pending_wait.value != 0 {
                return Err(format!(
                    "resource-guard queue Wait returned 0x{:x}",
                    pending_wait.value
                ));
            }
            let premature = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12ResourceRelease",
                    &[probe_buffer],
                )
                .map_err(|error| error.to_string())?;
            if premature.value != E_FAIL {
                return Err(format!(
                    "premature resource release returned 0x{:x}, expected E_FAIL",
                    premature.value
                ));
            }
            if self.d3d12.resource(probe_buffer).is_none() {
                return Err("premature resource release destroyed the resource".to_owned());
            }
            let release_signal = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12FenceSignal",
                    &[probe_fence, 3],
                )
                .map_err(|error| error.to_string())?;
            if release_signal.value != 0 {
                return Err(format!(
                    "resource-guard CPU signal returned 0x{:x}",
                    release_signal.value
                ));
            }
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            while self
                .d3d12
                .queue(probe_queue)
                .is_some_and(|queue| queue.native.pending_submissions() != 0)
                && Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let released = self
                .call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12ResourceRelease",
                    &[probe_buffer],
                )
                .map_err(|error| error.to_string())?;
            if released.value != 0 {
                return Err(format!(
                    "resource release after fence returned 0x{:x}",
                    released.value
                ));
            }
            probe_buffer = 0;

            self.call(memory, "d3d12_xs.dll", "D3D12FenceRelease", &[probe_fence])
                .map_err(|error| error.to_string())?;
            probe_fence = 0;
            self.call(
                memory,
                "d3d12_xs.dll",
                "D3D12CommandQueueRelease",
                &[probe_queue],
            )
            .map_err(|error| error.to_string())?;
            probe_queue = 0;
            self.call(memory, "d3d12_xs.dll", "D3D12Release", &[probe_device])
                .map_err(|error| error.to_string())?;
            probe_device = 0;
            let status = self.d3d12_status();
            if status.fences_live != 0 || status.queues_live != 0 {
                return Err("fence probe completed with live D3D12 objects".to_owned());
            }
            Ok(format!(
                "real Metal fence initial=0 value=1 event=Notified queue_wait=Completed value=2 resource_guard=refused_then_released fences_created={} signals={} waits={} live=0",
                status.fences_created, status.fence_queue_signals, status.fence_queue_waits
            ))
        })();
        if result.is_err() {
            if probe_buffer != 0 {
                let _ = self.call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12ResourceRelease",
                    &[probe_buffer],
                );
            }
            if probe_fence != 0 {
                let _ = self.call(memory, "d3d12_xs.dll", "D3D12FenceRelease", &[probe_fence]);
            }
            if probe_queue != 0 {
                let _ = self.call(
                    memory,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueRelease",
                    &[probe_queue],
                );
            }
            if probe_device != 0 {
                let _ = self.call(memory, "d3d12_xs.dll", "D3D12Release", &[probe_device]);
            }
        }
        result
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn note_device_unsupported(&mut self, slot: usize) {
        self.d3d12.note_device_unsupported(slot);
    }

    /// Dispatches one guest indirect call through the D3D12.X device vtable. The only guest
    /// object accepted is the one this `Gdk` created; methods beyond this milestone return
    /// `E_NOTIMPL` and do not write an output object.
    #[cfg(target_os = "macos")]
    fn d3d12_device_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let this = if function == "D3D12GetCustomHeapProperties" {
            arguments.get(1).copied().unwrap_or(0)
        } else {
            arguments.first().copied().unwrap_or(0)
        };
        if !self.d3d12.valid(this) {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        match function {
            "D3D12QueryInterface" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if out == 0 || iid == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let Ok(interface_id) = read_guid(memory, iid) else {
                    return Ok((E_POINTER, GdkStatus::Success));
                };
                if interface_id == crate::d3d12::ID3D12_DEVICE11
                    || interface_id == crate::d3d12::ID3D12_DEVICE
                    || interface_id == crate::d3d12::IID_IUNKNOWN
                {
                    if write_pointer(memory, out, this).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.add_ref();
                    self.d3d12.note(function, 0);
                    Ok((0, GdkStatus::Success))
                } else {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    Ok((E_NOINTERFACE, GdkStatus::Success))
                }
            }
            "D3D12AddRef" => {
                let refs = self.d3d12.add_ref();
                self.d3d12.note(function, 0);
                Ok((u64::from(refs), GdkStatus::Success))
            }
            "D3D12Release" => {
                let refs = self.d3d12.release();
                if refs != 0 {
                    self.d3d12.note(function, 0);
                }
                Ok((u64::from(refs), GdkStatus::Success))
            }
            "D3D12GetNodeCount" => {
                self.d3d12.note(function, 0);
                Ok((1, GdkStatus::Success))
            }
            "D3D12GetDeviceRemovedReason" => {
                // The native fence is authoritative for asynchronous Metal failure. Refresh the
                // cached failure before answering so a completion handler that failed after the
                // last queue call is still visible to the guest.
                if self.d3d12.fence_device_failure.is_none() {
                    if let Some(error) = self
                        .d3d12
                        .fences
                        .values()
                        .find_map(|record| record.native.error())
                    {
                        self.d3d12.fence_device_failure = Some(error);
                    }
                }
                if self.d3d12.fence_device_failure.is_some() {
                    self.d3d12.note(function, E_FAIL as u32);
                    Ok((DXGI_ERROR_DEVICE_REMOVED, GdkStatus::Success))
                } else {
                    self.d3d12.note(function, 0);
                    Ok((0, GdkStatus::Success))
                }
            }
            "D3D12GetCustomHeapProperties" => {
                let out = arguments.first().copied().unwrap_or(0);
                let node = arguments.get(2).copied().unwrap_or(0) as u32;
                let kind = arguments.get(3).copied().unwrap_or(0) as u32;
                if out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                if !(1..=3).contains(&kind) {
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let cpu_pages = if kind == 1 { 1_u32 } else { 3_u32 };
                // `D3D12_HEAP_PROPERTIES` is five dwords (DirectX-Headers). The measured
                // D3D12.X table identifies slot 26 as desktop `GetCustomHeapProperties`; the
                // caller's hidden buffer is its `rsp+0xd0` scratch and it does not consume RAX.
                // Keeping the Win64 sret pointer in RAX is therefore harmless.
                let mut properties = [0_u8; 20];
                for (offset, value) in [4_u32, cpu_pages, 1_u32, node, node]
                    .into_iter()
                    .enumerate()
                {
                    properties[offset * 4..offset * 4 + 4].copy_from_slice(&value.to_le_bytes());
                }
                if memory.write(out, &properties).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.note(function, 0);
                // The console returns this aggregate through the hidden first argument.
                Ok((out, GdkStatus::Success))
            }
            "D3D12CreateCommittedResource" => {
                self.d3d12_create_committed_resource(memory, arguments)
            }
            "D3D12CheckFeatureSupport" => {
                let feature = arguments.get(1).copied().unwrap_or(u64::MAX) as u32;
                let data = arguments.get(2).copied().unwrap_or(0);
                let size = arguments.get(3).copied().unwrap_or(0) as u32;
                if data == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                // `NodeIndex` is an input field of D3D12_FEATURE_DATA_ARCHITECTURE; unlike the
                // other fields it must be preserved, not invented.
                let mut node_index = [0_u8; 4];
                if memory.read(data, &mut node_index).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let node_index = u32::from_le_bytes(node_index);
                let Some(info) = self
                    .d3d12
                    .info
                    .clone()
                    .or_else(|| self.d3d12.metal.as_ref().map(|metal| metal.info()))
                else {
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let (expected, values): (u32, [u32; 5]) = match feature {
                    1 => (
                        16,
                        [
                            node_index,
                            1,
                            u32::from(info.unified_memory),
                            u32::from(info.unified_memory),
                            0,
                        ],
                    ),
                    16 => (
                        20,
                        [
                            node_index,
                            1,
                            u32::from(info.unified_memory),
                            u32::from(info.unified_memory),
                            0,
                        ],
                    ),
                    _ => {
                        self.d3d12.note(function, E_INVALIDARG as u32);
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    }
                };
                if size != expected {
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let mut bytes = [0_u8; 20];
                for (offset, value) in values.into_iter().take((expected / 4) as usize).enumerate()
                {
                    bytes[offset * 4..offset * 4 + 4].copy_from_slice(&value.to_le_bytes());
                }
                if memory.write(data, &bytes[..expected as usize]).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CreateCommandQueue" => self.d3d12_create_command_queue(memory, arguments),
            "D3D12CreateCommandQueueX" => self.d3d12_create_command_queue_x(memory, arguments),
            "D3D12CreateFence" => self.d3d12_create_fence(memory, arguments),
            "D3D12CreateCommandAllocator" => self.d3d12_create_command_allocator(memory, arguments),
            "D3D12CreateCommandListX" => self.d3d12_create_command_list_x(memory, arguments),
            // Console frame clock (device slots 78..=81). Public sibling evidence names these
            // calls and their argument shapes; only the title's observed 33,333 us / period 3 /
            // null output and handle-block path is exercised by the real title so far.
            "D3D12SetFrameIntervalX" => {
                let Some(interval) = arguments
                    .get(2)
                    .copied()
                    .and_then(|value| u32::try_from(value).ok())
                else {
                    self.d3d12.last_frame_error =
                        Some("SetFrameIntervalX interval does not fit UINT32".to_owned());
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let Some(periodicity) = arguments
                    .get(3)
                    .copied()
                    .and_then(|value| u32::try_from(value).ok())
                else {
                    self.d3d12.last_frame_error =
                        Some("SetFrameIntervalX periodicity does not fit UINT32".to_owned());
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let hresult = self.d3d12.set_frame_interval(interval, periodicity);
                self.d3d12.note(function, hresult);
                Ok((u64::from(hresult), GdkStatus::Success))
            }
            "D3D12ScheduleFrameEventX" => {
                let Some(kind) = arguments
                    .get(1)
                    .copied()
                    .and_then(|value| u32::try_from(value).ok())
                else {
                    self.d3d12.last_frame_error =
                        Some("ScheduleFrameEventX event type does not fit UINT32".to_owned());
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let Some(offset_us) = arguments
                    .get(2)
                    .copied()
                    .and_then(|value| u32::try_from(value).ok())
                else {
                    self.d3d12.last_frame_error =
                        Some("ScheduleFrameEventX offset does not fit UINT32".to_owned());
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let handle_block = arguments.get(3).copied().unwrap_or(0);
                if handle_block != 0 {
                    if memory.read(handle_block, &mut [0_u8; 16]).is_err() {
                        self.d3d12.last_frame_error =
                            Some("ScheduleFrameEventX handle block is not readable".to_owned());
                        self.d3d12.note(function, E_INVALIDARG as u32);
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    }
                    let mut count = [0_u8; 4];
                    if memory.read(handle_block, &mut count).is_err() {
                        self.d3d12.note(function, E_INVALIDARG as u32);
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    }
                    if u32::from_le_bytes(count) != 0 {
                        self.d3d12.last_frame_error = Some(
                            "ScheduleFrameEventX ancillary handle signalling is not implemented"
                                .to_owned(),
                        );
                        self.d3d12.note(function, E_NOTIMPL as u32);
                        return Ok((E_NOTIMPL, GdkStatus::Success));
                    }
                }
                // Bit 0 removes the event from the clock. The title's observed call may leave
                // stale high bits in the fifth argument slot; only the low flag bit is defined.
                let unschedule = arguments.get(4).copied().unwrap_or(0) & 1 != 0;
                let hresult = self.d3d12.schedule_frame_event(kind, offset_us, unschedule);
                self.d3d12.note(function, hresult);
                Ok((u64::from(hresult), GdkStatus::Success))
            }
            "D3D12WaitFrameEventX" => {
                let Some(kind) = arguments
                    .get(1)
                    .copied()
                    .and_then(|value| u32::try_from(value).ok())
                else {
                    self.d3d12.last_frame_error =
                        Some("WaitFrameEventX event type does not fit UINT32".to_owned());
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let timeout_ms = arguments.get(2).copied().unwrap_or(0);
                if timeout_ms > u64::from(u32::MAX) {
                    self.d3d12.last_frame_error =
                        Some("WaitFrameEventX timeout does not fit UINT32".to_owned());
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let handle_block = arguments.get(3).copied().unwrap_or(0);
                if handle_block != 0 {
                    if memory.read(handle_block, &mut [0_u8; 16]).is_err() {
                        self.d3d12.last_frame_error =
                            Some("WaitFrameEventX handle block is not readable".to_owned());
                        self.d3d12.note(function, E_INVALIDARG as u32);
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    }
                    let mut count = [0_u8; 4];
                    if memory.read(handle_block, &mut count).is_err() {
                        self.d3d12.note(function, E_INVALIDARG as u32);
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    }
                    if u32::from_le_bytes(count) != 0 {
                        self.d3d12.last_frame_error = Some(
                            "WaitFrameEventX ancillary handle waits are not implemented".to_owned(),
                        );
                        self.d3d12.note(function, E_NOTIMPL as u32);
                        return Ok((E_NOTIMPL, GdkStatus::Success));
                    }
                }
                let flags = arguments
                    .get(4)
                    .copied()
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(0);
                let token_out = arguments.get(5).copied().unwrap_or(0);
                let (hresult, token) =
                    self.d3d12
                        .wait_frame_event(kind, flags, crate::windows::qpc());
                if let Some(token) = token {
                    if token_out != 0 && write_pointer(memory, token_out, token).is_err() {
                        self.d3d12.note(function, E_POINTER as u32);
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                }
                self.d3d12.note(function, hresult);
                Ok((u64::from(hresult), GdkStatus::Success))
            }
            "D3D12GetFrameStatisticsX" => {
                let token = arguments.get(1).copied().unwrap_or(0);
                let count_pointer = arguments.get(3).copied().unwrap_or(0);
                let stats_pointer = arguments.get(4).copied().unwrap_or(0);
                if count_pointer == 0 || stats_pointer == 0 {
                    self.d3d12.last_frame_error = Some(
                        "GetFrameStatisticsX requires non-null count and statistics pointers"
                            .to_owned(),
                    );
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let mut raw_count = [0_u8; 4];
                if memory.read(count_pointer, &mut raw_count).is_err() {
                    self.d3d12.note(function, E_POINTER as u32);
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let requested = u32::from_le_bytes(raw_count);
                let statistics = match self.d3d12.frame_statistics(token) {
                    Ok(statistics) => statistics,
                    Err(_) => {
                        self.d3d12.note(function, E_FAIL as u32);
                        return Ok((E_FAIL, GdkStatus::Success));
                    }
                };
                let written = if requested == 0 { 0_u32 } else { 1_u32 };
                if write_pointer(memory, count_pointer, u64::from(written)).is_err() {
                    self.d3d12.note(function, E_POINTER as u32);
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                if written == 1 {
                    let mut record = [0_u8; FRAME_STATISTICS_RECORD_BYTES];
                    record[0..4].copy_from_slice(&statistics.kind.to_le_bytes());
                    record[0x10..0x18]
                        .copy_from_slice(&(statistics.origin_qpc as i64).to_le_bytes());
                    record[0x18..0x20].copy_from_slice(&(statistics.flip_qpc as i64).to_le_bytes());
                    if memory.write(stats_pointer, &record).is_err() {
                        self.d3d12.note(function, E_POINTER as u32);
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12DeviceUnsupported" => {
                if let Some(slot) = self.d3d12.pending_device_unsupported_slot.take() {
                    self.d3d12.note_unsupported(slot, E_NOTIMPL as u32);
                } else {
                    self.d3d12.note(function, E_NOTIMPL as u32);
                }
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
            "D3D12DeviceSlot49" => {
                self.d3d12.note_unsupported(49, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
            _ => {
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
        }
    }

    /// Dispatches one method on a live guest `ID3D12CommandAllocator`. The allocator has no
    /// native allocation of its own; Reset is refused while an associated command list is open.
    #[cfg(target_os = "macos")]
    fn d3d12_allocator_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let this = arguments.first().copied().unwrap_or(0);
        if self.d3d12.allocator(this).is_none() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        match function {
            "D3D12CommandAllocatorQueryInterface" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface != Some(crate::d3d12::ID3D12_COMMAND_ALLOCATOR)
                    && interface != Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    return Ok((E_NOINTERFACE, GdkStatus::Success));
                }
                if write_pointer(memory, out, this).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let record = self.d3d12.allocator_mut(this).expect("checked allocator");
                record.external_refs = record.external_refs.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandAllocatorAddRef" => {
                let refs = {
                    let record = self.d3d12.allocator_mut(this).expect("checked allocator");
                    record.external_refs = record.external_refs.saturating_add(1);
                    record.external_refs.saturating_add(record.list_refs)
                };
                self.d3d12.note(function, 0);
                Ok((u64::from(refs), GdkStatus::Success))
            }
            "D3D12CommandAllocatorRelease" => {
                self.d3d12.allocator_release_calls =
                    self.d3d12.allocator_release_calls.saturating_add(1);
                let external_refs = self
                    .d3d12
                    .allocator(this)
                    .expect("checked allocator")
                    .external_refs;
                if external_refs == 0 {
                    // A COM over-release must not consume a reference held by a list. The object
                    // stays alive so every stored list handle still resolves.
                    let list_refs = self
                        .d3d12
                        .allocator(this)
                        .expect("checked allocator")
                        .list_refs;
                    self.d3d12.note_allocator_error(format!(
                        "allocator release refused: no external reference remains; {list_refs} list reference(s) still hold it"
                    ));
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let (external_refs, list_refs) = {
                    let record = self.d3d12.allocator_mut(this).expect("checked allocator");
                    record.external_refs = record.external_refs.saturating_sub(1);
                    (record.external_refs, record.list_refs)
                };
                if external_refs == 0 && list_refs == 0 {
                    self.d3d12.take_allocator(this).expect("checked allocator");
                    self.d3d12.release();
                }
                self.d3d12.note(function, 0);
                Ok((
                    u64::from(external_refs.saturating_add(list_refs)),
                    GdkStatus::Success,
                ))
            }
            "D3D12CommandAllocatorSetName" => {
                // A name is metadata; this runtime does not expose it through another API.
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandAllocatorGetDevice" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface != Some(crate::d3d12::ID3D12_DEVICE11)
                    && interface != Some(crate::d3d12::ID3D12_DEVICE)
                    && interface != Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    return Ok((E_NOINTERFACE, GdkStatus::Success));
                }
                let device = self.d3d12.object.unwrap_or(0);
                if write_pointer(memory, out, device).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.add_ref();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandAllocatorReset" => {
                let open_lists = self
                    .d3d12
                    .allocator(this)
                    .expect("checked allocator")
                    .open_lists;
                if open_lists != 0 {
                    self.d3d12.note_allocator_error(format!(
                        "allocator Reset refused: {open_lists} command list(s) are still open"
                    ));
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let record = self.d3d12.allocator_mut(this).expect("checked allocator");
                record.generation = record.generation.wrapping_add(1);
                self.d3d12.allocator_resets = self.d3d12.allocator_resets.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            // Private-data storage is not part of the observed title path. Refuse it explicitly
            // rather than returning success while silently discarding data.
            "D3D12CommandAllocatorGetPrivateData"
            | "D3D12CommandAllocatorSetPrivateData"
            | "D3D12CommandAllocatorSetPrivateDataInterface" => {
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
            _ => {
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
        }
    }

    /// Records one unsupported command-list call in bounded guest-object metadata. It is not a
    /// claim that the command executed: the first call with no Metal lowering is reported as
    /// E_NOTIMPL, and the title can decide whether to continue.
    #[cfg(target_os = "macos")]
    fn record_command_list_call(&mut self, this: u64, function: &str, arguments: &[u64]) {
        const MAX_RECORDED_COMMANDS: usize = 64;
        let recorded = arguments.to_vec();
        if let Some(record) = self.d3d12.command_list_mut(this) {
            if record.commands.len() < MAX_RECORDED_COMMANDS {
                record.commands.push(crate::d3d12::RecordedCommand {
                    method: function.to_owned(),
                    arguments: recorded,
                });
            } else {
                record.dropped_commands = record.dropped_commands.saturating_add(1);
            }
            self.d3d12.command_list_calls = self.d3d12.command_list_calls.saturating_add(1);
            self.d3d12.unsupported_command_calls =
                self.d3d12.unsupported_command_calls.saturating_add(1);
            self.d3d12.last_unsupported_command = Some(format!("{function} args={:x?}", arguments));
        }
    }

    /// Dispatches one method on a live console command list. Only the observed lifecycle is
    /// implemented; command slots without a verified Metal lowering are recorded and refused.
    #[cfg(target_os = "macos")]
    fn d3d12_command_list_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let this = arguments.first().copied().unwrap_or(0);
        if self.d3d12.command_list(this).is_none() {
            if function == "D3D12CommandListUnsupported" {
                self.d3d12.pending_command_list_unsupported_slot.take();
            }
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        match function {
            "D3D12CommandListQueryInterface" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                let list_is_copy = self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .list_type
                    == 3;
                let interface_allowed = interface == Some(crate::d3d12::ID3D12_COMMAND_LIST_X)
                    || interface == Some(crate::d3d12::ID3D12_GRAPHICS_COMMAND_LIST)
                    || interface == Some(crate::d3d12::IID_IUNKNOWN)
                    || (interface == Some(crate::d3d12::ID3D12_DMA_COMMAND_LIST) && list_is_copy);
                if !interface_allowed {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    return Ok((E_NOINTERFACE, GdkStatus::Success));
                }
                if write_pointer(memory, out, this).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let record = self
                    .d3d12
                    .command_list_mut(this)
                    .expect("checked command list");
                record.refs = record.refs.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListAddRef" => {
                let refs = {
                    let record = self
                        .d3d12
                        .command_list_mut(this)
                        .expect("checked command list");
                    record.refs = record.refs.saturating_add(1);
                    record.refs
                };
                self.d3d12.note(function, 0);
                Ok((u64::from(refs), GdkStatus::Success))
            }
            "D3D12CommandListRelease" => {
                self.d3d12.command_list_release_calls =
                    self.d3d12.command_list_release_calls.saturating_add(1);
                let (refs, allocator, was_open) = {
                    let record = self.d3d12.command_list(this).expect("checked command list");
                    (record.refs, record.allocator, !record.closed)
                };
                if refs > 1 {
                    self.d3d12
                        .command_list_mut(this)
                        .expect("checked command list")
                        .refs = refs - 1;
                    self.d3d12.note(function, 0);
                    return Ok((u64::from(refs - 1), GdkStatus::Success));
                }
                let record = self
                    .d3d12
                    .take_command_list(this)
                    .expect("checked command list");
                drop(record);
                let allocator_released = {
                    let Some(allocator_record) = self.d3d12.allocator_mut(allocator) else {
                        return Ok((E_FAIL, GdkStatus::Success));
                    };
                    if was_open {
                        allocator_record.open_lists = allocator_record.open_lists.saturating_sub(1);
                    }
                    allocator_record.list_refs = allocator_record.list_refs.saturating_sub(1);
                    allocator_record.external_refs == 0 && allocator_record.list_refs == 0
                };
                if allocator_released {
                    self.d3d12
                        .take_allocator(allocator)
                        .expect("checked allocator");
                    self.d3d12.release();
                }
                self.d3d12.release();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListSetName" => {
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListGetDevice" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface != Some(crate::d3d12::ID3D12_DEVICE11)
                    && interface != Some(crate::d3d12::ID3D12_DEVICE)
                    && interface != Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    return Ok((E_NOINTERFACE, GdkStatus::Success));
                }
                let device = self.d3d12.object.unwrap_or(0);
                if write_pointer(memory, out, device).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.add_ref();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListGetType" => {
                let list_type = self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .list_type;
                self.d3d12.note(function, 0);
                Ok((u64::from(list_type), GdkStatus::Success))
            }
            "D3D12CommandListClose" => {
                if self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .closed
                {
                    self.d3d12.note_command_list_error(
                        "command-list Close was called on an already closed list".to_owned(),
                    );
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let allocator = self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .allocator;
                let Some(allocator_record) = self.d3d12.allocator_mut(allocator) else {
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                };
                allocator_record.open_lists = allocator_record.open_lists.saturating_sub(1);
                let record = self
                    .d3d12
                    .command_list_mut(this)
                    .expect("checked command list");
                record.closed = true;
                self.d3d12.command_list_closes = self.d3d12.command_list_closes.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListReset" => {
                if !self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .closed
                {
                    self.d3d12.note_command_list_error(
                        "command list Reset requires a closed list".to_owned(),
                    );
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let allocator = arguments.get(1).copied().unwrap_or(0);
                let initial_state = arguments.get(2).copied().unwrap_or(0);
                if initial_state != 0 {
                    self.d3d12.note_command_list_error(
                        "a non-null initial pipeline state is not implemented; no PSO is fabricated"
                            .to_owned(),
                    );
                    self.d3d12.note(function, E_NOTIMPL as u32);
                    return Ok((E_NOTIMPL, GdkStatus::Success));
                }
                let Some(allocator_record) = self.d3d12.allocator(allocator) else {
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let allocator_type = allocator_record.list_type;
                let list_type = self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .list_type;
                if allocator_type != list_type {
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                if allocator_record.open_lists != 0 {
                    self.d3d12.note_command_list_error(format!(
                        "command-list Reset target allocator has {} recording command list(s)",
                        allocator_record.open_lists
                    ));
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let old_allocator = self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .allocator;
                let old_released = if old_allocator != allocator {
                    let released = if let Some(old) = self.d3d12.allocator_mut(old_allocator) {
                        old.list_refs = old.list_refs.saturating_sub(1);
                        old.external_refs == 0 && old.list_refs == 0
                    } else {
                        false
                    };
                    if let Some(new) = self.d3d12.allocator_mut(allocator) {
                        new.list_refs = new.list_refs.saturating_add(1);
                    }
                    released
                } else {
                    false
                };
                if old_released {
                    self.d3d12
                        .take_allocator(old_allocator)
                        .expect("checked old allocator");
                    self.d3d12.release();
                }
                if let Some(new) = self.d3d12.allocator_mut(allocator) {
                    new.open_lists = new.open_lists.saturating_add(1);
                }
                let new_generation = self
                    .d3d12
                    .allocator(allocator)
                    .expect("checked target allocator")
                    .generation;
                let record = self
                    .d3d12
                    .command_list_mut(this)
                    .expect("checked command list");
                record.allocator = allocator;
                record.allocator_generation = new_generation;
                record.closed = false;
                record.commands.clear();
                record.operations.clear();
                record.dropped_commands = 0;
                self.d3d12.command_list_resets = self.d3d12.command_list_resets.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListClearState" => {
                if self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .closed
                {
                    self.d3d12.note_command_list_error(
                        "ClearState was called after Close; no command was recorded".to_owned(),
                    );
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                // No pipeline, descriptor or viewport state is retained yet, so resetting the
                // command-list state is complete without creating GPU work.
                self.d3d12.command_list_calls = self.d3d12.command_list_calls.saturating_add(1);
                self.d3d12.supported_command_calls =
                    self.d3d12.supported_command_calls.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListResourceBarrier" => {
                const MAX_BARRIERS_PER_CALL: usize = D3D12_MAX_COMMAND_LIST_OPERATIONS;
                const MAX_OPERATIONS: usize = D3D12_MAX_COMMAND_LIST_OPERATIONS;
                if self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .closed
                {
                    self.d3d12.note_command_list_error(
                        "ResourceBarrier was called after Close; no barrier was recorded"
                            .to_owned(),
                    );
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let raw_count = arguments.get(1).copied().unwrap_or(0);
                let pointer = arguments.get(2).copied().unwrap_or(0);
                let count = usize::try_from(raw_count).unwrap_or(usize::MAX);
                if count > MAX_BARRIERS_PER_CALL {
                    self.d3d12.note_command_list_error(format!(
                        "ResourceBarrier count {raw_count} exceeds the bounded {MAX_BARRIERS_PER_CALL}-barrier limit"
                    ));
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let mut barriers = Vec::with_capacity(count);
                if count != 0 {
                    if pointer == 0 {
                        self.d3d12.note_command_list_error(
                            "ResourceBarrier received a null barrier array".to_owned(),
                        );
                        self.d3d12.note(function, E_INVALIDARG as u32);
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    }
                    let bytes_len = count * crate::d3d12::RESOURCE_BARRIER_BYTES;
                    let mut raw = vec![0_u8; bytes_len];
                    if memory.read(pointer, &mut raw).is_err() {
                        self.d3d12.note_command_list_error(
                            "ResourceBarrier array is not readable".to_owned(),
                        );
                        self.d3d12.note(function, E_POINTER as u32);
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    for raw_barrier in raw
                        .as_chunks::<{ crate::d3d12::RESOURCE_BARRIER_BYTES }>()
                        .0
                    {
                        let barrier = match crate::d3d12::ResourceBarrier::parse(raw_barrier) {
                            Ok(barrier) => barrier,
                            Err(message) => {
                                self.d3d12.note_command_list_error(format!(
                                    "ResourceBarrier failed: {message}"
                                ));
                                self.d3d12.note(function, E_INVALIDARG as u32);
                                return Ok((E_INVALIDARG, GdkStatus::Success));
                            }
                        };
                        let missing = match barrier {
                            crate::d3d12::ResourceBarrier::Transition { resource, .. } => {
                                (self.d3d12.resource(resource).is_none()).then_some(resource)
                            }
                            crate::d3d12::ResourceBarrier::Aliasing { before, after } => {
                                [before, after].into_iter().find(|handle| {
                                    *handle != 0 && self.d3d12.resource(*handle).is_none()
                                })
                            }
                            crate::d3d12::ResourceBarrier::Uav { resource } => (resource != 0
                                && self.d3d12.resource(resource).is_none())
                            .then_some(resource),
                        };
                        if let Some(handle) = missing {
                            self.d3d12.note_command_list_error(format!(
                                "ResourceBarrier references non-live resource handle 0x{handle:x}"
                            ));
                            self.d3d12.note(function, E_INVALIDARG as u32);
                            return Ok((E_INVALIDARG, GdkStatus::Success));
                        }
                        barriers.push(barrier);
                    }
                }
                let existing = self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .operations
                    .len();
                if existing.saturating_add(barriers.len()) > MAX_OPERATIONS {
                    self.d3d12.note_command_list_error(format!(
                        "ResourceBarrier exceeds the bounded {MAX_OPERATIONS}-operation command-list limit"
                    ));
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let record = self
                    .d3d12
                    .command_list_mut(this)
                    .expect("checked command list");
                record.operations.extend(
                    barriers
                        .iter()
                        .copied()
                        .map(crate::d3d12::CommandOp::Barrier),
                );
                self.d3d12.command_list_calls = self.d3d12.command_list_calls.saturating_add(1);
                self.d3d12.supported_command_calls =
                    self.d3d12.supported_command_calls.saturating_add(1);
                self.d3d12.barriers_recorded = self
                    .d3d12
                    .barriers_recorded
                    .saturating_add(barriers.len() as u64);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListCopyBufferRegion" => {
                const MAX_OPERATIONS: usize = D3D12_MAX_COMMAND_LIST_OPERATIONS;
                if self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .closed
                {
                    self.d3d12.note_command_list_error(
                        "CopyBufferRegion was called after Close; no copy was recorded".to_owned(),
                    );
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let destination = arguments.get(1).copied().unwrap_or(0);
                let destination_offset = arguments.get(2).copied().unwrap_or(0);
                let source = arguments.get(3).copied().unwrap_or(0);
                let source_offset = arguments.get(4).copied().unwrap_or(0);
                let bytes = arguments.get(5).copied().unwrap_or(0);
                let destination_len = self
                    .d3d12
                    .resource(destination)
                    .and_then(ResourceRecord::buffer)
                    .map(MetalBuffer::len);
                let source_len = self
                    .d3d12
                    .resource(source)
                    .and_then(ResourceRecord::buffer)
                    .map(MetalBuffer::len);
                let (Some(destination_len), Some(source_len)) = (destination_len, source_len)
                else {
                    self.d3d12.note_command_list_error(
                        "CopyBufferRegion requires two live buffer resources".to_owned(),
                    );
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                if bytes == 0 {
                    self.d3d12.note_command_list_error(
                        "CopyBufferRegion cannot copy zero bytes".to_owned(),
                    );
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let destination_end = destination_offset.checked_add(bytes);
                let source_end = source_offset.checked_add(bytes);
                if destination_end.is_none_or(|end| end > destination_len)
                    || source_end.is_none_or(|end| end > source_len)
                {
                    self.d3d12.note_command_list_error(format!(
                        "CopyBufferRegion range is outside the {destination_len}-byte destination or {source_len}-byte source buffer"
                    ));
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let existing = self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .operations
                    .len();
                if existing >= MAX_OPERATIONS {
                    self.d3d12.note_command_list_error(format!(
                        "CopyBufferRegion exceeds the bounded {MAX_OPERATIONS}-operation command-list limit"
                    ));
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                self.d3d12
                    .command_list_mut(this)
                    .expect("checked command list")
                    .operations
                    .push(crate::d3d12::CommandOp::CopyBufferRegion {
                        destination,
                        destination_offset,
                        source,
                        source_offset,
                        bytes,
                    });
                self.d3d12.command_list_calls = self.d3d12.command_list_calls.saturating_add(1);
                self.d3d12.supported_command_calls =
                    self.d3d12.supported_command_calls.saturating_add(1);
                self.d3d12.copy_commands_recorded =
                    self.d3d12.copy_commands_recorded.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListCopyResource" => {
                const MAX_OPERATIONS: usize = D3D12_MAX_COMMAND_LIST_OPERATIONS;
                if self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .closed
                {
                    self.d3d12.note_command_list_error(
                        "CopyResource was called after Close; no copy was recorded".to_owned(),
                    );
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let destination = arguments.get(1).copied().unwrap_or(0);
                let source = arguments.get(2).copied().unwrap_or(0);
                let (Some(destination_record), Some(source_record)) = (
                    self.d3d12.resource(destination),
                    self.d3d12.resource(source),
                ) else {
                    self.d3d12.note_command_list_error(
                        "CopyResource requires two live resources".to_owned(),
                    );
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let (Some(destination_len), Some(source_len)) = (
                    destination_record.buffer().map(MetalBuffer::len),
                    source_record.buffer().map(MetalBuffer::len),
                ) else {
                    // Texture blit lowering is not implemented; keep the call as a bounded
                    // unsupported diagnostic so submission refuses it instead of dropping it.
                    self.record_command_list_call(this, function, arguments);
                    self.d3d12.note_command_list_error(
                        "CopyResource texture lowering is not implemented".to_owned(),
                    );
                    self.d3d12.note(function, E_NOTIMPL as u32);
                    return Ok((E_NOTIMPL, GdkStatus::Success));
                };
                if destination_len != source_len {
                    self.d3d12.note_command_list_error(format!(
                        "CopyResource needs equal buffer sizes, got {destination_len} and {source_len}"
                    ));
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let existing = self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .operations
                    .len();
                if existing >= MAX_OPERATIONS {
                    self.d3d12.note_command_list_error(format!(
                        "CopyResource exceeds the bounded {MAX_OPERATIONS}-operation command-list limit"
                    ));
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                self.d3d12
                    .command_list_mut(this)
                    .expect("checked command list")
                    .operations
                    .push(crate::d3d12::CommandOp::CopyResource {
                        destination,
                        source,
                    });
                self.d3d12.command_list_calls = self.d3d12.command_list_calls.saturating_add(1);
                self.d3d12.supported_command_calls =
                    self.d3d12.supported_command_calls.saturating_add(1);
                self.d3d12.copy_commands_recorded =
                    self.d3d12.copy_commands_recorded.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandListSlot131"
            | "D3D12CommandListSlot132"
            | "D3D12CommandListUnsupported" => {
                let method = if function == "D3D12CommandListUnsupported" {
                    self.d3d12
                        .pending_command_list_unsupported_slot
                        .take()
                        .map(|slot| format!("D3D12CommandListSlot{slot}"))
                        .unwrap_or_else(|| function.to_owned())
                } else {
                    function.to_owned()
                };
                if self
                    .d3d12
                    .command_list(this)
                    .expect("checked command list")
                    .closed
                {
                    self.d3d12.note_command_list_error(format!(
                        "{method} was called after Close; no command was recorded"
                    ));
                    self.d3d12.note(&method, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                self.record_command_list_call(this, &method, arguments);
                self.d3d12.note_command_list_error(format!(
                    "{method} has no verified Metal lowering; no GPU work was submitted"
                ));
                self.d3d12.note(&method, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
            // Private data is not part of the observed lifecycle. It is refused explicitly rather
            // than being accepted with silently discarded state.
            "D3D12CommandListGetPrivateData"
            | "D3D12CommandListSetPrivateData"
            | "D3D12CommandListSetPrivateDataInterface" => {
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
            _ => {
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
        }
    }

    /// Dispatches one method on a guest `ID3D12Resource` object. A resource handle is accepted
    /// only while the same object is present in the live table; the vtable token alone cannot
    /// resurrect a released handle.
    #[cfg(target_os = "macos")]
    fn d3d12_resource_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let this = arguments.first().copied().unwrap_or(0);
        if self.d3d12.resource(this).is_none() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        match function {
            "D3D12ResourceQueryInterface" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface == Some(crate::d3d12::ID3D12_RESOURCE)
                    || interface == Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, this).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    let record = self.d3d12.resource_mut(this).expect("checked resource");
                    record.refs = record.refs.saturating_add(1);
                    self.d3d12.note(function, 0);
                    Ok((0, GdkStatus::Success))
                } else {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    Ok((E_NOINTERFACE, GdkStatus::Success))
                }
            }
            "D3D12ResourceAddRef" => {
                let refs = {
                    let record = self.d3d12.resource_mut(this).expect("checked resource");
                    record.refs = record.refs.saturating_add(1);
                    record.refs
                };
                self.d3d12.note(function, 0);
                Ok((u64::from(refs), GdkStatus::Success))
            }
            "D3D12ResourceRelease" => {
                let refs = self.d3d12.resource(this).expect("checked resource").refs;
                if refs > 1 {
                    self.d3d12
                        .resource_mut(this)
                        .expect("checked resource")
                        .refs = refs - 1;
                    self.d3d12.note(function, 0);
                    return Ok((u64::from(refs - 1), GdkStatus::Success));
                }
                let pending: u64 = self
                    .d3d12
                    .queues
                    .values()
                    .map(|queue| queue.native.pending_submissions())
                    .sum();
                if pending != 0 {
                    self.d3d12.note_resource_error(format!(
                        "resource release deferred: {pending} asynchronous Metal fence command buffer(s) are still outstanding"
                    ));
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let record = self.d3d12.take_resource(this).expect("checked resource");
                let mapped = record.mapped;
                if let Some(backing) = mapped {
                    let _ = self.virtual_free(&[backing, 0, 0]);
                }
                if mapped.is_none() {
                    self.d3d12.keep_resource(record);
                } else {
                    drop(record);
                }
                self.d3d12.release();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12ResourceSetName" => {
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12ResourceGetDevice" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface != Some(crate::d3d12::ID3D12_DEVICE11)
                    && interface != Some(crate::d3d12::ID3D12_DEVICE)
                    && interface != Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    return Ok((E_NOINTERFACE, GdkStatus::Success));
                }
                let device = self.d3d12.object.unwrap_or(0);
                if write_pointer(memory, out, device).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.add_ref();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12ResourceMap" => {
                let subresource = arguments.get(1).copied().unwrap_or(0);
                let data_out = arguments.get(3).copied().unwrap_or(0);
                if data_out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                if subresource != 0 {
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let (len, heap_kind, shared, existing) = {
                    let record = self.d3d12.resource(this).expect("checked resource");
                    let Some(buffer) = record.buffer() else {
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    };
                    (
                        buffer.len(),
                        record.heap.kind,
                        buffer.is_shared(),
                        record.mapped,
                    )
                };
                if !shared || existing.is_some() || len == 0 {
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let (backing, status) = self.virtual_alloc(memory, &[0, len])?;
                if !status.is_success() {
                    return Ok((E_OUTOFMEMORY, GdkStatus::Success));
                }
                if heap_kind == 3 {
                    let contents = self
                        .d3d12
                        .resource(this)
                        .and_then(ResourceRecord::buffer)
                        .and_then(|buffer| buffer.contents());
                    if let Some(contents) = contents {
                        let bytes = unsafe {
                            std::slice::from_raw_parts(contents.cast::<u8>(), len as usize)
                        };
                        if memory.write(backing, bytes).is_err() {
                            let _ = self.virtual_free(&[backing, 0, 0]);
                            return Ok((E_POINTER, GdkStatus::Success));
                        }
                    }
                }
                self.d3d12
                    .resource_mut(this)
                    .expect("checked resource")
                    .mapped = Some(backing);
                if write_pointer(memory, data_out, backing).is_err() {
                    self.d3d12
                        .resource_mut(this)
                        .expect("checked resource")
                        .mapped = None;
                    let _ = self.virtual_free(&[backing, 0, 0]);
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12ResourceUnmap" => {
                let (backing, len, contents, heap_kind) = {
                    let record = self.d3d12.resource(this).expect("checked resource");
                    let Some(backing) = record.mapped else {
                        return Ok((0, GdkStatus::Success));
                    };
                    let Some(buffer) = record.buffer() else {
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    };
                    (backing, buffer.len(), buffer.contents(), record.heap.kind)
                };
                if heap_kind != 3 {
                    let Some(contents) = contents else {
                        self.d3d12
                            .resource_mut(this)
                            .expect("checked resource")
                            .mapped = None;
                        let _ = self.virtual_free(&[backing, 0, 0]);
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    };
                    let mut bytes = vec![0_u8; len as usize];
                    if memory.read(backing, &mut bytes).is_err() {
                        self.d3d12
                            .resource_mut(this)
                            .expect("checked resource")
                            .mapped = None;
                        let _ = self.virtual_free(&[backing, 0, 0]);
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            bytes.as_ptr(),
                            contents.cast::<u8>(),
                            bytes.len(),
                        );
                    }
                }
                self.d3d12
                    .resource_mut(this)
                    .expect("checked resource")
                    .mapped = None;
                let _ = self.virtual_free(&[backing, 0, 0]);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12ResourceGetDesc" => {
                let out = arguments.get(1).copied().unwrap_or(0);
                if out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let bytes = self
                    .d3d12
                    .resource(this)
                    .expect("checked resource")
                    .desc
                    .to_bytes();
                if memory.write(out, &bytes).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12ResourceGetGPUVirtualAddress" => {
                let address = self
                    .d3d12
                    .resource(this)
                    .expect("checked resource")
                    .buffer()
                    .map_or(0, MetalBuffer::gpu_address);
                self.d3d12.note(function, 0);
                Ok((address, GdkStatus::Success))
            }
            "D3D12ResourceGetHeapProperties" => {
                let out = arguments.get(1).copied().unwrap_or(0);
                let flags = arguments.get(2).copied().unwrap_or(0);
                if out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let bytes = self
                    .d3d12
                    .resource(this)
                    .expect("checked resource")
                    .heap
                    .to_bytes();
                if memory.write(out, &bytes).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                if flags != 0 && write_pointer(memory, flags, 0).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12ResourceWriteToSubresource" | "D3D12ResourceReadFromSubresource" => {
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
            _ => Ok((E_NOTIMPL, GdkStatus::Success)),
        }
    }

    /// Dispatches one method on a live guest `ID3D12CommandQueue`. Queue membership is checked
    /// before the vtable token is trusted, so a released handle cannot be resurrected.
    #[cfg(target_os = "macos")]
    fn d3d12_queue_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        // The console GetDesc ABI uses a hidden return pointer: (out, this), and returns that
        // pointer in RAX. Accept both that order and the desktop-style (this, out) host call
        // used by diagnostics.
        let console_get_desc = function == "D3D12CommandQueueGetDesc"
            && arguments
                .first()
                .is_some_and(|handle| self.d3d12.queue(*handle).is_none())
            && arguments
                .get(1)
                .is_some_and(|handle| self.d3d12.queue(*handle).is_some());
        let this = if console_get_desc {
            arguments[1]
        } else {
            arguments.first().copied().unwrap_or(0)
        };
        if self.d3d12.queue(this).is_none() {
            if function == "D3D12CommandQueueUnsupported" {
                self.d3d12.pending_queue_unsupported_slot.take();
            }
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        match function {
            "D3D12CommandQueueQueryInterface" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface == Some(crate::d3d12::ID3D12_COMMAND_QUEUE)
                    || interface == Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, this).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    let record = self.d3d12.queue_mut(this).expect("checked queue");
                    record.refs = record.refs.saturating_add(1);
                    self.d3d12.note(function, 0);
                    Ok((0, GdkStatus::Success))
                } else {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    Ok((E_NOINTERFACE, GdkStatus::Success))
                }
            }
            "D3D12CommandQueueAddRef" => {
                let refs = {
                    let record = self.d3d12.queue_mut(this).expect("checked queue");
                    record.refs = record.refs.saturating_add(1);
                    record.refs
                };
                self.d3d12.note(function, 0);
                Ok((u64::from(refs), GdkStatus::Success))
            }
            "D3D12CommandQueueRelease" => {
                let refs = self.d3d12.queue(this).expect("checked queue").refs;
                if refs > 1 {
                    self.d3d12.queue_mut(this).expect("checked queue").refs = refs - 1;
                    self.d3d12.note(function, 0);
                    return Ok((u64::from(refs - 1), GdkStatus::Success));
                }
                let pending = self
                    .d3d12
                    .queue(this)
                    .expect("checked queue")
                    .native
                    .pending_submissions();
                if pending != 0 {
                    // The queue's native completion handler retains the native queue, but dropping
                    // the guest record would also remove the only resource-lifetime guard while
                    // Metal wait/signal work is still in flight. Keep the object alive until it
                    // drains, matching the resource-release guard.
                    self.d3d12.last_queue_error = Some(format!(
                        "queue release refused: {pending} asynchronous Metal fence command buffer(s) are still outstanding"
                    ));
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let record = self.d3d12.take_queue(this).expect("checked queue");
                drop(record);
                self.d3d12.release();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandQueueSetName" => {
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandQueueSignal" | "D3D12CommandQueueSignalX" | "D3D12CommandQueueWait" => {
                if self.d3d12.queue(this).expect("checked queue").suspended {
                    self.d3d12.last_queue_error = Some(format!(
                        "{function} refused: queue is suspended by SuspendX; call ResumeX first"
                    ));
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let fence_handle = arguments.get(1).copied().unwrap_or(0);
                let value = arguments.get(2).copied().unwrap_or(0);
                let Some(fence) = self.d3d12.fence(fence_handle) else {
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                let native_fence = Arc::clone(&fence.native);
                let queue_type = self
                    .d3d12
                    .queue(this)
                    .expect("checked queue")
                    .desc
                    .list_type;
                let native_queue =
                    Arc::clone(&self.d3d12.queue(this).expect("checked queue").native);
                let is_signal = matches!(
                    function,
                    "D3D12CommandQueueSignal" | "D3D12CommandQueueSignalX"
                );
                let result = if is_signal {
                    native_queue.signal_fence(&native_fence, value)
                } else {
                    native_queue.wait_fence(&native_fence, value)
                };
                match result {
                    Ok(submission) => {
                        if is_signal {
                            self.d3d12.fence_queue_signals =
                                self.d3d12.fence_queue_signals.saturating_add(1);
                        } else {
                            self.d3d12.fence_queue_waits =
                                self.d3d12.fence_queue_waits.saturating_add(1);
                        }
                        if submission.committed {
                            if let Some(record) = self.d3d12.queue_mut(this) {
                                record.submissions = record.submissions.saturating_add(1);
                                record.last_submission = Some(submission);
                            }
                            self.d3d12.queue_submissions =
                                self.d3d12.queue_submissions.saturating_add(1);
                        }
                        let completed = native_fence.completed_value();
                        self.d3d12.last_queue_type = Some(queue_type);
                        self.d3d12.last_queue_submission = Some(submission.label().to_owned());
                        self.d3d12.last_fence_value = Some(completed);
                        self.d3d12.last_queue_error = None;
                        self.d3d12.note(function, 0);
                        Ok((0, GdkStatus::Success))
                    }
                    Err(error) => {
                        let message = error.to_string();
                        let native_failure = native_fence.error().is_some();
                        if native_failure {
                            self.d3d12.fence_device_failure = Some(message.clone());
                        }
                        self.d3d12.last_queue_error = Some(message.clone());
                        self.d3d12.note_fence_error(message);
                        let hresult = if native_failure { E_FAIL } else { E_INVALIDARG };
                        self.d3d12.note(function, hresult as u32);
                        Ok((hresult, GdkStatus::Success))
                    }
                }
            }
            "D3D12CommandQueueGetDevice" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface != Some(crate::d3d12::ID3D12_DEVICE11)
                    && interface != Some(crate::d3d12::ID3D12_DEVICE)
                    && interface != Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    return Ok((E_NOINTERFACE, GdkStatus::Success));
                }
                let device = self.d3d12.object.unwrap_or(0);
                if write_pointer(memory, out, device).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.add_ref();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandQueueExecuteCommandLists" | "D3D12CommandQueueExecuteCommandListsX" => {
                let raw_count = arguments.get(1).copied().unwrap_or(0);
                let lists = arguments.get(2).copied().unwrap_or(0);
                // ExecuteCommandListsX carries a frame token at argument 3 and flags at argument
                // 4. They are recorded on the queue as submission metadata; this runtime has no
                // swap-chain association and does not fabricate a frame.
                let xbox_submission = if function == "D3D12CommandQueueExecuteCommandListsX" {
                    Some((
                        arguments.get(3).copied().unwrap_or(0),
                        arguments.get(4).copied().unwrap_or(0),
                    ))
                } else {
                    None
                };
                self.d3d12_queue_execute_command_lists(
                    memory,
                    function,
                    this,
                    raw_count,
                    lists,
                    xbox_submission,
                )
            }
            "D3D12CommandQueueGetDesc" => {
                let out = if arguments.first().copied() == Some(this) {
                    arguments.get(1).copied().unwrap_or(0)
                } else {
                    arguments.first().copied().unwrap_or(0)
                };
                if out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let bytes = self
                    .d3d12
                    .queue(this)
                    .expect("checked queue")
                    .desc
                    .to_bytes();
                if memory.write(out, &bytes).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.note(function, 0);
                Ok((if console_get_desc { out } else { 0 }, GdkStatus::Success))
            }
            "D3D12CommandQueueGetTimestampFrequency" => {
                let out = arguments.get(1).copied().unwrap_or(0);
                if out == 0 {
                    self.d3d12.note(function, E_POINTER as u32);
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                if write_pointer(memory, out, crate::windows::QPC_TICKS_PER_SECOND).is_err() {
                    self.d3d12.note(function, E_POINTER as u32);
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandQueueGetClockCalibration" => {
                let gpu_out = arguments.get(1).copied().unwrap_or(0);
                let cpu_out = arguments.get(2).copied().unwrap_or(0);
                if gpu_out == 0 || cpu_out == 0 {
                    self.d3d12.note(function, E_POINTER as u32);
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                // GPU and CPU calibration share the same host monotonic 10 MHz clock used by
                // guest QueryPerformanceCounter. No queue progress or frame timestamp is faked.
                let now = crate::windows::qpc();
                if write_pointer(memory, gpu_out, now).is_err()
                    || write_pointer(memory, cpu_out, now).is_err()
                {
                    self.d3d12.note(function, E_POINTER as u32);
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandQueueSuspendX" => {
                if let Some(record) = self.d3d12.queue_mut(this) {
                    record.suspended = true;
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandQueueResumeX" => {
                if let Some(record) = self.d3d12.queue_mut(this) {
                    record.suspended = false;
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandQueuePresentX" => {
                let raw_planes = arguments.get(1).copied().unwrap_or(0);
                let planes = arguments.get(2).copied().unwrap_or(0);
                if raw_planes > u64::from(u32::MAX) {
                    self.d3d12.last_queue_error =
                        Some("PresentX plane count exceeds UINT".to_owned());
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let plane_count = raw_planes as u32;
                if plane_count == 0 {
                    // GDK titles call PresentX(0, null, null) for a blank shutdown present. It
                    // names no plane and no frame, so record that fact without claiming a frame
                    // was presented or creating GPU work.
                    let queue_type = self
                        .d3d12
                        .queue(this)
                        .expect("checked queue")
                        .desc
                        .list_type;
                    self.d3d12.last_queue_type = Some(queue_type);
                    self.d3d12.last_queue_submission = Some("PresentX(blank)".to_owned());
                    self.d3d12.last_queue_error = None;
                    self.d3d12.note(function, 0);
                    return Ok((0, GdkStatus::Success));
                }
                if plane_count > 2 || planes == 0 {
                    self.d3d12.present_attempts = self.d3d12.present_attempts.saturating_add(1);
                    let message = format!(
                        "PresentX received {plane_count} plane(s) with a null or unsupported plane parameter block"
                    );
                    self.d3d12.last_queue_error = Some(message.clone());
                    self.d3d12.last_present_error = Some(message);
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                self.d3d12.present_attempts = self.d3d12.present_attempts.saturating_add(1);
                if plane_count != 1 {
                    let message = format!(
                        "PresentX with {plane_count} planes is not supported; plane 0 only"
                    );
                    self.d3d12.last_queue_error = Some(message.clone());
                    self.d3d12.last_present_error = Some(message);
                    self.d3d12.note(function, E_NOTIMPL as u32);
                    return Ok((E_NOTIMPL, GdkStatus::Success));
                }
                let present_parameters = arguments.get(3).copied().unwrap_or(0);
                if present_parameters != 0 {
                    let mut raw_params = [0_u8; crate::d3d12::XBOX_PRESENT_PARAMETERS_BYTES];
                    if memory.read(present_parameters, &mut raw_params).is_err() {
                        let message = "PresentX present parameter block is not readable".to_owned();
                        self.d3d12.last_queue_error = Some(message.clone());
                        self.d3d12.last_present_error = Some(message);
                        self.d3d12.note(function, E_INVALIDARG as u32);
                        return Ok((E_INVALIDARG, GdkStatus::Success));
                    }
                    let params = crate::d3d12::XboxPresentParameters::parse(&raw_params);
                    if let Err(reason) = params.validate_supported() {
                        let message = format!("PresentX present parameters are invalid: {reason}");
                        let hresult = if params.threshold_is_valid() {
                            E_NOTIMPL
                        } else {
                            E_INVALIDARG
                        };
                        self.d3d12.last_queue_error = Some(message.clone());
                        self.d3d12.last_present_error = Some(message);
                        self.d3d12.note(function, hresult as u32);
                        return Ok((hresult, GdkStatus::Success));
                    }
                }
                let mut raw_plane = [0_u8; crate::d3d12::XBOX_PRESENT_PLANE_BYTES];
                if memory.read(planes, &mut raw_plane).is_err() {
                    let message = "PresentX plane parameter block is not readable".to_owned();
                    self.d3d12.last_queue_error = Some(message.clone());
                    self.d3d12.last_present_error = Some(message);
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let plane = crate::d3d12::XboxPresentPlane::parse(&raw_plane);
                if let Err(reason) = plane.validate_supported() {
                    let message = format!("PresentX plane is invalid: {reason}");
                    let hresult = if plane.resource_count == 0 || plane.resources == 0 {
                        E_INVALIDARG
                    } else {
                        E_NOTIMPL
                    };
                    self.d3d12.last_queue_error = Some(message.clone());
                    self.d3d12.last_present_error = Some(message);
                    self.d3d12.note(function, hresult as u32);
                    return Ok((hresult, GdkStatus::Success));
                }
                let mut resource_bytes = [0_u8; 8];
                if memory.read(plane.resources, &mut resource_bytes).is_err() {
                    let message = "PresentX plane resource array is not readable".to_owned();
                    self.d3d12.last_queue_error = Some(message.clone());
                    self.d3d12.last_present_error = Some(message);
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let resource = u64::from_le_bytes(resource_bytes);
                if resource == 0 {
                    let message = "PresentX plane resource handle is null".to_owned();
                    self.d3d12.last_queue_error = Some(message.clone());
                    self.d3d12.last_present_error = Some(message);
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let outcome: Result<crate::d3d12::PresentTrace, (u64, String)> = (|| {
                    let record = self.d3d12.resource(resource).ok_or_else(|| {
                        (
                            E_INVALIDARG,
                            format!("PresentX resource 0x{resource:x} is not a live resource"),
                        )
                    })?;
                    if record.kind != crate::d3d12::ResourceKind::Texture {
                        return Err((
                            E_INVALIDARG,
                            "PresentX resource is not a texture".to_owned(),
                        ));
                    }
                    let desc = record.desc;
                    if let Err(reason) = desc.validate_present_target() {
                        return Err((
                            E_INVALIDARG,
                            format!("PresentX resource is invalid: {reason}"),
                        ));
                    }
                    let width = u32::try_from(desc.width).unwrap_or(0);
                    let height = desc.height;
                    if plane.src_view_rects != 0 {
                        let mut raw_rect = [0_u8; crate::d3d12::XBOX_PRESENT_RECT_BYTES];
                        memory
                            .read(plane.src_view_rects, &mut raw_rect)
                            .map_err(|_| {
                                (
                                    E_INVALIDARG,
                                    "PresentX source view rect is not readable".to_owned(),
                                )
                            })?;
                        let rect = crate::d3d12::XboxPresentRect::parse(&raw_rect);
                        if !rect.is_well_formed(width, height) {
                            return Err((
                                E_INVALIDARG,
                                format!(
                                    "PresentX source view rect ({},{},{},{}) is outside {width}x{height}",
                                    rect.left, rect.top, rect.right, rect.bottom
                                ),
                            ));
                        }
                        if !rect.is_full_frame(width, height) {
                            return Err((
                                E_NOTIMPL,
                                "PresentX cropped source view rect is not supported".to_owned(),
                            ));
                        }
                    }
                    if plane.dest_placement != 0 {
                        let mut raw_placement = [0_u8; crate::d3d12::XBOX_PRESENT_PLACEMENT_BYTES];
                        memory
                            .read(plane.dest_placement, &mut raw_placement)
                            .map_err(|_| {
                                (
                                    E_INVALIDARG,
                                    "PresentX destination placement is not readable".to_owned(),
                                )
                            })?;
                        let placement = crate::d3d12::XboxPresentPlacement::parse(&raw_placement);
                        if !placement.is_well_formed() {
                            return Err((
                                E_INVALIDARG,
                                format!(
                                    "PresentX destination placement ({},{},{},{}) is not a valid fractional rect",
                                    placement.left,
                                    placement.top,
                                    placement.right,
                                    placement.bottom
                                ),
                            ));
                        }
                        if !placement.is_full_output() {
                            return Err((
                                E_NOTIMPL,
                                "PresentX scaled or positioned destination is not supported"
                                    .to_owned(),
                            ));
                        }
                    }
                    if record.state != crate::d3d12::RESOURCE_STATE_COMMON {
                        return Err((
                            E_INVALIDARG,
                            format!(
                                "PresentX resource is in state 0x{:x}, not COMMON (PRESENT)",
                                record.state
                            ),
                        ));
                    }
                    let queue_record = self.d3d12.queue(this).expect("checked queue");
                    if queue_record.suspended {
                        return Err((
                            E_FAIL,
                            "PresentX refused: queue is suspended by SuspendX; call ResumeX first"
                                .to_owned(),
                        ));
                    }
                    let backend = self.d3d12.metal.clone().ok_or_else(|| {
                        (
                            E_FAIL,
                            "PresentX failed: Metal device is unavailable".to_owned(),
                        )
                    })?;
                    let native_queue = Arc::clone(&queue_record.native);
                    let crate::d3d12::NativeResource::Texture(texture) = &record.native else {
                        return Err((
                            E_INVALIDARG,
                            "PresentX resource has no Metal texture".to_owned(),
                        ));
                    };
                    let frame = backend
                        .present_texture_offscreen(&native_queue, texture)
                        .map_err(|error| {
                            (E_FAIL, format!("Metal PresentX pass failed: {error}"))
                        })?;
                    Ok(crate::d3d12::PresentTrace {
                        sequence: self.d3d12.presents.saturating_add(1),
                        frame_token: plane.token,
                        queue: this,
                        resource,
                        width: frame.width,
                        height: frame.height,
                        format: desc.format,
                        format_name: crate::d3d12::format_name(desc.format),
                        color_space: plane.color_space,
                        checksum: frame.checksum,
                        first_pixel: frame.first_pixel,
                    })
                })(
                );
                let trace = match outcome {
                    Ok(trace) => trace,
                    Err((hresult, message)) => {
                        self.d3d12.last_queue_error = Some(message.clone());
                        self.d3d12.last_present_error = Some(message);
                        self.d3d12.note(function, hresult as u32);
                        return Ok((hresult, GdkStatus::Success));
                    }
                };
                let queue_type = self
                    .d3d12
                    .queue(this)
                    .expect("checked queue")
                    .desc
                    .list_type;
                self.d3d12.presents = self.d3d12.presents.saturating_add(1);
                self.d3d12.present_planes = self.d3d12.present_planes.saturating_add(1);
                self.d3d12
                    .mark_frame_flipped(trace.frame_token, crate::windows::qpc());
                if self.d3d12.first_present.is_none() {
                    self.d3d12.first_present = Some(trace.clone());
                }
                self.d3d12.last_present = Some(trace.clone());
                self.d3d12.last_present_error = None;
                self.d3d12.last_queue_type = Some(queue_type);
                self.d3d12.last_queue_submission =
                    Some(format!("PresentX(frame {})", trace.sequence));
                if let Some(record) = self.d3d12.queue_mut(this) {
                    record.submissions = record.submissions.saturating_add(1);
                    record.last_submission = Some(arcane_platform::gpu::MetalSubmission {
                        status: arcane_platform::gpu::MetalCommandStatus::Completed,
                        committed: true,
                    });
                    record.last_frame_token = Some(trace.frame_token);
                }
                self.d3d12.queue_submissions = self.d3d12.queue_submissions.saturating_add(1);
                self.d3d12.last_queue_error = None;
                if trace_enabled() {
                    eprintln!("[d3d12] first-frame trace: {}", trace.summary());
                }
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12CommandQueueCopyPageMappingsBatchX" => {
                self.d3d12.last_queue_error = Some(
                    "CopyPageMappingsBatchX has no physical-page mapper in this runtime; no mapping changed"
                        .to_owned(),
                );
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
            "D3D12CommandQueueUnsupported" => {
                let method = self
                    .d3d12
                    .pending_queue_unsupported_slot
                    .take()
                    .map(|slot| format!("D3D12CommandQueueSlot{slot}"))
                    .unwrap_or_else(|| function.to_owned());
                self.d3d12.last_queue_error = Some(format!(
                    "{method} has no verified Xbox queue implementation; no GPU work was submitted"
                ));
                self.d3d12.note(&method, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
            _ => {
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
        }
    }

    /// Validates and executes a command-list array for both desktop `ExecuteCommandLists` and the
    /// console `ExecuteCommandListsX` extension. A list must be closed and must still match its
    /// allocator's generation; a reset allocator invalidates earlier closed recordings.
    #[cfg(target_os = "macos")]
    fn d3d12_queue_execute_command_lists(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        this: u64,
        raw_count: u64,
        lists: u64,
        xbox_submission: Option<(u64, u64)>,
    ) -> Result<(u64, GdkStatus), GdkError> {
        if self.d3d12.queue(this).expect("checked queue").suspended {
            self.d3d12.last_queue_error = Some(format!(
                "{function} refused: queue is suspended by SuspendX; call ResumeX first"
            ));
            self.d3d12.note(function, E_FAIL as u32);
            return Ok((E_FAIL, GdkStatus::Success));
        }
        if let Some(error) = self
            .d3d12
            .queue(this)
            .expect("checked queue")
            .native
            .take_last_error()
        {
            self.d3d12.last_queue_error = Some(error);
            self.d3d12.note(function, E_FAIL as u32);
            return Ok((E_FAIL, GdkStatus::Success));
        }
        if let Some((frame_token, submit_flags)) = xbox_submission {
            if let Some(record) = self.d3d12.queue_mut(this) {
                record.last_frame_token = Some(frame_token);
                record.last_submit_flags = Some(submit_flags);
            }
        }
        if raw_count > u64::from(u32::MAX) {
            self.d3d12.last_queue_error = Some(format!("{function} count exceeds UINT"));
            self.d3d12.note(function, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let count = raw_count as u32;
        if count == 0 {
            // D3D12 permits a null list array when the count is zero. No GPU command exists,
            // so committing and waiting for an empty Metal command buffer would add a useless
            // CPU/GPU round trip. Report an explicit no-work outcome and leave every native
            // submission counter unchanged.
            let queue_type = self
                .d3d12
                .queue(this)
                .expect("checked queue")
                .desc
                .list_type;
            self.d3d12.last_queue_type = Some(queue_type);
            self.d3d12.last_queue_submission = Some("NoWork".to_owned());
            self.d3d12.last_queue_error = None;
            self.d3d12.note(function, 0);
            return Ok((0, GdkStatus::Success));
        }
        if lists == 0 {
            self.d3d12.last_queue_error = Some(format!("{function} received a null list array"));
            self.d3d12.note(function, E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        }
        let list_count = usize::try_from(count).unwrap_or(usize::MAX);
        if list_count > 256 {
            self.d3d12.last_queue_error = Some(format!(
                "{function} count exceeds the bounded 256-list limit"
            ));
            self.d3d12.note(function, E_INVALIDARG as u32);
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let Some(list_handles) = read_u64s(memory, lists, list_count)? else {
            self.d3d12.last_queue_error = Some(format!("{function} list array is not readable"));
            self.d3d12.note(function, E_POINTER as u32);
            return Ok((E_POINTER, GdkStatus::Success));
        };
        let queue_type = self
            .d3d12
            .queue(this)
            .expect("checked queue")
            .desc
            .list_type;
        let mut recorded_commands = 0_u64;
        let mut last_recorded: Option<String> = None;
        for handle in &list_handles {
            let (list_type, closed, allocator, allocator_generation, commands_len, last_command) = {
                let Some(record) = self.d3d12.command_list(*handle) else {
                    self.d3d12.last_queue_error = Some(format!(
                        "{function} received non-live command-list handle 0x{handle:x}"
                    ));
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                };
                (
                    record.list_type,
                    record.closed,
                    record.allocator,
                    record.allocator_generation,
                    record.commands.len(),
                    record
                        .commands
                        .last()
                        .map(|command| format!("{} args={:x?}", command.method, command.arguments)),
                )
            };
            if list_type != queue_type {
                self.d3d12.last_queue_error = Some(format!(
                    "command-list type {list_type} cannot be submitted on a type {queue_type} queue"
                ));
                self.d3d12.note(function, E_INVALIDARG as u32);
                return Ok((E_INVALIDARG, GdkStatus::Success));
            }
            if !closed {
                self.d3d12.last_queue_error =
                    Some(format!("{function} received an open command list"));
                self.d3d12.note(function, E_FAIL as u32);
                return Ok((E_FAIL, GdkStatus::Success));
            }
            let Some(allocator_record) = self.d3d12.allocator(allocator) else {
                self.d3d12.last_queue_error = Some(format!(
                    "{function} command list 0x{handle:x} has no live allocator"
                ));
                self.d3d12.note(function, E_FAIL as u32);
                return Ok((E_FAIL, GdkStatus::Success));
            };
            if allocator_record.generation != allocator_generation {
                self.d3d12.last_queue_error = Some(format!(
                    "{function} refused command list 0x{handle:x}: allocator was reset after the list was recorded (list generation {allocator_generation}, allocator generation {})",
                    allocator_record.generation
                ));
                self.d3d12.note(function, E_FAIL as u32);
                return Ok((E_FAIL, GdkStatus::Success));
            }
            recorded_commands = recorded_commands.saturating_add(commands_len as u64);
            if last_command.is_some() {
                last_recorded = last_command;
            }
        }
        if recorded_commands != 0 {
            self.d3d12.last_queue_error = Some(format!(
                "{} recorded command(s) have no verified Metal lowering; last {}; no Metal work was submitted",
                recorded_commands,
                last_recorded.as_deref().unwrap_or("unknown")
            ));
            self.d3d12.note(function, E_NOTIMPL as u32);
            return Ok((E_NOTIMPL, GdkStatus::Success));
        }
        // Simulate resource states across every submitted list before changing any live state or
        // submitting native work. A validation failure leaves both guest state and Metal untouched.
        type CopyRange = (u64, u64, u64, u64, u64);
        type ValidationOutcome = (HashMap<u64, u32>, Vec<CopyRange>, u64, u64);
        let validation = (|| -> Result<ValidationOutcome, (String, u64)> {
            let mut simulated: HashMap<u64, u32> = HashMap::new();
            let mut copies = Vec::new();
            let mut barrier_count = 0_u64;
            let mut copy_count = 0_u64;
            let live_buffer = |handle: u64| {
                self.d3d12
                    .resource(handle)
                    .and_then(ResourceRecord::buffer)
                    .map(|buffer| (buffer.len(), buffer.gpu_address()))
            };
            let current_state = |simulated: &HashMap<u64, u32>, handle: u64| {
                simulated
                    .get(&handle)
                    .copied()
                    .or_else(|| self.d3d12.resource(handle).map(|record| record.state))
            };
            for handle in &list_handles {
                let Some(record) = self.d3d12.command_list(*handle) else {
                    return Err((
                        format!(
                            "{function} command list 0x{handle:x} was released before execution"
                        ),
                        E_FAIL,
                    ));
                };
                for operation in &record.operations {
                    match *operation {
                        crate::d3d12::CommandOp::Barrier(barrier) => match barrier {
                            crate::d3d12::ResourceBarrier::Transition {
                                resource,
                                before,
                                after,
                                flags,
                                ..
                            } => {
                                let Some(state) = current_state(&simulated, resource) else {
                                    return Err((
                                        format!(
                                            "{function} transition barrier resource 0x{resource:x} is not live"
                                        ),
                                        E_FAIL,
                                    ));
                                };
                                // A resource whose tracked state is still COMMON can be promoted
                                // to any valid StateBefore; any other tracked state must match.
                                let compatible =
                                    state == before || state == crate::d3d12::RESOURCE_STATE_COMMON;
                                let end_compatible = state == after || compatible;
                                if flags & crate::d3d12::RESOURCE_BARRIER_FLAG_BEGIN_ONLY != 0 {
                                    if !compatible {
                                        return Err((
                                            format!(
                                                "{function} split barrier begin for resource 0x{resource:x} expects state 0x{before:x}, current state is 0x{state:x}"
                                            ),
                                            E_INVALIDARG,
                                        ));
                                    }
                                } else if flags & crate::d3d12::RESOURCE_BARRIER_FLAG_END_ONLY != 0
                                {
                                    if !end_compatible {
                                        return Err((
                                            format!(
                                                "{function} split barrier end for resource 0x{resource:x} expects state 0x{before:x} or 0x{after:x}, current state is 0x{state:x}"
                                            ),
                                            E_INVALIDARG,
                                        ));
                                    }
                                    simulated.insert(resource, after);
                                } else {
                                    if !compatible {
                                        return Err((
                                            format!(
                                                "{function} transition barrier for resource 0x{resource:x} expects StateBefore 0x{before:x}, current state is 0x{state:x}"
                                            ),
                                            E_INVALIDARG,
                                        ));
                                    }
                                    simulated.insert(resource, after);
                                }
                                barrier_count = barrier_count.saturating_add(1);
                            }
                            crate::d3d12::ResourceBarrier::Aliasing { before, after } => {
                                for named in [before, after] {
                                    if named != 0 && self.d3d12.resource(named).is_none() {
                                        return Err((
                                            format!(
                                                "{function} aliasing barrier names non-live resource 0x{named:x}"
                                            ),
                                            E_FAIL,
                                        ));
                                    }
                                }
                                barrier_count = barrier_count.saturating_add(1);
                            }
                            crate::d3d12::ResourceBarrier::Uav { resource } => {
                                if resource != 0 && self.d3d12.resource(resource).is_none() {
                                    return Err((
                                        format!(
                                            "{function} UAV barrier names non-live resource 0x{resource:x}"
                                        ),
                                        E_FAIL,
                                    ));
                                }
                                barrier_count = barrier_count.saturating_add(1);
                            }
                        },
                        crate::d3d12::CommandOp::CopyBufferRegion {
                            destination,
                            destination_offset,
                            source,
                            source_offset,
                            bytes,
                        } => {
                            let Some((destination_len, destination_address)) =
                                live_buffer(destination)
                            else {
                                return Err((
                                    format!(
                                        "{function} copy destination 0x{destination:x} is not a live buffer"
                                    ),
                                    E_FAIL,
                                ));
                            };
                            let Some((source_len, source_address)) = live_buffer(source) else {
                                return Err((
                                    format!(
                                        "{function} copy source 0x{source:x} is not a live buffer"
                                    ),
                                    E_FAIL,
                                ));
                            };
                            if self
                                .d3d12
                                .gpu_resource_at(destination_address, destination_len)
                                != Some(destination)
                                || self.d3d12.gpu_resource_at(source_address, source_len)
                                    != Some(source)
                            {
                                return Err((
                                    format!(
                                        "{function} copy buffer GPU range is not registered to its live resource"
                                    ),
                                    E_FAIL,
                                ));
                            }
                            if bytes == 0
                                || destination_offset
                                    .checked_add(bytes)
                                    .is_none_or(|end| end > destination_len)
                                || source_offset
                                    .checked_add(bytes)
                                    .is_none_or(|end| end > source_len)
                            {
                                return Err((
                                    format!(
                                        "{function} copy range is outside the live buffer bounds"
                                    ),
                                    E_INVALIDARG,
                                ));
                            }
                            let Some(destination_state) = current_state(&simulated, destination)
                            else {
                                return Err((
                                    format!(
                                        "{function} copy destination 0x{destination:x} has no tracked state"
                                    ),
                                    E_FAIL,
                                ));
                            };
                            if destination_state != crate::d3d12::RESOURCE_STATE_COMMON
                                && destination_state & crate::d3d12::RESOURCE_STATE_COPY_DEST == 0
                            {
                                return Err((
                                    format!(
                                        "{function} copy destination 0x{destination:x} is in state 0x{destination_state:x}; COPY_DEST or COMMON is required"
                                    ),
                                    E_INVALIDARG,
                                ));
                            }
                            let Some(source_state) = current_state(&simulated, source) else {
                                return Err((
                                    format!(
                                        "{function} copy source 0x{source:x} has no tracked state"
                                    ),
                                    E_FAIL,
                                ));
                            };
                            if source_state != crate::d3d12::RESOURCE_STATE_COMMON
                                && source_state & crate::d3d12::RESOURCE_STATE_COPY_SOURCE == 0
                            {
                                return Err((
                                    format!(
                                        "{function} copy source 0x{source:x} is in state 0x{source_state:x}; COPY_SOURCE or COMMON is required"
                                    ),
                                    E_INVALIDARG,
                                ));
                            }
                            copies.push((
                                destination,
                                destination_offset,
                                source,
                                source_offset,
                                bytes,
                            ));
                            copy_count = copy_count.saturating_add(1);
                        }
                        crate::d3d12::CommandOp::CopyResource {
                            destination,
                            source,
                        } => {
                            let Some((destination_len, destination_address)) =
                                live_buffer(destination)
                            else {
                                return Err((
                                    format!(
                                        "{function} CopyResource destination 0x{destination:x} is not a live buffer"
                                    ),
                                    E_FAIL,
                                ));
                            };
                            let Some((source_len, source_address)) = live_buffer(source) else {
                                return Err((
                                    format!(
                                        "{function} CopyResource source 0x{source:x} is not a live buffer"
                                    ),
                                    E_FAIL,
                                ));
                            };
                            if self
                                .d3d12
                                .gpu_resource_at(destination_address, destination_len)
                                != Some(destination)
                                || self.d3d12.gpu_resource_at(source_address, source_len)
                                    != Some(source)
                            {
                                return Err((
                                    format!(
                                        "{function} CopyResource buffer GPU range is not registered to its live resource"
                                    ),
                                    E_FAIL,
                                ));
                            }
                            if destination_len != source_len {
                                return Err((
                                    format!(
                                        "{function} CopyResource buffer sizes differ: {destination_len} and {source_len}"
                                    ),
                                    E_INVALIDARG,
                                ));
                            }
                            let Some(destination_state) = current_state(&simulated, destination)
                            else {
                                return Err((
                                    format!(
                                        "{function} CopyResource destination 0x{destination:x} has no tracked state"
                                    ),
                                    E_FAIL,
                                ));
                            };
                            if destination_state != crate::d3d12::RESOURCE_STATE_COMMON
                                && destination_state & crate::d3d12::RESOURCE_STATE_COPY_DEST == 0
                            {
                                return Err((
                                    format!(
                                        "{function} CopyResource destination 0x{destination:x} is in state 0x{destination_state:x}; COPY_DEST or COMMON is required"
                                    ),
                                    E_INVALIDARG,
                                ));
                            }
                            let Some(source_state) = current_state(&simulated, source) else {
                                return Err((
                                    format!(
                                        "{function} CopyResource source 0x{source:x} has no tracked state"
                                    ),
                                    E_FAIL,
                                ));
                            };
                            if source_state != crate::d3d12::RESOURCE_STATE_COMMON
                                && source_state & crate::d3d12::RESOURCE_STATE_COPY_SOURCE == 0
                            {
                                return Err((
                                    format!(
                                        "{function} CopyResource source 0x{source:x} is in state 0x{source_state:x}; COPY_SOURCE or COMMON is required"
                                    ),
                                    E_INVALIDARG,
                                ));
                            }
                            copies.push((destination, 0, source, 0, destination_len));
                            copy_count = copy_count.saturating_add(1);
                        }
                    }
                }
            }
            Ok((simulated, copies, barrier_count, copy_count))
        })();
        let (simulated_states, copy_ops, barrier_count, copy_count) = match validation {
            Ok(validated) => validated,
            Err((message, hresult)) => {
                self.d3d12.last_queue_error = Some(message);
                self.d3d12.note(function, hresult as u32);
                return Ok((hresult, GdkStatus::Success));
            }
        };
        let mut submitted_submission: Option<arcane_platform::gpu::MetalSubmission> = None;
        if !copy_ops.is_empty() {
            // Borrow live Metal buffers only for the encode call; all copies go into one blit
            // command buffer so a list with many copies has one commit and one completion guard.
            let copies_result: Result<arcane_platform::gpu::MetalSubmission, (String, u64)> = {
                let native_queue =
                    Arc::clone(&self.d3d12.queue(this).expect("checked queue").native);
                let mut metal_copies = Vec::with_capacity(copy_ops.len());
                let mut missing = None;
                for &(destination, destination_offset, source, source_offset, bytes) in &copy_ops {
                    let Some(destination_buffer) = self
                        .d3d12
                        .resource(destination)
                        .and_then(ResourceRecord::buffer)
                    else {
                        missing = Some(destination);
                        break;
                    };
                    let Some(source_buffer) =
                        self.d3d12.resource(source).and_then(ResourceRecord::buffer)
                    else {
                        missing = Some(source);
                        break;
                    };
                    metal_copies.push(arcane_platform::gpu::MetalBufferCopy {
                        source: source_buffer,
                        source_offset,
                        destination: destination_buffer,
                        destination_offset,
                        length: bytes,
                    });
                }
                if let Some(handle) = missing {
                    Err((
                        format!("{function} copy references non-live buffer handle 0x{handle:x}"),
                        E_FAIL,
                    ))
                } else {
                    native_queue
                        .submit_buffer_copies(&metal_copies)
                        .map_err(|error| {
                            (
                                format!("Metal buffer copy submission failed: {error}"),
                                E_FAIL,
                            )
                        })
                }
            };
            match copies_result {
                Ok(submission) => submitted_submission = Some(submission),
                Err((message, hresult)) => {
                    self.d3d12.last_queue_error = Some(message);
                    self.d3d12.note(function, hresult as u32);
                    return Ok((hresult, GdkStatus::Success));
                }
            }
        }
        // Apply simulated state only after every check and native submission has succeeded.
        for (handle, state) in &simulated_states {
            if let Some(record) = self.d3d12.resource_mut(*handle) {
                record.state = *state;
            }
        }
        self.d3d12.barriers_applied = self.d3d12.barriers_applied.saturating_add(barrier_count);
        if let Some(submission) = submitted_submission {
            if submission.committed {
                if let Some(record) = self.d3d12.queue_mut(this) {
                    record.submissions = record.submissions.saturating_add(1);
                    record.last_submission = Some(submission);
                }
                self.d3d12.queue_submissions = self.d3d12.queue_submissions.saturating_add(1);
            }
            self.d3d12.copy_commands_executed =
                self.d3d12.copy_commands_executed.saturating_add(copy_count);
            self.d3d12.copy_batches_submitted = self.d3d12.copy_batches_submitted.saturating_add(1);
            self.d3d12.last_queue_type = Some(queue_type);
            self.d3d12.last_queue_submission = Some("MetalCopyBatch".to_owned());
            self.d3d12.last_queue_error = None;
            self.d3d12.note(function, 0);
            return Ok((0, GdkStatus::Success));
        }
        if barrier_count != 0 {
            // Barrier-only lists update tracked state without creating an empty Metal submission.
            self.d3d12.last_queue_type = Some(queue_type);
            self.d3d12.last_queue_submission = Some("BarriersOnly".to_owned());
            self.d3d12.last_queue_error = None;
            self.d3d12.note(function, 0);
            return Ok((0, GdkStatus::Success));
        }
        // A closed list with no recorded commands contains no GPU work. Preserve the D3D12
        // no-op semantics without creating an empty Metal submission; only the diagnostic
        // changes, and no native submission counter moves.
        self.d3d12.last_queue_type = Some(queue_type);
        self.d3d12.last_queue_submission = Some("NoWork".to_owned());
        self.d3d12.last_queue_error = None;
        self.d3d12.note(function, 0);
        Ok((0, GdkStatus::Success))
    }

    /// Dispatches one method on a live guest `ID3D12Fence`. A released handle is rejected before
    /// its vtable token is trusted. The event notification is registered on the real shared event;
    /// it never spins a CPU thread and never signals a guest event before Metal has completed.
    #[cfg(target_os = "macos")]
    fn d3d12_fence_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let this = arguments.first().copied().unwrap_or(0);
        if self.d3d12.fence(this).is_none() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        match function {
            "D3D12FenceQueryInterface" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface != Some(crate::d3d12::ID3D12_FENCE)
                    && interface != Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    return Ok((E_NOINTERFACE, GdkStatus::Success));
                }
                if write_pointer(memory, out, this).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let record = self.d3d12.fence_mut(this).expect("checked fence");
                record.refs = record.refs.saturating_add(1);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12FenceAddRef" => {
                let refs = {
                    let record = self.d3d12.fence_mut(this).expect("checked fence");
                    record.refs = record.refs.saturating_add(1);
                    record.refs
                };
                self.d3d12.note(function, 0);
                Ok((u64::from(refs), GdkStatus::Success))
            }
            "D3D12FenceRelease" => {
                let refs = self.d3d12.fence(this).expect("checked fence").refs;
                if refs > 1 {
                    self.d3d12.fence_mut(this).expect("checked fence").refs = refs - 1;
                    self.d3d12.note(function, 0);
                    return Ok((u64::from(refs - 1), GdkStatus::Success));
                }
                let record = self.d3d12.take_fence(this).expect("checked fence");
                drop(record);
                self.d3d12.release();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12FenceSetName" => {
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12FenceGetDevice" => {
                let iid = arguments.get(1).copied().unwrap_or(0);
                let out = arguments.get(2).copied().unwrap_or(0);
                if iid == 0 || out == 0 {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                let interface = read_guid(memory, iid).ok();
                if interface != Some(crate::d3d12::ID3D12_DEVICE11)
                    && interface != Some(crate::d3d12::ID3D12_DEVICE)
                    && interface != Some(crate::d3d12::IID_IUNKNOWN)
                {
                    if write_pointer(memory, out, 0).is_err() {
                        return Ok((E_POINTER, GdkStatus::Success));
                    }
                    self.d3d12.note(function, E_NOINTERFACE as u32);
                    return Ok((E_NOINTERFACE, GdkStatus::Success));
                }
                let device = self.d3d12.object.unwrap_or(0);
                if write_pointer(memory, out, device).is_err() {
                    return Ok((E_POINTER, GdkStatus::Success));
                }
                self.d3d12.add_ref();
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12FenceGetCompletedValue" => {
                let value = self
                    .d3d12
                    .fence(this)
                    .expect("checked fence")
                    .native
                    .completed_value();
                self.d3d12.last_fence_value = Some(value);
                self.d3d12.note(function, 0);
                Ok((value, GdkStatus::Success))
            }
            "D3D12FenceSetEventOnCompletion" => {
                let value = arguments.get(1).copied().unwrap_or(0);
                let event = arguments.get(2).copied().unwrap_or(0);
                if event == 0 {
                    // A null event makes D3D12 block the calling thread. This path is not yet
                    // observed from the title and cannot be implemented under the GDK lock
                    // without risking a self-deadlock when the only signal comes from another
                    // guest thread. Refuse it explicitly rather than pretending it completed.
                    self.d3d12.note_fence_error(
                        "SetEventOnCompletion with a null event is not implemented; \
                         a blocking wait under the GDK lock would deadlock queue submission"
                            .to_owned(),
                    );
                    self.d3d12.note(function, E_NOTIMPL as u32);
                    return Ok((E_NOTIMPL, GdkStatus::Success));
                }
                let Some(signal) = self.guest_event_signal.clone() else {
                    self.d3d12.note_fence_error(
                        "SetEventOnCompletion was called before the guest event table was installed"
                            .to_owned(),
                    );
                    self.d3d12.note(function, E_NOTIMPL as u32);
                    return Ok((E_NOTIMPL, GdkStatus::Success));
                };
                if !signal.contains(event) {
                    self.d3d12.note_fence_error(format!(
                        "SetEventOnCompletion received event handle 0x{event:x}, which is not live"
                    ));
                    self.d3d12.note(function, E_INVALIDARG as u32);
                    return Ok((E_INVALIDARG, GdkStatus::Success));
                }
                let native = Arc::clone(&self.d3d12.fence(this).expect("checked fence").native);
                let counter = Arc::clone(&self.fence_event_count);
                if let Err(error) = native.register_waiter(value, move || {
                    if signal.signal(event) {
                        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }) {
                    let message = error.to_string();
                    if native.error().is_some() {
                        self.d3d12.fence_device_failure = Some(message.clone());
                    }
                    self.d3d12.note_fence_error(message);
                    self.d3d12.note(function, E_FAIL as u32);
                    return Ok((E_FAIL, GdkStatus::Success));
                }
                let completed = native.completed_value();
                self.d3d12.fence_notifications = self.d3d12.fence_notifications.saturating_add(1);
                self.d3d12.last_fence_value = Some(completed);
                self.d3d12.note(function, 0);
                Ok((0, GdkStatus::Success))
            }
            "D3D12FenceSignal" => {
                let value = arguments.get(1).copied().unwrap_or(0);
                let result = self
                    .d3d12
                    .fence(this)
                    .expect("checked fence")
                    .native
                    .signal_cpu(value);
                match result {
                    Ok(value) => {
                        self.d3d12.fence_signals = self.d3d12.fence_signals.saturating_add(1);
                        self.d3d12.last_fence_value = Some(value);
                        self.d3d12.note(function, 0);
                        Ok((0, GdkStatus::Success))
                    }
                    Err(error) => {
                        let message = error.to_string();
                        let native_failure = self
                            .d3d12
                            .fence(this)
                            .and_then(|record| record.native.error())
                            .is_some();
                        if native_failure {
                            self.d3d12.fence_device_failure = Some(message.clone());
                        }
                        self.d3d12.note_fence_error(message);
                        let hresult = if native_failure { E_FAIL } else { E_INVALIDARG };
                        self.d3d12.note(function, hresult as u32);
                        Ok((hresult, GdkStatus::Success))
                    }
                }
            }
            _ => {
                self.d3d12.note(function, E_NOTIMPL as u32);
                Ok((E_NOTIMPL, GdkStatus::Success))
            }
        }
    }

    fn dstorage_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<GdkCall, GdkError> {
        const E_NOTIMPL: u64 = 0x8000_4001;
        let this = arguments.first().copied().unwrap_or(0);
        let (value, status) = if self.dstorage_files.contains_key(&this) {
            match function {
                "QueryInterface" => self.dstorage_file_query_interface(memory, arguments)?,
                "AddRef" => self.dstorage_file_add_ref(arguments),
                "Release" => self.dstorage_file_release(arguments),
                "Close" => self.dstorage_file_close(arguments),
                "GetHandle" => self.dstorage_file_get_handle(arguments),
                _ => (E_NOTIMPL, GdkStatus::Success),
            }
        } else {
            match function {
                "DStorageGetFactory" => self.dstorage_get_factory(memory, arguments)?,
                "OpenFile" => self.dstorage_open_file(memory, arguments)?,
                "QueryInterface" => self.dstorage_query_interface(memory, arguments)?,
                "AddRef" => self.dstorage_add_ref(arguments),
                "Release" => self.dstorage_release(arguments),
                "SetStagingBufferSize" => self.dstorage_set_staging_buffer_size(arguments),
                "DStorageUnsupported" | "DStorageFileUnsupported" => {
                    (E_NOTIMPL, GdkStatus::Success)
                }
                _ => (E_NOTIMPL, GdkStatus::Success),
            }
        };
        Ok(GdkCall { value, status })
    }

    fn dstorage_get_factory(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let interface = arguments.first().copied().unwrap_or(0);
        let out = arguments.get(1).copied().unwrap_or(0);
        if out == 0 {
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if interface == 0 {
            write_pointer(memory, out, 0)?;
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let interface_id = read_guid(memory, interface)?;
        if interface_id != DSTORAGE_FACTORY_ID && interface_id != IID_IUNKNOWN {
            write_pointer(memory, out, 0)?;
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        if let Some(object) = self.dstorage_object {
            self.dstorage_refs = self.dstorage_refs.saturating_add(1);
            write_pointer(memory, out, object)?;
            return Ok((0, GdkStatus::Success));
        }
        let vtable_bytes = (DSTORAGE_FACTORY_SLOT_COUNT as u64) * 8;
        let (storage, status) = self.virtual_alloc(memory, &[0, 16 + vtable_bytes])?;
        if !status.is_success() {
            write_pointer(memory, out, 0)?;
            return Ok((0x8007_000e, GdkStatus::Success));
        }
        let vtable = storage + 16;
        for index in 0..DSTORAGE_FACTORY_SLOT_COUNT {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &dstorage_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        memory
            .write(storage + 8, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 8, 4))?;
        // Publish the object pointer before committing the singleton, matching GameInput: an
        // invalid out pointer must not leave a reusable object with an untracked reference.
        write_pointer(memory, out, storage)?;
        let page = (16 + vtable_bytes).saturating_add(ALLOCATION_GRANULARITY - 1)
            & !(ALLOCATION_GRANULARITY - 1);
        self.internal_allocations.push((storage, page));
        self.dstorage_object = Some(storage);
        self.dstorage_refs = 1;
        self.dstorage_staging = None;
        Ok((0, GdkStatus::Success))
    }

    fn dstorage_query_interface(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let this = arguments.first().copied().unwrap_or(0);
        let interface = arguments.get(1).copied().unwrap_or(0);
        let out = arguments.get(2).copied().unwrap_or(0);
        if self.dstorage_object != Some(this) || self.dstorage_refs == 0 {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if out == 0 {
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if interface == 0 {
            write_pointer(memory, out, 0)?;
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let interface_id = read_guid(memory, interface)?;
        if interface_id != DSTORAGE_FACTORY_ID && interface_id != IID_IUNKNOWN {
            write_pointer(memory, out, 0)?;
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        self.dstorage_refs = self.dstorage_refs.saturating_add(1);
        write_pointer(memory, out, this)?;
        Ok((0, GdkStatus::Success))
    }

    fn dstorage_add_ref(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let this = arguments.first().copied().unwrap_or(0);
        if self.dstorage_object != Some(this) || self.dstorage_refs == 0 {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        self.dstorage_refs = self.dstorage_refs.saturating_add(1);
        (self.dstorage_refs as u64, GdkStatus::Success)
    }

    fn dstorage_release(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let this = arguments.first().copied().unwrap_or(0);
        if self.dstorage_object != Some(this) || self.dstorage_refs == 0 {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        self.dstorage_refs -= 1;
        if self.dstorage_refs == 0 {
            // A released factory no longer owns its staging allocation. The guest object storage
            // remains process-owned, but a later create starts with an empty buffer.
            self.dstorage_staging = None;
        }
        (self.dstorage_refs as u64, GdkStatus::Success)
    }

    fn dstorage_set_staging_buffer_size(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        const E_OUTOFMEMORY: u64 = 0x8007_000e;
        let this = arguments.first().copied().unwrap_or(0);
        if self.dstorage_object != Some(this) || self.dstorage_refs == 0 {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        let requested = arguments.get(1).copied().unwrap_or(u64::MAX);
        let Ok(size) = u32::try_from(requested) else {
            return (E_INVALIDARG, GdkStatus::Success);
        };
        const MIB: u32 = 1024 * 1024;
        const ALLOWED: [u32; 6] = [0, MIB * 16, MIB * 20, MIB * 24, MIB * 28, MIB * 32];
        if !ALLOWED.contains(&size) {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        let mut replacement = if size == 0 {
            None
        } else {
            let mut buffer = Vec::new();
            if buffer.try_reserve_exact(size as usize).is_err() {
                return (E_OUTOFMEMORY, GdkStatus::Success);
            }
            buffer.resize(size as usize, 0);
            Some(buffer)
        };
        std::mem::swap(&mut self.dstorage_staging, &mut replacement);
        (0, GdkStatus::Success)
    }

    fn dstorage_open_file(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const E_FAIL: u64 = 0x8000_4005;
        let this = arguments.first().copied().unwrap_or(0);
        if self.dstorage_object != Some(this) || self.dstorage_refs == 0 {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let path_pointer = arguments.get(1).copied().unwrap_or(0);
        let interface = arguments.get(2).copied().unwrap_or(0);
        let out = arguments.get(3).copied().unwrap_or(0);
        if out == 0 {
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if path_pointer == 0 || interface == 0 {
            write_pointer(memory, out, 0)?;
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let interface_id = read_guid(memory, interface)?;
        if interface_id != DSTORAGE_FILE_ID && interface_id != IID_IUNKNOWN {
            write_pointer(memory, out, 0)?;
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        let guest_path = crate::windows::read_guest_wide_string(memory, path_pointer, 32_768)?;
        let Some(host_path) = self.package_path(&guest_path) else {
            write_pointer(memory, out, 0)?;
            return Ok((0x8007_0002, GdkStatus::Success));
        };
        let file = match std::fs::File::open(&host_path) {
            Ok(file) => file,
            Err(error) => {
                write_pointer(memory, out, 0)?;
                let value = match error.kind() {
                    std::io::ErrorKind::NotFound => 0x8007_0002,
                    std::io::ErrorKind::PermissionDenied => 0x8007_0005,
                    _ => E_FAIL,
                };
                return Ok((value, GdkStatus::Success));
            }
        };
        let metadata = match file.metadata() {
            Ok(metadata) => metadata,
            Err(_) => {
                write_pointer(memory, out, 0)?;
                return Ok((E_FAIL, GdkStatus::Success));
            }
        };
        if !metadata.is_file() {
            write_pointer(memory, out, 0)?;
            return Ok((0x8007_0005, GdkStatus::Success));
        }
        let vtable_bytes = (DSTORAGE_FILE_SLOT_COUNT as u64) * 8;
        let (storage, status) = self.virtual_alloc(memory, &[0, 16 + vtable_bytes])?;
        if !status.is_success() {
            write_pointer(memory, out, 0)?;
            return Ok((0x8007_000e, GdkStatus::Success));
        }
        let vtable = storage + 16;
        for index in 0..DSTORAGE_FILE_SLOT_COUNT {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &dstorage_file_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        memory
            .write(storage + 8, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage + 8, 4))?;
        write_pointer(memory, out, storage)?;
        let page = (16 + vtable_bytes).saturating_add(ALLOCATION_GRANULARITY - 1)
            & !(ALLOCATION_GRANULARITY - 1);
        self.internal_allocations.push((storage, page));
        self.dstorage_files.insert(
            storage,
            DStorageFile {
                file: Some(file),
                refs: 1,
            },
        );
        Ok((0, GdkStatus::Success))
    }

    fn dstorage_file_query_interface(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let this = arguments.first().copied().unwrap_or(0);
        let interface = arguments.get(1).copied().unwrap_or(0);
        let out = arguments.get(2).copied().unwrap_or(0);
        if !self.dstorage_files.contains_key(&this) {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if out == 0 {
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if interface == 0 {
            write_pointer(memory, out, 0)?;
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let interface_id = read_guid(memory, interface)?;
        if interface_id != DSTORAGE_FILE_ID && interface_id != IID_IUNKNOWN {
            write_pointer(memory, out, 0)?;
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        if let Some(file) = self.dstorage_files.get_mut(&this) {
            file.refs = file.refs.saturating_add(1);
        }
        write_pointer(memory, out, this)?;
        Ok((0, GdkStatus::Success))
    }

    fn dstorage_file_add_ref(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let this = arguments.first().copied().unwrap_or(0);
        match self.dstorage_files.get_mut(&this) {
            Some(file) => {
                file.refs = file.refs.saturating_add(1);
                (file.refs as u64, GdkStatus::Success)
            }
            None => (E_INVALIDARG, GdkStatus::Success),
        }
    }

    fn dstorage_file_release(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let this = arguments.first().copied().unwrap_or(0);
        let Some(file) = self.dstorage_files.get_mut(&this) else {
            return (E_INVALIDARG, GdkStatus::Success);
        };
        file.refs = file.refs.saturating_sub(1);
        let refs = file.refs;
        if refs == 0 {
            self.dstorage_files.remove(&this);
        }
        (refs as u64, GdkStatus::Success)
    }

    fn dstorage_file_close(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let this = arguments.first().copied().unwrap_or(0);
        match self.dstorage_files.get_mut(&this) {
            Some(file) => {
                file.file = None;
                (0, GdkStatus::Success)
            }
            None => (E_INVALIDARG, GdkStatus::Success),
        }
    }

    /// `IDStorageFileX::GetHandle` returns a real Win32 handle opened with read access, as the
    /// console header documents. The handle is a duplicate of the host descriptor registered in
    /// the same opaque-handle table used by `CreateFileW`; `CloseHandle` therefore owns its
    /// lifetime and Win32 reads on it work without exposing a host descriptor to the guest.
    fn dstorage_file_get_handle(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        const INVALID_HANDLE_VALUE: u64 = 0xffff_ffff_ffff_ffff;
        let this = arguments.first().copied().unwrap_or(0);
        let file = match self
            .dstorage_files
            .get(&this)
            .and_then(|file| file.file.as_ref())
            .and_then(|file| file.try_clone().ok())
        {
            Some(file) => file,
            None => {
                crate::windows::set_last_error(6);
                return (INVALID_HANDLE_VALUE, GdkStatus::Success);
            }
        };
        let handle = self.next_host_file_handle;
        self.next_host_file_handle = self.next_host_file_handle.saturating_add(0x10);
        if self.next_host_file_handle == 0 || self.next_host_file_handle == INVALID_HANDLE_VALUE {
            crate::windows::set_last_error(8);
            return (INVALID_HANDLE_VALUE, GdkStatus::Success);
        }
        self.host_files.insert(
            handle,
            HostFile {
                file,
                offset: 0,
                explicit_offsets: true,
            },
        );
        crate::windows::set_last_error(0);
        (handle, GdkStatus::Success)
    }

    fn gameinput_call(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<GdkCall, GdkError> {
        const E_NOTIMPL: u64 = 0x8000_4001;
        const GAMEINPUT_E_DEVICE_NOT_FOUND: u64 = 0x838a_0002;
        const GAMEINPUT_E_READING_NOT_FOUND: u64 = 0x838a_0003;
        let (value, status) = match function {
            "GameInputCreate" => self.gameinput_create(memory, arguments)?,
            "QueryInterface" => self.gameinput_query_interface(memory, arguments)?,
            "AddRef" => self.gameinput_add_ref(arguments),
            "Release" => self.gameinput_release(arguments),
            "GetCurrentTimestamp" => {
                if self.gameinput_pointer(arguments).is_none() {
                    (E_INVALIDARG, GdkStatus::Success)
                } else {
                    (
                        self.gameinput_epoch.elapsed().as_micros() as u64,
                        GdkStatus::Success,
                    )
                }
            }
            "GetCurrentReading" | "GetNextReading" | "GetPreviousReading" => {
                if self.gameinput_pointer(arguments).is_none() {
                    (E_INVALIDARG, GdkStatus::Success)
                } else {
                    let out = arguments
                        .get(if function == "GetCurrentReading" {
                            3
                        } else {
                            4
                        })
                        .copied()
                        .unwrap_or(0);
                    let reference = arguments.get(1).copied().unwrap_or(0);
                    if out == 0 {
                        (E_POINTER, GdkStatus::Success)
                    } else if function != "GetCurrentReading" && reference == 0 {
                        write_pointer(memory, out, 0)?;
                        (E_INVALIDARG, GdkStatus::Success)
                    } else {
                        write_pointer(memory, out, 0)?;
                        (GAMEINPUT_E_READING_NOT_FOUND, GdkStatus::Success)
                    }
                }
            }
            "GetTemporalReading" => {
                // Microsoft's v0 documentation states this method was never implemented and
                // returns E_NOTIMPL. Its published parameter lists conflict, so do not read or
                // write any suspected output pointer.
                if self.gameinput_pointer(arguments).is_none() {
                    (E_INVALIDARG, GdkStatus::Success)
                } else {
                    (E_NOTIMPL, GdkStatus::Success)
                }
            }
            "FindDeviceFromId"
            | "FindDeviceFromObject"
            | "FindDeviceFromPlatformHandle"
            | "FindDeviceFromPlatformString" => {
                let lookup = arguments.get(1).copied().unwrap_or(0);
                if self.gameinput_pointer(arguments).is_none() || lookup == 0 {
                    if let Some(pointer) = arguments.get(2).copied().filter(|pointer| *pointer != 0)
                    {
                        write_pointer(memory, pointer, 0)?;
                    }
                    (E_INVALIDARG, GdkStatus::Success)
                } else {
                    let out = arguments.get(2).copied().unwrap_or(0);
                    if out == 0 {
                        (E_POINTER, GdkStatus::Success)
                    } else {
                        write_pointer(memory, out, 0)?;
                        (GAMEINPUT_E_DEVICE_NOT_FOUND, GdkStatus::Success)
                    }
                }
            }
            "RegisterReadingCallback"
            | "RegisterDeviceCallback"
            | "RegisterGuideButtonCallback"
            | "RegisterKeyboardLayoutCallback" => {
                self.gameinput_register_callback(memory, function, arguments)?
            }
            "CreateDispatcher" => {
                // `_COM_Outptr_`: a failure must clear the caller's pointer, never leave a stale
                // dispatcher behind. Dispatching has no work with an empty device list, but a
                // dispatcher object would still need a wait handle and lifetime contract, so it
                // is explicitly unsupported until a real one is implemented.
                let out = arguments.get(1).copied().unwrap_or(0);
                if out == 0 {
                    (E_POINTER, GdkStatus::Success)
                } else {
                    write_pointer(memory, out, 0)?;
                    (E_NOTIMPL, GdkStatus::Success)
                }
            }
            "CreateAggregateDevice" => {
                let out = arguments.get(2).copied().unwrap_or(0);
                if out == 0 {
                    (E_POINTER, GdkStatus::Success)
                } else {
                    write_pointer(memory, out, 0)?;
                    (E_NOTIMPL, GdkStatus::Success)
                }
            }
            "StopCallback" => self.gameinput_stop_callback(arguments),
            "UnregisterCallback" => self.gameinput_unregister_callback(arguments),
            "EnableOemDeviceSupport" => {
                // A void configuration call. There is no OEM device transport on the host, so
                // this provider does not pretend the feature was enabled.
                (
                    0,
                    GdkStatus::NotSupported("OEM GameInput devices are not modelled"),
                )
            }
            "SetFocusPolicy" => {
                if self.gameinput_pointer(arguments).is_none() {
                    (E_INVALIDARG, GdkStatus::Success)
                } else {
                    // A void call: retain the requested policy so it is observable and is not a
                    // silent success that discarded the title's state.
                    self.gameinput_focus_policy = arguments.get(1).copied().unwrap_or(0);
                    (0, GdkStatus::Success)
                }
            }
            _ => {
                return Ok(GdkCall {
                    value: 0,
                    status: GdkStatus::NotSupported(
                        "the requested GameInput method is not modelled",
                    ),
                })
            }
        };
        Ok(GdkCall { value, status })
    }

    /// Creates the per-process legacy v0 `IGameInput` singleton. Its device list is genuinely
    /// empty: the vtable has real IUnknown, timestamp, callback-token and no-reading/no-device
    /// results. No controller is invented, so `GetCurrentReading` returns the documented
    /// `READING_NOT_FOUND` failure. The raw `GameInputCreate` export is the legacy v0 entry point;
    /// a v2 caller's inline wrapper would ask this object for the incompatible v2 IID and receive
    /// `E_NOINTERFACE` rather than a mis-typed vtable.
    fn gameinput_create(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let out = arguments.first().copied().unwrap_or(0);
        if out == 0 {
            return Ok((E_POINTER, GdkStatus::Success));
        }
        if let Some(object) = self.gameinput_object {
            // A final Release has invalidated the interface, but the process-wide service is
            // still the same object. A fresh GameInputCreate hands out a fresh reference to it.
            write_pointer(memory, out, object)?;
            self.gameinput_refs = self.gameinput_refs.saturating_add(1);
            return Ok((0, GdkStatus::Success));
        }
        let vtable_bytes = (GAMEINPUT_METHODS.len() as u64) * 8;
        let (storage, status) = self.virtual_alloc(memory, &[0, 16 + vtable_bytes])?;
        if !status.is_success() {
            // The export's contract is an HRESULT, so a real allocation failure is reported as
            // E_OUTOFMEMORY instead of being folded into E_INVALIDARG.
            write_pointer(memory, out, 0)?;
            return Ok((0x8007_000e, GdkStatus::Success));
        }
        let vtable = storage + 16;
        for (index, _) in GAMEINPUT_METHODS.iter().enumerate() {
            let slot = vtable + (index as u64) * 8;
            memory
                .write(slot, &gameinput_token(index).to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(slot, 8))?;
        }
        memory
            .write(storage, &vtable.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(storage, 8))?;
        // Publish the pointer before committing the singleton. If the guest supplied an invalid
        // output address, the call fails as a host memory error without leaving an object that a
        // later create could reuse with an untracked reference.
        write_pointer(memory, out, storage)?;
        // The object is runtime-owned, exactly like the XThreading object: the title may not pass
        // its storage to `XMemVirtualFree` and have the vtable reused underneath it.
        let page = (16 + vtable_bytes).saturating_add(ALLOCATION_GRANULARITY - 1)
            & !(ALLOCATION_GRANULARITY - 1);
        self.internal_allocations.push((storage, page));
        // The service object is process-lifetime, like the XThreading object. `Release` records
        // live references but does not reclaim its guest heap block; a later `GameInputCreate`
        // returns this same singleton, matching the process-wide input service.
        self.gameinput_object = Some(storage);
        self.gameinput_refs = 1;
        Ok((0, GdkStatus::Success))
    }

    /// Registers a callback token for the empty device/reading set. No callback can fire while
    /// there are no matching devices, which is the correct observable behaviour for this system.
    /// The token is nevertheless real: it is nonzero, unique, retained, and removed by the
    /// matching stop/unregister call.
    fn gameinput_register_callback(
        &mut self,
        memory: &mut dyn Memory,
        function: &str,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const GAMEINPUT_E_DEVICE_NOT_FOUND: u64 = 0x838a_0002;
        if self.gameinput_pointer(arguments).is_none() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        // The v0 reading callback's fourth argument is a float in XMM3. The helper below reads
        // only integer/stack positions, but context/callback/token start at position four, so
        // their stack indices remain 4/5/6 even though `GdkImport` does not read XMM3.
        let (method, context_index, callback_index, out_index) = match function {
            "RegisterReadingCallback" => ("RegisterReadingCallback", 4, 5, 6),
            "RegisterDeviceCallback" => ("RegisterDeviceCallback", 5, 6, 7),
            "RegisterGuideButtonCallback" => ("RegisterGuideButtonCallback", 2, 3, 4),
            "RegisterKeyboardLayoutCallback" => ("RegisterKeyboardLayoutCallback", 2, 3, 4),
            _ => return Ok((E_INVALIDARG, GdkStatus::Success)),
        };
        let out = arguments.get(out_index).copied().unwrap_or(0);
        let device = arguments.get(1).copied().unwrap_or(0);
        let callback = arguments.get(callback_index).copied().unwrap_or(0);
        if callback == 0 {
            if out != 0 {
                write_pointer(memory, out, 0)?;
            }
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if device != 0 {
            // The provider has no device objects. A caller cannot legitimately name one here,
            // and a stale pointer must not be accepted as if a device existed.
            if out != 0 {
                write_pointer(memory, out, 0)?;
            }
            return Ok((GAMEINPUT_E_DEVICE_NOT_FOUND, GdkStatus::Success));
        }
        // GameInputEnumerationKind is 0, 1 or 2. With an empty device set, even blocking
        // enumeration has no work to wait for, so registration completes synchronously.
        if function == "RegisterDeviceCallback" && arguments.get(4).copied().unwrap_or(0) > 2 {
            if out != 0 {
                write_pointer(memory, out, 0)?;
            }
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        // Microsoft documents a hard limit of 64 registered GameInput callbacks, regardless of
        // type. A hostile or buggy guest must not grow the map past that documented capacity.
        const MAX_GAMEINPUT_CALLBACKS: usize = 64;
        if self.gameinput_callbacks.len() >= MAX_GAMEINPUT_CALLBACKS {
            if out != 0 {
                write_pointer(memory, out, 0)?;
            }
            return Ok((0x8007_000e, GdkStatus::Success)); // E_OUTOFMEMORY
        }
        let mut token = self.next_gameinput_callback_token.max(1);
        while token == 0 || self.gameinput_callbacks.contains_key(&token) {
            token = token.wrapping_add(1).max(1);
        }
        self.next_gameinput_callback_token = token.wrapping_add(1).max(1);
        self.gameinput_callbacks.insert(
            token,
            GameInputCallback {
                method,
                device,
                context: arguments.get(context_index).copied().unwrap_or(0),
                function: callback,
                stopped: false,
            },
        );
        if out != 0 {
            if let Err(error) = write_pointer(memory, out, token) {
                self.gameinput_callbacks.remove(&token);
                return Err(error);
            }
        }
        if trace_enabled() {
            eprintln!(
                "[GAMEINPUT] registered {method} token=0x{token:x} context=0x{:x} callback=0x{callback:x}",
                arguments.get(context_index).copied().unwrap_or(0)
            );
        }
        Ok((0, GdkStatus::Success))
    }

    /// `StopCallback`: removes a token without waiting for callback execution. No callback can
    /// currently be executing because the empty device set never produces one.
    fn gameinput_stop_callback(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.gameinput_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        let token = arguments.get(1).copied().unwrap_or(0);
        if let Some(callback) = self.gameinput_callbacks.get_mut(&token) {
            callback.stopped = true;
        }
        (0, GdkStatus::Success)
    }

    /// Legacy v0 `UnregisterCallback(token, timeoutInMicroseconds)` returns whether the token was
    /// found. The timeout is irrelevant here because no callback is running or waiting.
    fn gameinput_unregister_callback(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.gameinput_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        let token = arguments.get(1).copied().unwrap_or(0);
        let removed = token != 0 && self.gameinput_callbacks.remove(&token).is_some();
        (u64::from(removed), GdkStatus::Success)
    }

    fn gameinput_pointer(&self, arguments: &[u64]) -> Option<u64> {
        if self.gameinput_refs == 0 {
            return None;
        }
        let this = arguments.first().copied().unwrap_or(0);
        (Some(this) == self.gameinput_object).then_some(this)
    }

    fn gameinput_query_interface(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const E_NOINTERFACE: u64 = 0x8000_4002;
        let Some(this) = self.gameinput_pointer(arguments) else {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        };
        let interface = arguments.get(1).copied().unwrap_or(0);
        let out = arguments.get(2).copied().unwrap_or(0);
        if interface == 0 {
            if out != 0 {
                write_pointer(memory, out, 0)?;
            }
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if out == 0 {
            return Ok((E_POINTER, GdkStatus::Success));
        }
        let id = read_guid(memory, interface)?;
        if id != GAMEINPUT_ID && id != IID_IUNKNOWN {
            write_pointer(memory, out, 0)?;
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        write_pointer(memory, out, this)?;
        self.gameinput_refs = self.gameinput_refs.saturating_add(1);
        Ok((0, GdkStatus::Success))
    }

    fn gameinput_add_ref(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.gameinput_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        self.gameinput_refs = self.gameinput_refs.saturating_add(1);
        (u64::from(self.gameinput_refs), GdkStatus::Success)
    }

    fn gameinput_release(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.gameinput_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        self.gameinput_refs = self.gameinput_refs.saturating_sub(1);
        if self.gameinput_refs == 0 {
            // Final Release destroys the interface's registrations. The guest storage remains
            // reserved because it is process-owned, but no token survives into a later create.
            self.gameinput_callbacks.clear();
        }
        (u64::from(self.gameinput_refs), GdkStatus::Success)
    }

    fn threading_object_pointer(&self, arguments: &[u64]) -> Option<u64> {
        let this = arguments.first().copied().unwrap_or(0);
        (Some(this) == self.threading_object).then_some(this)
    }

    fn object_query_interface(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const E_NOINTERFACE: u64 = 0x8000_4002;
        let Some(this) = self.threading_object_pointer(arguments) else {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        };
        let interface_pointer = arguments.get(1).copied().unwrap_or(0);
        let out_pointer = arguments.get(2).copied().unwrap_or(0);
        if interface_pointer == 0 || out_pointer == 0 {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let interface_id = read_guid(memory, interface_pointer)?;
        if interface_id != XTHREADING_ID && interface_id != IID_IUNKNOWN {
            write_pointer(memory, out_pointer, 0)?;
            return Ok((E_NOINTERFACE, GdkStatus::Success));
        }
        self.threading_refs = self.threading_refs.saturating_add(1);
        write_pointer(memory, out_pointer, this)?;
        Ok((0, GdkStatus::Success))
    }

    fn object_add_ref(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.threading_object_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        self.threading_refs = self.threading_refs.saturating_add(1);
        (u64::from(self.threading_refs), GdkStatus::Success)
    }

    /// The object is a process-lifetime singleton, so a release to zero keeps the storage while
    /// the documented uninitialize rules still allow a later release.
    fn object_release(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.threading_object_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        self.threading_refs = self.threading_refs.saturating_sub(1);
        (u64::from(self.threading_refs), GdkStatus::Success)
    }

    fn set_time_sensitive(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        // COM call: argument 0 is `this`, the boolean value is argument 1.
        if self.threading_object_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        let value = arguments.get(1).copied().unwrap_or(0) != 0;
        self.set_time_sensitive_for(crate::windows::current_thread_id(), value);
        (0, GdkStatus::Success)
    }

    fn is_time_sensitive(&self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.threading_object_pointer(arguments).is_none() {
            return (0, GdkStatus::InvalidParameter);
        }
        (
            u64::from(self.time_sensitive_for(crate::windows::current_thread_id())),
            GdkStatus::Success,
        )
    }

    fn assert_not_time_sensitive(&self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.threading_object_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        if self.time_sensitive_for(crate::windows::current_thread_id()) {
            (0x8000_ffff, GdkStatus::Success)
        } else {
            (0, GdkStatus::Success)
        }
    }

    fn set_time_sensitive_for(&mut self, thread: u32, value: bool) {
        if value {
            self.time_sensitive_threads.insert(thread);
        } else {
            self.time_sensitive_threads.remove(&thread);
        }
    }

    fn time_sensitive_for(&self, thread: u32) -> bool {
        self.time_sensitive_threads.contains(&thread)
    }

    /// `XTaskQueueCreate(workMode, completionMode, &queue)`. The modes are recorded and an
    /// opaque handle is returned; this runtime has no worker pool, so a queue starts empty and
    /// can only be observed, duplicated or closed. Callback submission is refused explicitly.
    fn task_queue_create(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        if self.threading_object_pointer(arguments).is_none() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let work_mode = arguments.get(1).copied().unwrap_or(0);
        let completion_mode = arguments.get(2).copied().unwrap_or(0);
        let out_pointer = arguments.get(3).copied().unwrap_or(0);
        if out_pointer == 0 || work_mode > 3 || completion_mode > 3 {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        // Immediate (3) is a real enum value, but it runs the callback on the submitting
        // thread and this runtime has no callback execution. Refuse it as unsupported rather
        // than misreporting a valid mode as an invalid parameter.
        if work_mode == 3 || completion_mode == 3 {
            return Ok((
                0,
                GdkStatus::NotSupported("the Immediate task-queue dispatch mode is not modelled"),
            ));
        }
        let queue = self.next_task_queue_handle;
        self.next_task_queue_handle = self.next_task_queue_handle.saturating_add(0x10);
        self.task_queues.insert(
            queue,
            TaskQueueState {
                work_mode: work_mode as u32,
                completion_mode: completion_mode as u32,
                refs: 1,
                work_port: queue + 1,
                completion_port: queue + 2,
                terminated: false,
            },
        );
        self.task_queue_handles.insert(queue, queue);
        write_pointer(memory, out_pointer, queue)?;
        Ok((0, GdkStatus::Success))
    }

    /// `XTaskQueueGetPort(queue, port, &portHandle)`: port 0 is the work port, port 1 the
    /// completion port, as in the GDK enumeration.
    fn task_queue_get_port(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        if self.threading_object_pointer(arguments).is_none() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let queue = arguments.get(1).copied().unwrap_or(0);
        let port = arguments.get(2).copied().unwrap_or(0);
        let out_pointer = arguments.get(3).copied().unwrap_or(0);
        let Some(state) = self.task_queue(queue) else {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        };
        let Some(handle) = (match port {
            0 => Some(state.work_port),
            1 => Some(state.completion_port),
            _ => None,
        }) else {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        };
        if out_pointer == 0 {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        write_pointer(memory, out_pointer, handle)?;
        Ok((0, GdkStatus::Success))
    }

    fn task_queue_duplicate(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        if self.threading_object_pointer(arguments).is_none() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let queue = arguments.get(1).copied().unwrap_or(0);
        let out_pointer = arguments.get(2).copied().unwrap_or(0);
        let Some(id) = self.task_queue_handles.get(&queue).copied() else {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        };
        if out_pointer == 0 {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let duplicate = self.next_task_queue_handle;
        self.next_task_queue_handle = self.next_task_queue_handle.saturating_add(0x10);
        if let Some(state) = self.task_queues.get_mut(&id) {
            state.refs = state.refs.saturating_add(1);
        }
        self.task_queue_handles.insert(duplicate, id);
        write_pointer(memory, out_pointer, duplicate)?;
        Ok((0, GdkStatus::Success))
    }

    fn task_queue_dispatch(&self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.threading_object_pointer(arguments).is_none() {
            return (0, GdkStatus::InvalidParameter);
        }
        let queue = arguments.get(1).copied().unwrap_or(0);
        let port = arguments.get(2).copied().unwrap_or(0);
        if self.task_queue(queue).is_none() || port > 1 {
            return (0, GdkStatus::InvalidParameter);
        }
        // A created queue has no submitted callbacks, so there is nothing to dispatch.
        (0, GdkStatus::Success)
    }

    fn task_queue_close(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.threading_object_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        let queue = arguments.get(1).copied().unwrap_or(0);
        let Some(id) = self.task_queue_handles.remove(&queue) else {
            return (0, GdkStatus::Success);
        };
        let refs = self.task_queues.get_mut(&id).map(|state| {
            state.refs = state.refs.saturating_sub(1);
            state.refs
        });
        if refs == Some(0) {
            self.task_queues.remove(&id);
            self.task_queue_handles.retain(|_, target| *target != id);
        }
        if self.current_task_queue == queue {
            self.current_task_queue = 0;
        }
        (0, GdkStatus::Success)
    }

    fn task_queue_terminate(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        if self.threading_object_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        let queue = arguments.get(1).copied().unwrap_or(0);
        // GDK order is `(queue, wait, callbackContext, callback)`, so argument 3 is the context
        // and argument 4 is the callback.
        let callback = arguments.get(4).copied().unwrap_or(0);
        let Some(state) = self.task_queue_mut(queue) else {
            return (
                0,
                GdkStatus::NotSupported("an unknown task queue handle cannot be terminated"),
            );
        };
        if callback != 0 {
            return (
                0,
                GdkStatus::NotSupported("a task-queue termination callback cannot be dispatched"),
            );
        }
        state.terminated = true;
        (0, GdkStatus::Success)
    }

    fn current_task_queue(
        &self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        // COM call: argument 0 is `this`, the out pointer is argument 1.
        if self.threading_object_pointer(arguments).is_none() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let out_pointer = arguments.get(1).copied().unwrap_or(0);
        if out_pointer == 0 {
            return Ok((0x8007_0057, GdkStatus::Success));
        }
        memory
            .write(out_pointer, &self.current_task_queue.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(out_pointer, 8))?;
        Ok((0, GdkStatus::Success))
    }

    /// `RegisterAppStateChangeNotification(routine, context, &registration)` from the Process
    /// State Manager API set. The registration is stored and can be unregistered; the routine is
    /// never invoked because this runtime has no suspend, resume or terminate transitions.
    fn register_app_state_notification(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const ERROR_INVALID_PARAMETER: u64 = 87;
        let routine = arguments.first().copied().unwrap_or(0);
        let context = arguments.get(1).copied().unwrap_or(0);
        let out_pointer = arguments.get(2).copied().unwrap_or(0);
        if routine == 0 || out_pointer == 0 {
            return Ok((ERROR_INVALID_PARAMETER, GdkStatus::Success));
        }
        let registration = self.next_app_state_handle;
        self.next_app_state_handle = self.next_app_state_handle.saturating_add(1).max(1);
        self.app_state_notifications
            .insert(registration, (routine, context));
        write_pointer(memory, out_pointer, registration)?;
        Ok((0, GdkStatus::Success))
    }

    fn unregister_app_state_notification(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        const ERROR_INVALID_PARAMETER: u64 = 87;
        let registration = arguments.first().copied().unwrap_or(0);
        if self.app_state_notifications.remove(&registration).is_none() {
            return (ERROR_INVALID_PARAMETER, GdkStatus::Success);
        }
        (0, GdkStatus::Success)
    }

    /// `RegisterAppConstrainedChangeNotification(routine, context, &registration)`: the same
    /// recorded-but-never-fired contract as the app-state notification, for the resource
    /// constrained-mode transition a desktop runtime does not have.
    fn register_app_constrained_notification(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const ERROR_INVALID_PARAMETER: u64 = 87;
        let routine = arguments.first().copied().unwrap_or(0);
        let context = arguments.get(1).copied().unwrap_or(0);
        let out_pointer = arguments.get(2).copied().unwrap_or(0);
        if routine == 0 || out_pointer == 0 {
            return Ok((ERROR_INVALID_PARAMETER, GdkStatus::Success));
        }
        let registration = self.next_app_state_handle;
        self.next_app_state_handle = self.next_app_state_handle.saturating_add(1).max(1);
        self.app_constrained_notifications
            .insert(registration, (routine, context));
        write_pointer(memory, out_pointer, registration)?;
        Ok((0, GdkStatus::Success))
    }

    fn unregister_app_constrained_notification(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        const ERROR_INVALID_PARAMETER: u64 = 87;
        let registration = arguments.first().copied().unwrap_or(0);
        if self
            .app_constrained_notifications
            .remove(&registration)
            .is_none()
        {
            return (ERROR_INVALID_PARAMETER, GdkStatus::Success);
        }
        (0, GdkStatus::Success)
    }

    fn set_current_task_queue(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        // COM call: argument 0 is `this`, the queue handle is argument 1.
        if self.threading_object_pointer(arguments).is_none() {
            return (E_INVALIDARG, GdkStatus::Success);
        }
        let handle = arguments.get(1).copied().unwrap_or(0);
        if handle != 0 && self.task_queue(handle).is_none() {
            return (0x8007_0057, GdkStatus::Success);
        }
        self.current_task_queue = handle;
        (0, GdkStatus::Success)
    }

    fn task_queue_is_empty(&self, arguments: &[u64]) -> (u64, GdkStatus) {
        // COM call: argument 0 is `this`, the queue handle is argument 1.
        if self.threading_object_pointer(arguments).is_none() {
            return (0, GdkStatus::InvalidParameter);
        }
        let handle = arguments.get(1).copied().unwrap_or(0);
        if handle != 0 && self.task_queue(handle).is_some() {
            // A created queue has no submitted callbacks, so it is empty.
            (1, GdkStatus::Success)
        } else {
            // A null or unknown handle is not an empty queue.
            (0, GdkStatus::InvalidParameter)
        }
    }

    fn write_title_id(
        &mut self,
        memory: &mut dyn Memory,
        pointer: u64,
    ) -> Result<(u64, GdkStatus), GdkError> {
        if pointer == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let bytes = self.title_id.to_le_bytes();
        memory
            .write(pointer, &bytes)
            .map_err(|_| GdkError::GuestMemory(pointer, bytes.len()))?;
        Ok((0, GdkStatus::Success))
    }

    /// A pointer to a CRT-owned 32-bit setting. The value lives in the same guest heap the title
    /// can dereference; the allocation is reused so repeated `__p__` calls return one address.
    fn crt_global(
        &mut self,
        memory: &mut dyn Memory,
        commode: bool,
    ) -> Result<(u64, GdkStatus), GdkError> {
        let existing = if commode { self.commode } else { self.fmode };
        if let Some(pointer) = existing {
            return Ok((pointer, GdkStatus::Success));
        }
        let (pointer, status) = self.virtual_alloc(memory, &[0, 8])?;
        if !status.is_success() {
            return Ok((0, status));
        }
        memory
            .write(pointer, &0_u32.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(pointer, 4))?;
        if commode {
            self.commode = Some(pointer);
        } else {
            self.fmode = Some(pointer);
        }
        Ok((pointer, GdkStatus::Success))
    }

    /// Records a CRT onexit callback. The runtime has no process-exit hook yet, so this is a
    /// real registration (the address is retained and inspectable) but not a claim that shutdown
    /// callbacks have run.
    fn register_onexit(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let function = arguments.get(1).copied().unwrap_or(0);
        if function == 0 {
            return (0, GdkStatus::InvalidParameter);
        }
        self.onexit.push(function);
        (0, GdkStatus::Success)
    }

    /// Registers a function with the CRT's atexit list. `_crt_atexit` takes the callback as its
    /// first argument, unlike `_register_onexit_function`, whose first argument is the table.
    fn register_crt_atexit(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let function = arguments.first().copied().unwrap_or(0);
        if function == 0 {
            return (0, GdkStatus::InvalidParameter);
        }
        self.onexit.push(function);
        (0, GdkStatus::Success)
    }

    /// Records a callback for the CRT's per-thread exit list. The runtime runs one guest thread
    /// and has no thread-exit hook yet, so the address is retained and inspectable but the
    /// callback is not invoked. It is deliberately kept out of `onexit`, which models the
    /// process-exit list, because Windows invokes these on a different event.
    fn register_thread_local_exe_atexit(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let function = arguments.first().copied().unwrap_or(0);
        if function == 0 {
            return (0, GdkStatus::InvalidParameter);
        }
        self.tls_atexit.push(function);
        (0, GdkStatus::Success)
    }

    /// Materialises the command line in guest memory once and returns the stable pointer Windows
    /// callers expect. ANSI strings are NUL-terminated bytes; wide strings are UTF-16 code units.
    fn command_line_pointer(
        &mut self,
        memory: &mut dyn Memory,
        wide: bool,
    ) -> Result<u64, GdkError> {
        let cached = if wide {
            self.command_line_w
        } else {
            self.command_line_a
        };
        if let Some(pointer) = cached {
            return Ok(pointer);
        }
        let bytes: Vec<u8> = if wide {
            let mut bytes = Vec::with_capacity((self.command_line.len() + 1) * 2);
            for unit in self.command_line.encode_utf16() {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes.extend_from_slice(&0_u16.to_le_bytes());
            bytes
        } else {
            let mut bytes = self.command_line.as_bytes().to_vec();
            bytes.push(0);
            bytes
        };
        let (pointer, status) =
            self.virtual_alloc(memory, &[0, bytes.len() as u64, 0x3000, 0x04])?;
        if !status.is_success() {
            return Err(GdkError::GuestMemory(0, bytes.len()));
        }
        memory
            .write(pointer, &bytes)
            .map_err(|_| GdkError::GuestMemory(pointer, bytes.len()))?;
        if wide {
            self.command_line_w = Some(pointer);
        } else {
            self.command_line_a = Some(pointer);
        }
        Ok(pointer)
    }

    /// Acquires an SRW lock in exclusive or shared mode. A conflicting holder blocks on Windows;
    /// this handler reports `Contended` so the dispatcher can wait without holding the GDK mutex.
    /// The try form correctly returns FALSE instead of waiting.
    fn acquire_srw_lock(
        &mut self,
        arguments: &[u64],
        exclusive: bool,
        try_only: bool,
    ) -> (u64, GdkStatus) {
        let pointer = arguments.first().copied().unwrap_or(0);
        if pointer == 0 {
            return (0, GdkStatus::InvalidParameter);
        }
        let current = std::thread::current().id();
        let state = self.srw_locks.entry(pointer).or_default();
        if exclusive {
            if state.exclusive == Some(current) {
                return if try_only {
                    (0, GdkStatus::Success)
                } else {
                    (
                        0,
                        GdkStatus::NotSupported("an SRW exclusive lock is not recursive"),
                    )
                };
            }
            if state.exclusive.is_some() || state.shared != 0 {
                return if try_only {
                    (0, GdkStatus::Success)
                } else {
                    (0, GdkStatus::Contended)
                };
            }
            state.exclusive = Some(current);
        } else {
            if state.exclusive == Some(current) {
                return if try_only {
                    (0, GdkStatus::Success)
                } else {
                    (
                        0,
                        GdkStatus::NotSupported(
                            "a shared SRW acquisition while holding exclusive is not recursive",
                        ),
                    )
                };
            }
            if state.exclusive.is_some() {
                return if try_only {
                    (0, GdkStatus::Success)
                } else {
                    (0, GdkStatus::Contended)
                };
            }
            state.shared = state.shared.saturating_add(1);
        }
        (u64::from(try_only), GdkStatus::Success)
    }

    /// Releases an SRW lock previously acquired by this host thread. Releasing a lock the
    /// caller does not hold is an error, not a silent success.
    fn release_srw_lock(&mut self, arguments: &[u64], exclusive: bool) -> (u64, GdkStatus) {
        let pointer = arguments.first().copied().unwrap_or(0);
        if pointer == 0 {
            return (0, GdkStatus::InvalidParameter);
        }
        let current = std::thread::current().id();
        let Some(state) = self.srw_locks.get_mut(&pointer) else {
            return (0, GdkStatus::InvalidParameter);
        };
        if exclusive {
            if state.exclusive != Some(current) {
                return (0, GdkStatus::InvalidParameter);
            }
            state.exclusive = None;
        } else {
            if state.shared == 0 {
                return (0, GdkStatus::InvalidParameter);
            }
            state.shared -= 1;
        }
        (0, GdkStatus::Success)
    }

    /// `WSAStartup(version, &WSADATA)`: reports the requested Winsock version, the highest
    /// supported one (2.2), a description and status, and counts the startup. A version below
    /// 2.0 is refused with `WSAVERNOTSUPPORTED`, exactly as Winsock does.
    fn wsa_startup(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const WSAVERNOTSUPPORTED: u64 = 10092;
        const WSAEFAULT: u64 = 10014;
        let version = arguments.first().copied().unwrap_or(0) as u16;
        let data_pointer = arguments.get(1).copied().unwrap_or(0);
        if data_pointer == 0 {
            return Ok((WSAEFAULT, GdkStatus::Success));
        }
        if version < 0x0002 {
            return Ok((WSAVERNOTSUPPORTED, GdkStatus::Success));
        }
        // `WSADATA` is 408 bytes on x64: WORD wVersion, WORD wHighVersion, char
        // szDescription[257], char szSystemStatus[129], u16 iMaxSockets, u16 iMaxUdpDg,
        // padding, char* lpVendorInfo.
        let mut data = [0_u8; 408];
        data[0..2].copy_from_slice(&version.min(0x0202).to_le_bytes());
        data[2..4].copy_from_slice(&0x0202_u16.to_le_bytes());
        let description = b"Elvora Winsock 2.0\0";
        data[4..4 + description.len()].copy_from_slice(description);
        let status = b"Running\0";
        data[261..261 + status.len()].copy_from_slice(status);
        memory
            .write(data_pointer, &data)
            .map_err(|_| GdkError::GuestMemory(data_pointer, data.len()))?;
        self.winsock_started = self.winsock_started.saturating_add(1);
        Ok((0, GdkStatus::Success))
    }

    fn wsa_cleanup(&mut self) -> (u64, GdkStatus) {
        const WSANOTINITIALISED: u32 = 10093;
        if self.winsock_started == 0 {
            self.wsa_last_error = WSANOTINITIALISED;
            // Winsock returns SOCKET_ERROR (-1) and reports the reason through the last error;
            // it does not return the error number itself.
            return (u64::from(u32::MAX), GdkStatus::Success);
        }
        self.winsock_started -= 1;
        (0, GdkStatus::Success)
    }

    fn wsa_set_last_error(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        self.wsa_last_error = arguments.first().copied().unwrap_or(0) as u32;
        (0, GdkStatus::Success)
    }

    /// The CRT's `__p___argv`: a lazily materialised `char**` array in guest memory. The first
    /// element is the program path, later elements are the command-line tail split on ASCII
    /// whitespace (the runtime currently launches the image with no additional arguments).
    fn crt_argv(&mut self, memory: &mut dyn Memory) -> Result<u64, GdkError> {
        self.materialise_crt_argv(memory)?;
        Ok(self.argv_cell.unwrap_or(0))
    }

    /// The CRT's `__p___argc`: a pointer to the 32-bit argument count next to the argv block.
    fn crt_argc(&mut self, memory: &mut dyn Memory) -> Result<u64, GdkError> {
        self.materialise_crt_argv(memory)?;
        Ok(self.argc_cell.unwrap_or(0))
    }

    fn materialise_crt_argv(&mut self, memory: &mut dyn Memory) -> Result<(), GdkError> {
        if self.argv_cell.is_some() && self.argc_cell.is_some() {
            return Ok(());
        }
        let program = self
            .image_path
            .clone()
            .unwrap_or_else(|| program_name(&self.command_line).to_owned());
        let tail = winmain_arguments(&self.command_line).to_owned();
        let arguments: Vec<String> = tail.split_ascii_whitespace().map(str::to_owned).collect();
        let mut layout = Vec::with_capacity(1 + arguments.len());
        let mut cursor = program.len() as u64 + 1;
        layout.push(0_u64);
        for argument in &arguments {
            cursor = align_eight(cursor);
            layout.push(cursor);
            cursor += argument.len() as u64 + 1;
        }
        let array_offset = align_eight(cursor);
        let cell_offset = array_offset + (layout.len() as u64 + 1) * 8;
        let argc_offset = cell_offset + 8;
        let total = argc_offset + 4;
        let (base, status) = self.virtual_alloc(memory, &[0, total])?;
        if !status.is_success() {
            return Err(GdkError::InvalidParameter(
                "the GDK heap cannot hold the CRT argv block".to_owned(),
            ));
        }
        write_c_string(memory, base, &program)?;
        for (index, argument) in arguments.iter().enumerate() {
            let offset = layout[index + 1];
            write_c_string(memory, base + offset, argument)?;
        }
        let array = base + array_offset;
        write_pointer(memory, array, base)?;
        for index in 0..arguments.len() {
            write_pointer(
                memory,
                array + (index as u64 + 1) * 8,
                base + layout[index + 1],
            )?;
        }
        write_pointer(memory, array + (arguments.len() as u64 + 1) * 8, 0)?;
        let cell = base + cell_offset;
        write_pointer(memory, cell, array)?;
        let argc = base + argc_offset;
        let count = u32::try_from(arguments.len() + 1).unwrap_or(u32::MAX);
        memory
            .write(argc, &count.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(argc, 4))?;
        let page = total.saturating_add(ALLOCATION_GRANULARITY - 1) & !(ALLOCATION_GRANULARITY - 1);
        self.internal_allocations.push((base, page));
        self.argv_cell = Some(cell);
        self.argc_cell = Some(argc);
        Ok(())
    }

    /// Materialises the WinMain command line: the ANSI command line with the program name
    /// removed, matching what `_get_narrow_winmain_command_line` returns. With the image path
    /// and no guest arguments this is an empty string, not the program name again.
    fn winmain_command_line_pointer(&mut self, memory: &mut dyn Memory) -> Result<u64, GdkError> {
        if let Some(pointer) = self.winmain_command_line_a {
            return Ok(pointer);
        }
        let mut bytes = winmain_arguments(&self.command_line).as_bytes().to_vec();
        bytes.push(0);
        let (pointer, status) =
            self.virtual_alloc(memory, &[0, bytes.len() as u64, 0x3000, 0x04])?;
        if !status.is_success() {
            return Err(GdkError::GuestMemory(0, bytes.len()));
        }
        memory
            .write(pointer, &bytes)
            .map_err(|_| GdkError::GuestMemory(pointer, bytes.len()))?;
        self.winmain_command_line_a = Some(pointer);
        Ok(pointer)
    }

    /// Records the GPU virtual-address policy the title requests before device creation. The
    /// caller supplies a 32-byte zeroed block whose only defined field is the 4 GiB segment count
    /// at +4. This is a real policy registration, not a device: unknown fields, a null pointer,
    /// or a count outside the two supported console modes are rejected instead of returning S_OK.
    fn configure_virtual_memory(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let pointer = arguments.first().copied().unwrap_or(0);
        if pointer == 0 {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        let mut block = [0_u8; 32];
        memory
            .read(pointer, &mut block)
            .map_err(|_| GdkError::GuestMemory(pointer, 32))?;
        let count = u32::from_le_bytes(block[4..8].try_into().expect("count field"));
        if block[..4] != [0; 4] || block[8..] != [0; 24] || !matches!(count, 3 | 4) {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        if let Some(existing) = self.virtual_memory_config {
            if existing != count {
                return Ok((E_INVALIDARG, GdkStatus::Success));
            }
            return Ok((0, GdkStatus::Success));
        }
        #[cfg(target_os = "macos")]
        if self.d3d12.set_virtual_memory_segments(count).is_err() {
            return Ok((E_INVALIDARG, GdkStatus::Success));
        }
        self.virtual_memory_config = Some(count);
        Ok((0, GdkStatus::Success))
    }

    pub fn virtual_memory_config(&self) -> Option<u32> {
        self.virtual_memory_config
    }

    pub fn onexit_functions(&self) -> &[u64] {
        &self.onexit
    }

    /// Callbacks registered through `_register_thread_local_exe_atexit_callback`. The runtime
    /// does not model thread exit yet; this is what was registered, not what has run.
    pub fn thread_exit_functions(&self) -> &[u64] {
        &self.tls_atexit
    }

    fn config_thread_locale(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let mode = arguments.first().copied().unwrap_or(0) as u32;
        let previous = self.thread_locale;
        if mode == u32::MAX {
            return (u64::from(previous), GdkStatus::Success);
        }
        if mode > 2 {
            return (u64::from(u32::MAX), GdkStatus::InvalidParameter);
        }
        self.thread_locale = mode;
        (u64::from(previous), GdkStatus::Success)
    }

    /// Records the main image base so `GetModuleHandle(NULL)` returns the real guest image.
    pub fn set_image_base(&mut self, image_base: u64) {
        self.image_base = image_base;
    }

    fn get_module_handle(
        &mut self,
        memory: &dyn Memory,
        arguments: &[u64],
        wide: bool,
    ) -> Result<(u64, GdkStatus), GdkError> {
        let name_pointer = arguments.first().copied().unwrap_or(0);
        if name_pointer == 0 {
            return Ok(if self.image_base == 0 {
                (0, GdkStatus::InvalidParameter)
            } else {
                (self.image_base, GdkStatus::Success)
            });
        }
        let name = if wide {
            read_wide_string(memory, name_pointer)?
        } else {
            read_ansi_string(memory, name_pointer)?
        };
        let lower = name.to_ascii_lowercase();
        if !self.can_provide(&lower) {
            crate::windows::set_last_error(126); // ERROR_MOD_NOT_FOUND
            return Ok((0, GdkStatus::Success));
        }
        if let Some((_, handle)) = self
            .modules
            .iter()
            .find(|(module, _)| module.eq_ignore_ascii_case(&lower))
        {
            return Ok((*handle, GdkStatus::Success));
        }
        // HMODULEs are opaque. These values are stable for the process, never dereferenced as
        // memory, and deliberately outside the guest address ranges used by the loader.
        let handle = 0x7ff0_0000_0000_u64 + ((self.modules.len() as u64 + 1) * 0x1000);
        self.modules.push((lower, handle));
        Ok((handle, GdkStatus::Success))
    }

    /// `LoadLibraryExW`: a provider module this runtime can answer for returns the same stable
    /// handle `GetModuleHandleW` uses, which is what makes a following `GetProcAddress` work.
    /// The main image resolves to its base. Anything else is not a loaded module and reports
    /// ERROR_MOD_NOT_FOUND; this runtime does not map foreign PE files, so it never returns a
    /// handle it cannot back with real exports.
    fn load_library_ex(
        &mut self,
        memory: &dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        self.load_library(memory, arguments.first().copied().unwrap_or(0), true)
    }

    fn load_library_w(
        &mut self,
        memory: &dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        self.load_library(memory, arguments.first().copied().unwrap_or(0), true)
    }

    fn load_library_a(
        &mut self,
        memory: &dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        self.load_library(memory, arguments.first().copied().unwrap_or(0), false)
    }

    fn load_library(
        &mut self,
        memory: &dyn Memory,
        name_pointer: u64,
        wide: bool,
    ) -> Result<(u64, GdkStatus), GdkError> {
        const ERROR_MOD_NOT_FOUND: u32 = 126;
        if name_pointer == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let name = if wide {
            read_wide_string(memory, name_pointer)?
        } else {
            read_ansi_string(memory, name_pointer)?
        };
        let lower = name.to_ascii_lowercase();
        let basename = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
        if self.image_base != 0 {
            if let Some(path) = self.image_path.as_deref() {
                let image = path
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(path)
                    .to_ascii_lowercase();
                if basename == image {
                    return Ok((self.image_base, GdkStatus::Success));
                }
            }
        }
        if let Some((_, handle)) = self
            .modules
            .iter()
            .find(|(module, _)| module.eq_ignore_ascii_case(basename))
        {
            return Ok((*handle, GdkStatus::Success));
        }
        if !self.can_provide(basename) {
            crate::windows::set_last_error(ERROR_MOD_NOT_FOUND);
            return Ok((0, GdkStatus::Success));
        }
        let handle = 0x7ff0_0000_0000_u64 + ((self.modules.len() as u64 + 1) * 0x1000);
        self.modules.push((basename.to_owned(), handle));
        crate::windows::set_last_error(0);
        Ok((handle, GdkStatus::Success))
    }

    /// Resolves a dynamic export only when the dispatcher installed a host-call token for it. An
    /// unknown name returns NULL with ERROR_PROC_NOT_FOUND; it never returns an unmapped pointer
    /// or a token with no handler.
    fn get_proc_address(
        &mut self,
        memory: &dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let module = arguments.first().copied().unwrap_or(0);
        let name_pointer = arguments.get(1).copied().unwrap_or(0);
        if module == 0 || name_pointer == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let Some((module_name, _)) = self
            .modules
            .iter()
            .find(|(_, handle)| *handle == module)
            .cloned()
        else {
            crate::windows::set_last_error(6); // ERROR_INVALID_HANDLE
            return Ok((0, GdkStatus::Success));
        };
        let name = read_ansi_string(memory, name_pointer)?;
        self.dynamic_requests
            .push((module_name.clone(), name.clone()));
        // A shipped image owns its module: return the export's real guest address. Only when the
        // module has no image does the host-call token table answer.
        if let Some(index) = self.support_exports.as_deref() {
            if let crate::exports::Lookup::Found(found) =
                index.lookup(&module_name, crate::exports::SymbolRef::Name(&name))
            {
                if trace_enabled() {
                    eprintln!(
                        "[DYNAMIC] {}!{} -> guest export 0x{:x}",
                        module_name, name, found.address
                    );
                }
                crate::windows::set_last_error(0);
                return Ok((found.address, GdkStatus::Success));
            }
        }
        if let Some(token) = self
            .dynamic_exports
            .get(&(normalize_module(&module_name), name.clone()))
            .copied()
        {
            if trace_enabled() {
                eprintln!("[DYNAMIC] {}!{} -> token 0x{:x}", module_name, name, token);
            }
            crate::windows::set_last_error(0);
            return Ok((token, GdkStatus::Success));
        }
        if trace_enabled() {
            eprintln!("[DYNAMIC] {}!{} -> no handler", module_name, name);
        }
        crate::windows::set_last_error(127); // ERROR_PROC_NOT_FOUND
        Ok((0, GdkStatus::Success))
    }

    pub fn dynamic_export_requests(&self) -> &[(String, String)] {
        &self.dynamic_requests
    }

    /// Registers the guest-callable tokens the dispatcher installed for dynamic exports. Keys
    /// use the normalized module name (no `.dll`, lower case).
    pub(crate) fn set_dynamic_exports(&mut self, exports: HashMap<(String, String), u64>) {
        self.dynamic_exports = exports;
    }

    /// Makes the support images' export tables available to `LoadLibraryEx` and
    /// `GetProcAddress`, so a dynamic lookup can reach real guest code.
    pub fn set_support_exports(&mut self, exports: Arc<crate::exports::ExportIndex>) {
        self.support_exports = Some(exports);
    }

    /// Whether a module name has a provider: a host module or a loaded support image.
    fn can_provide(&self, module: &str) -> bool {
        is_provider_module(module)
            || self
                .support_exports
                .as_ref()
                .is_some_and(|index| index.contains_module(module))
    }

    pub(crate) fn enter_critical_section(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let pointer = arguments.first().copied().unwrap_or(0);
        if pointer == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let current = std::thread::current().id();
        let state = self.critical_sections.entry(pointer).or_default();
        match state.owner {
            None => {
                state.owner = Some(current);
                state.recursion = 1;
            }
            Some(owner) if owner == current => {
                state.recursion = state.recursion.saturating_add(1);
            }
            Some(_) => return Ok((0, GdkStatus::Contended)),
        }
        let recursion = state.recursion;
        memory
            .write(pointer + 8, &(-1_i32).to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(pointer + 8, 4))?;
        memory
            .write(pointer + 12, &recursion.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(pointer + 12, 4))?;
        memory
            .write(pointer + 16, &u64::MAX.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(pointer + 16, 8))?;
        Ok((0, GdkStatus::Success))
    }

    pub(crate) fn leave_critical_section(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let pointer = arguments.first().copied().unwrap_or(0);
        let current = std::thread::current().id();
        let Some(state) = self.critical_sections.get_mut(&pointer) else {
            return Ok((0, GdkStatus::InvalidParameter));
        };
        if state.owner != Some(current) || state.recursion == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        state.recursion -= 1;
        if state.recursion == 0 {
            state.owner = None;
        }
        let recursion = state.recursion;
        memory
            .write(pointer + 12, &recursion.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(pointer + 12, 4))?;
        if recursion == 0 {
            memory
                .write(pointer + 16, &0_u64.to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(pointer + 16, 8))?;
        }
        Ok((0, GdkStatus::Success))
    }

    fn delete_critical_section(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let pointer = arguments.first().copied().unwrap_or(0);
        self.critical_sections.remove(&pointer);
        memory
            .write(pointer, &[0_u8; 40])
            .map_err(|_| GdkError::GuestMemory(pointer, 40))?;
        Ok((0, GdkStatus::Success))
    }

    /// `RegQueryValueExW` answers one synthesised value: the OEM `ConsoleMode` DWORD the CRT
    /// probes during startup. Every other value is absent, as it is in the empty registry this
    /// layer models. `lpcbData`, `lpType` and the data are all DWORD-sized, so each write is four
    /// bytes.
    ///
    /// The value is [OEM_CONSOLE_MODE]: a synthetic console type, not a real registry reading.
    fn reg_query_value(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const ERROR_FILE_NOT_FOUND: u64 = 2;
        const ERROR_INVALID_HANDLE: u64 = 6;
        const ERROR_INVALID_PARAMETER: u64 = 87;
        const ERROR_MORE_DATA: u64 = 234;
        const REG_DWORD: u32 = 4;
        const OEM_KEY: &str = "Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM";

        let key = arguments.first().copied().unwrap_or(0);
        let value_name_pointer = arguments.get(1).copied().unwrap_or(0);
        let type_pointer = arguments.get(3).copied().unwrap_or(0);
        let data_pointer = arguments.get(4).copied().unwrap_or(0);
        let size_pointer = arguments.get(5).copied().unwrap_or(0);
        if size_pointer == 0 {
            return Ok((ERROR_INVALID_PARAMETER, GdkStatus::Success));
        }
        let value_name = if value_name_pointer == 0 {
            String::new()
        } else {
            read_wide_string(memory, value_name_pointer)?
        };
        if trace_enabled() {
            eprintln!(
                "[REGQUERY] key=0x{key:x} value_name={value_name:?} type_ptr=0x{type_pointer:x} data_ptr=0x{data_pointer:x} size_ptr=0x{size_pointer:x}"
            );
        }
        let console_mode = self
            .registry_handles
            .get(&key)
            .is_some_and(|(hive, subkey)| {
                *hive == 0x8000_0002
                    && subkey.eq_ignore_ascii_case(OEM_KEY)
                    && value_name.eq_ignore_ascii_case("ConsoleMode")
            });
        if !console_mode {
            let status = if self.registry_handles.contains_key(&key) {
                ERROR_FILE_NOT_FOUND
            } else {
                ERROR_INVALID_HANDLE
            };
            return Ok((status, GdkStatus::Success));
        }

        // Read the caller's buffer size first: writing a value into a smaller buffer would
        // corrupt guest memory, and passing NULL data is a size query.
        let mut raw_size = [0_u8; 4];
        memory
            .read(size_pointer, &mut raw_size)
            .map_err(|_| GdkError::GuestMemory(size_pointer, 4))?;
        let available = u32::from_le_bytes(raw_size);
        if data_pointer != 0 && available < REG_DWORD {
            memory
                .write(size_pointer, &REG_DWORD.to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(size_pointer, 4))?;
            return Ok((ERROR_MORE_DATA, GdkStatus::Success));
        }
        if type_pointer != 0 {
            memory
                .write(type_pointer, &REG_DWORD.to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(type_pointer, 4))?;
        }
        if data_pointer != 0 {
            memory
                .write(data_pointer, &OEM_CONSOLE_MODE.to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(data_pointer, 4))?;
        }
        memory
            .write(size_pointer, &REG_DWORD.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(size_pointer, 4))?;
        Ok((0, GdkStatus::Success))
    }

    /// `RegCloseKey` forgets a synthetic handle; a later query through it is invalid, as it
    /// would be on Windows.
    fn reg_close_key(&mut self, arguments: &[u64]) -> Result<(u64, GdkStatus), GdkError> {
        const ERROR_INVALID_HANDLE: u64 = 6;
        let handle = arguments.first().copied().unwrap_or(0);
        if self.registry_handles.remove(&handle).is_some() {
            Ok((0, GdkStatus::Success))
        } else {
            Ok((ERROR_INVALID_HANDLE, GdkStatus::Success))
        }
    }

    /// The runtime exposes a synthetic registry: predefined hive handles are accepted, the
    /// requested key is recorded for diagnostics, and each open key receives a handle that
    /// `RegQueryValueExW` resolves back to it. This is an HLE stub, not a registry.
    fn reg_open_key(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        const ERROR_INVALID_PARAMETER: u64 = 87;
        const PREDEFINED: [u64; 7] = [
            0x8000_0000,
            0x8000_0001,
            0x8000_0002,
            0x8000_0003,
            0x8000_0004,
            0x8000_0005,
            0x8000_0006,
        ];
        let hive = arguments.first().copied().unwrap_or(0);
        let subkey_pointer = arguments.get(1).copied().unwrap_or(0);
        let output_pointer = arguments.get(2).copied().unwrap_or(0);
        if trace_enabled() {
            eprintln!(
                "[REGENTRY] hive=0x{:x} subkey_ptr=0x{:x} out_ptr=0x{:x}",
                hive, subkey_pointer, output_pointer
            );
        }
        if !PREDEFINED.contains(&(hive as u32 as u64)) || subkey_pointer == 0 || output_pointer == 0
        {
            return Ok((ERROR_INVALID_PARAMETER, GdkStatus::Success));
        }
        let subkey = read_wide_string(memory, subkey_pointer)?;
        if trace_enabled() {
            eprintln!("[REG] hive=0x{:x} subkey={}", hive, subkey);
        }
        self.registry_requests.push((hive, subkey.clone()));
        let fake_handle = self.next_registry_handle;
        self.next_registry_handle = self.next_registry_handle.wrapping_add(1).max(1);
        memory
            .write(output_pointer, &fake_handle.to_le_bytes())
            .map_err(|_| GdkError::GuestMemory(output_pointer, 8))?;
        self.registry_handles
            .insert(fake_handle, (hive as u32 as u64, subkey));
        Ok((0, GdkStatus::Success))
    }

    pub fn registry_requests(&self) -> &[(u64, String)] {
        &self.registry_requests
    }

    /// Appends a call made outside this layer (kernel32 thread APIs), so diagnostics keep the
    /// guest's call order.
    pub fn record(&mut self, module: &str, function: &str, status: GdkStatus) {
        self.push_call(normalize_module(module), function.to_owned(), status);
    }

    fn push_call(&mut self, module: String, function: String, status: GdkStatus) {
        if status.reason().is_some() {
            self.unsupported_calls = self.unsupported_calls.saturating_add(1);
        }
        if self.calls.len() >= MAX_CALL_RECORDS {
            self.calls.remove(0);
            self.calls_dropped = self.calls_dropped.saturating_add(1);
        }
        self.calls.push(CallRecord {
            module,
            function,
            status,
        });
    }

    /// Keeps live allocations so they can still be freed, but bounds retained freed history.
    fn push_allocation(&mut self, allocation: Allocation) {
        if self.allocations.len() >= MAX_ALLOCATION_RECORDS {
            if let Some(index) = self.allocations.iter().position(|entry| entry.freed) {
                self.allocations.remove(index);
                self.allocation_history_dropped = self.allocation_history_dropped.saturating_add(1);
            }
        }
        self.allocations.push(allocation);
    }

    fn virtual_alloc(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        self.allocation_requests += 1;
        let hint = arguments.first().copied().unwrap_or(0);
        let size = arguments.get(1).copied().unwrap_or(0);
        if trace_enabled() {
            eprintln!(
                "[VMEM] hint=0x{hint:x} size=0x{size:x} type=0x{:x} protect=0x{:x} align=0x{:x}",
                arguments.get(2).copied().unwrap_or(0),
                arguments.get(3).copied().unwrap_or(0),
                arguments.get(4).copied().unwrap_or(0)
            );
        }
        if size == 0 {
            return self.failed_allocation(GdkStatus::InvalidParameter);
        }
        if self.heap_size == 0 {
            return self.failed_allocation(GdkStatus::OutOfMemory);
        }
        let Some(aligned) = size
            .checked_add(ALLOCATION_GRANULARITY - 1)
            .map(|size| size & !(ALLOCATION_GRANULARITY - 1))
        else {
            return self.failed_allocation(GdkStatus::InvalidParameter);
        };
        // Type bit 0x2000_0000 marks graphics memory: even small requests belong in the shared
        // guest space, not the 8 MiB GDK heap. The large windows are the same class.
        if aligned >= GPU_RESERVATION_THRESHOLD
            || arguments.get(2).copied().unwrap_or(0) & 0x2000_0000 != 0
        {
            return self.reserve_gpu_window(aligned);
        }
        let offset = if hint != 0 {
            // A fixed-address request is honoured only at a granularity boundary inside this
            // heap, and only when that exact range is currently free.
            let Some(offset) = hint.checked_sub(self.heap_base) else {
                return self.failed_allocation(GdkStatus::NotSupported(
                    "a fixed address outside the GDK heap",
                ));
            };
            if !offset.is_multiple_of(ALLOCATION_GRANULARITY)
                || offset
                    .checked_add(aligned)
                    .is_none_or(|end| end > self.heap_size)
            {
                return self.failed_allocation(GdkStatus::NotSupported(
                    "a fixed address outside the GDK heap",
                ));
            }
            if !self.is_free(offset, aligned) {
                return self.failed_allocation(GdkStatus::InvalidParameter);
            }
            offset
        } else {
            let Some(offset) = self
                .free
                .iter()
                .find(|run| run.size >= aligned)
                .map(|run| run.offset)
            else {
                return self.failed_allocation(GdkStatus::OutOfMemory);
            };
            offset
        };
        let guest = self.heap_base + offset;
        if !self.take_range(offset, aligned) {
            return self.failed_allocation(GdkStatus::OutOfMemory);
        }
        // VirtualAlloc commit semantics return zeroed pages. The loader zeroes the initial heap,
        // but a freed block reused by this free list would otherwise expose stale guest data.
        if let Err(error) = zero_guest(memory, guest, aligned) {
            self.release_range(offset, aligned);
            return Err(error);
        }
        self.push_allocation(Allocation {
            guest,
            offset,
            size: aligned,
            freed: false,
        });
        self.used = self.used.saturating_add(aligned);
        self.peak_used = self.peak_used.max(self.used);
        Ok((guest, GdkStatus::Success))
    }

    fn failed_allocation(&mut self, status: GdkStatus) -> Result<(u64, GdkStatus), GdkError> {
        self.allocation_failures += 1;
        Ok((0, status))
    }

    /// The default `XMemAlloc`/`XMemAllocDefault` heap hook. Only the zero/default attribute set
    /// is modelled: that is a genuine heap allocation with the existing 64 KiB granularity. A
    /// title that asks for a graphics/physical page class gets an explicit refusal rather than a
    /// normal heap pointer disguised as another memory type.
    fn default_xmem_alloc(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let size = arguments.first().copied().unwrap_or(0);
        let attributes = arguments.get(1).copied().unwrap_or(0);
        if attributes != 0 {
            return self.failed_allocation(GdkStatus::NotSupported(
                "XMemAlloc attributes other than the default heap are not modelled",
            ));
        }
        let (pointer, status) = self.virtual_alloc(memory, &[0, size, 0, 0])?;
        Ok((if status.is_success() { pointer } else { 0 }, status))
    }

    /// The default `XMemFree`/`XMemFreeDefault` hook. The pointer, not the attribute word, owns
    /// the allocation; an invalid pointer is reported rather than silently ignored.
    fn default_xmem_free(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let address = arguments.first().copied().unwrap_or(0);
        if address == 0 {
            return (0, GdkStatus::Success);
        }
        let (_, status) = self.virtual_free(&[address, 0, 0]);
        (0, status)
    }

    /// Reserves a GPU-scale window in the unified guest space. This is a reservation, not a
    /// promise that 24 GiB of host RAM is resident: the region is lazy, so host pages are
    /// committed only when the guest or the graphics backend touches them, and untouched pages
    /// return zero. The guest-visible base is a real mapping the interpreter can read and write.
    fn reserve_gpu_window(&mut self, size: u64) -> Result<(u64, GdkStatus), GdkError> {
        let Some(space) = self.space.clone() else {
            return self.failed_allocation(GdkStatus::NotSupported(
                "GPU virtual memory needs the loaded image's guest space",
            ));
        };
        let region = space
            .with(|space| {
                space.allocate_lazy(
                    size,
                    ALLOCATION_GRANULARITY,
                    Protection::ReadWrite,
                    RegionKind::Heap,
                    "gpu virtual reservation",
                )
            })
            .map_err(|error| {
                if trace_enabled() {
                    eprintln!("[VMEM] reserve 0x{size:x} failed: {error}");
                }
                GdkError::GuestMemory(0, usize::try_from(size).unwrap_or(usize::MAX))
            })?;
        match region {
            Ok(region) => {
                if trace_enabled() {
                    eprintln!(
                        "[VMEM] gpu reservation -> 0x{:x} size=0x{:x}",
                        region.start, region.len
                    );
                }
                self.virtual_allocations.push((region.start, region.len));
                // GPU windows are virtual reservations, not GDK-heap allocations. Count the
                // request once (the caller already counted it) and keep heap peak/used separate.
                Ok((region.start, GdkStatus::Success))
            }
            Err(error) => {
                if trace_enabled() {
                    eprintln!("[VMEM] allocate 0x{size:x} failed: {error:?}");
                }
                self.failed_allocation(GdkStatus::OutOfMemory)
            }
        }
    }

    fn virtual_free(&mut self, arguments: &[u64]) -> (u64, GdkStatus) {
        let address = arguments.first().copied().unwrap_or(0);
        let size = arguments.get(1).copied().unwrap_or(0);
        let free_type = arguments.get(2).copied().unwrap_or(0);
        // Windows accepts this documented no-op form of MEM_RELEASE.
        if address == 0 && size == 0 && free_type & 0x8000 != 0 {
            return (1, GdkStatus::Success);
        }
        if let Some(index) = self
            .virtual_allocations
            .iter()
            .position(|(base, _)| *base == address)
        {
            let unmapped = self.space.as_ref().map(|space| {
                space
                    .with(|space| space.unmap(address))
                    .ok()
                    .and_then(Result::ok)
                    .is_some()
            });
            if unmapped == Some(true) {
                self.virtual_allocations.remove(index);
                self.free_requests += 1;
                return (1, GdkStatus::Success);
            }
            // Keep the reservation tracked when the host refuses the unmap, so the guest can
            // retry the correct free instead of losing the address.
            return (0, GdkStatus::Success);
        }
        if self
            .internal_allocations
            .iter()
            .any(|(base, length)| address >= *base && address < base.saturating_add(*length))
        {
            return (
                0,
                GdkStatus::NotSupported("runtime-owned guest memory cannot be freed by the title"),
            );
        }
        let Some(offset) = address.checked_sub(self.heap_base) else {
            return (0, GdkStatus::InvalidParameter);
        };
        let Some(allocation) = self
            .allocations
            .iter_mut()
            .find(|allocation| allocation.offset == offset && !allocation.freed)
        else {
            return (0, GdkStatus::InvalidParameter);
        };
        let size = allocation.size;
        allocation.freed = true;
        self.used = self.used.saturating_sub(size);
        self.release_range(offset, size);
        self.free_requests += 1;
        (1, GdkStatus::Success)
    }

    /// `RegisterClassExA/W(const WNDCLASSEX*)`: validates the 80-byte x64 structure, reads its
    /// class name from guest memory and returns a stable atom. No native window is created here;
    /// that would be a separate, explicitly modelled step.
    fn register_class_ex(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
        wide: bool,
    ) -> Result<(u64, GdkStatus), GdkError> {
        const WNDCLASSEX_BYTES: usize = 80;
        const ERROR_INVALID_PARAMETER: u32 = 87;
        const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
        let structure = arguments.first().copied().unwrap_or(0);
        if structure == 0 {
            crate::windows::set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        }
        let mut bytes = [0_u8; WNDCLASSEX_BYTES];
        if memory.read(structure, &mut bytes).is_err() {
            crate::windows::set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        }
        let size = u32::from_le_bytes(bytes[0..4].try_into().expect("cbSize"));
        if size != WNDCLASSEX_BYTES as u32 {
            crate::windows::set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        }
        let name_pointer = u64::from_le_bytes(bytes[64..72].try_into().expect("class name"));
        let wnd_proc = u64::from_le_bytes(bytes[8..16].try_into().expect("window procedure"));
        if wnd_proc == 0 {
            crate::windows::set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        }
        if name_pointer == 0 {
            crate::windows::set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        }
        let name = if wide {
            read_wide_string(memory, name_pointer)
        } else {
            read_latin1_string(memory, name_pointer)
        };
        let Ok(name) = name else {
            crate::windows::set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        };
        if name.is_empty() {
            crate::windows::set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        }
        if self.window_classes.contains_key(&name) {
            crate::windows::set_last_error(ERROR_CLASS_ALREADY_EXISTS);
            return Ok((0, GdkStatus::Success));
        }
        let atom = self.next_window_atom;
        self.next_window_atom = self.next_window_atom.saturating_add(1);
        self.window_classes
            .insert(name, RegisteredClass { atom, wnd_proc });
        crate::windows::set_last_error(0);
        Ok((atom, GdkStatus::Success))
    }

    /// `CreateWindowExA/W`: creates a virtual window for a registered class. The handle is stable
    /// guest state and can be queried by the title's window path; no native window exists yet.
    fn create_window_ex(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
        wide: bool,
    ) -> Result<(u64, GdkStatus), GdkError> {
        const ERROR_INVALID_PARAMETER: u32 = 87;
        const ERROR_CANNOT_FIND_WND_CLASS: u32 = 1407;
        let ex_style = arguments.first().copied().unwrap_or(0) as u32;
        let class_pointer = arguments.get(1).copied().unwrap_or(0);
        let title_pointer = arguments.get(2).copied().unwrap_or(0);
        let style = arguments.get(3).copied().unwrap_or(0) as u32;
        // Win32 leaves the default client size to the system. With no native screen on this path,
        // a deterministic 1280x720 client is used instead of treating CW_USEDEFAULT as a negative
        // signed dimension.
        const CW_USEDEFAULT: u32 = 0x8000_0000;
        const DEFAULT_WIDTH: i32 = 1280;
        const DEFAULT_HEIGHT: i32 = 720;
        let width_raw = arguments.get(6).copied().unwrap_or(0) as u32;
        let height_raw = arguments.get(7).copied().unwrap_or(0) as u32;
        let width = if width_raw == CW_USEDEFAULT {
            DEFAULT_WIDTH
        } else {
            width_raw as i32
        };
        let height = if height_raw == CW_USEDEFAULT {
            DEFAULT_HEIGHT
        } else {
            height_raw as i32
        };
        let class = if class_pointer == 0 {
            None
        } else if let Some(atom) = class_atom(class_pointer) {
            self.window_classes
                .iter()
                .find(|(_, class)| class.atom == atom)
                .map(|(name, _)| name.clone())
        } else if wide {
            read_wide_string(memory, class_pointer).ok()
        } else {
            read_latin1_string(memory, class_pointer).ok()
        };
        let Some(class) = class.filter(|class| !class.is_empty()) else {
            crate::windows::set_last_error(if class_pointer == 0 {
                ERROR_INVALID_PARAMETER
            } else {
                ERROR_CANNOT_FIND_WND_CLASS
            });
            return Ok((0, GdkStatus::Success));
        };
        if !self.window_classes.contains_key(&class) {
            crate::windows::set_last_error(ERROR_CANNOT_FIND_WND_CLASS);
            return Ok((0, GdkStatus::Success));
        }
        let title = if title_pointer == 0 {
            String::new()
        } else {
            let title = if wide {
                read_wide_string(memory, title_pointer)
            } else {
                read_latin1_string(memory, title_pointer)
            };
            let Ok(title) = title else {
                crate::windows::set_last_error(ERROR_INVALID_PARAMETER);
                return Ok((0, GdkStatus::Success));
            };
            title
        };
        let handle = self.next_window_handle;
        self.next_window_handle = self.next_window_handle.saturating_add(0x10);
        self.windows.insert(
            handle,
            VirtualWindow {
                class,
                title,
                ex_style,
                style,
                width,
                height,
            },
        );
        crate::windows::set_last_error(0);
        Ok((handle, GdkStatus::Success))
    }

    /// `ShowWindow(hwnd, command)`: updates the virtual window's visibility and returns its
    /// previous state, matching the BOOL Win32 contract. It does not create a native surface.
    fn show_window(&mut self, arguments: &[u64]) -> Result<(u64, GdkStatus), GdkError> {
        const SW_HIDE: u32 = 0;
        let handle = arguments.first().copied().unwrap_or(0);
        let command = arguments.get(1).copied().unwrap_or(0) as u32;
        let Some(window) = self.windows.get_mut(&handle) else {
            crate::windows::set_last_error(1400); // ERROR_INVALID_WINDOW_HANDLE
            return Ok((0, GdkStatus::Success));
        };
        let previous = u64::from(window.style & WS_VISIBLE != 0);
        if command == SW_HIDE {
            window.style &= !WS_VISIBLE;
        } else {
            window.style |= WS_VISIBLE;
        }
        crate::windows::set_last_error(0);
        Ok((previous, GdkStatus::Success))
    }

    /// `GetClientRect(hwnd, RECT*)`: the virtual window's client area is its full size.
    fn get_client_rect(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let rectangle = arguments.get(1).copied().unwrap_or(0);
        let Some(window) = self.windows.get(&handle) else {
            crate::windows::set_last_error(1400);
            return Ok((0, GdkStatus::Success));
        };
        if rectangle == 0 {
            crate::windows::set_last_error(87);
            return Ok((0, GdkStatus::Success));
        }
        let mut bytes = [0_u8; 16];
        bytes[8..12].copy_from_slice(&window.width.to_le_bytes());
        bytes[12..16].copy_from_slice(&window.height.to_le_bytes());
        memory
            .write(rectangle, &bytes)
            .map_err(|_| GdkError::GuestMemory(rectangle, 16))?;
        crate::windows::set_last_error(0);
        Ok((1, GdkStatus::Success))
    }

    /// `GetWindowTextLengthA/W`: the stored title's ANSI byte or UTF-16 unit count.
    fn get_window_text_length(&self, arguments: &[u64], wide: bool) -> (u64, GdkStatus) {
        let handle = arguments.first().copied().unwrap_or(0);
        let Some(window) = self.windows.get(&handle) else {
            crate::windows::set_last_error(1400);
            return (0, GdkStatus::Success);
        };
        let length = if wide {
            window.title.encode_utf16().count()
        } else {
            ansi_bytes(&window.title).len()
        };
        crate::windows::set_last_error(0);
        (length as u64, GdkStatus::Success)
    }

    /// `GetWindowTextA/W(hwnd, buffer, max_count)`: copies the title and a terminator, returning
    /// the number of characters copied without the terminator.
    fn get_window_text(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
        wide: bool,
    ) -> Result<(u64, GdkStatus), GdkError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let buffer = arguments.get(1).copied().unwrap_or(0);
        let capacity = arguments.get(2).copied().unwrap_or(0) as usize;
        let Some(window) = self.windows.get(&handle) else {
            crate::windows::set_last_error(1400);
            return Ok((0, GdkStatus::Success));
        };
        if buffer == 0 {
            crate::windows::set_last_error(87);
            return Ok((0, GdkStatus::Success));
        }
        let copied = write_window_string(memory, buffer, capacity, &window.title, wide)?;
        crate::windows::set_last_error(0);
        Ok((copied as u64, GdkStatus::Success))
    }

    /// `GetClassNameA/W(hwnd, buffer, max_count)`: copies the registered class name.
    fn get_class_name(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
        wide: bool,
    ) -> Result<(u64, GdkStatus), GdkError> {
        let handle = arguments.first().copied().unwrap_or(0);
        let buffer = arguments.get(1).copied().unwrap_or(0);
        let capacity = arguments.get(2).copied().unwrap_or(0) as usize;
        let Some(window) = self.windows.get(&handle) else {
            crate::windows::set_last_error(1400);
            return Ok((0, GdkStatus::Success));
        };
        if buffer == 0 {
            crate::windows::set_last_error(87);
            return Ok((0, GdkStatus::Success));
        }
        let copied = write_window_string(memory, buffer, capacity, &window.class, wide)?;
        crate::windows::set_last_error(0);
        Ok((copied as u64, GdkStatus::Success))
    }

    /// `GetWindowLongPtrA/W` for `GWLP_WNDPROC`, `GWL_STYLE`, `GWL_EXSTYLE` and `GWLP_USERDATA`.
    /// User data is zero until a setter is implemented; other indices report zero and
    /// `ERROR_INVALID_INDEX` rather than inventing data.
    fn get_window_long_ptr(&self, arguments: &[u64]) -> (u64, GdkStatus) {
        const GWLP_WNDPROC: i32 = -4;
        const GWL_STYLE: i32 = -16;
        const GWL_EXSTYLE: i32 = -20;
        const GWLP_USERDATA: i32 = -21;
        const ERROR_INVALID_INDEX: u32 = 1413;
        let handle = arguments.first().copied().unwrap_or(0);
        let index = arguments.get(1).copied().unwrap_or(0) as i32;
        let Some(window) = self.windows.get(&handle) else {
            crate::windows::set_last_error(1400);
            return (0, GdkStatus::Success);
        };
        match index {
            GWLP_WNDPROC => {
                let procedure = self
                    .window_classes
                    .get(&window.class)
                    .map(|class| class.wnd_proc)
                    .unwrap_or(0);
                crate::windows::set_last_error(0);
                (procedure, GdkStatus::Success)
            }
            GWL_STYLE => {
                crate::windows::set_last_error(0);
                (u64::from(window.style), GdkStatus::Success)
            }
            GWL_EXSTYLE => {
                crate::windows::set_last_error(0);
                (u64::from(window.ex_style), GdkStatus::Success)
            }
            GWLP_USERDATA => {
                crate::windows::set_last_error(0);
                (0, GdkStatus::Success)
            }
            _ => {
                crate::windows::set_last_error(ERROR_INVALID_INDEX);
                (0, GdkStatus::Success)
            }
        }
    }

    /// `XMemAllocatePhysicalPages(flags, *count, *pages)`: `count` is in/out (pages wanted,
    /// pages given) and `pages` receives 4 KiB frame numbers. The GPU page manager owns the
    /// section and frame assignment; this handler maps and writes the guest backing lazily, so a
    /// large section does not become resident before it is mapped.
    fn allocate_physical_pages(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let count_pointer = arguments.get(1).copied().unwrap_or(0);
        let pages_pointer = arguments.get(2).copied().unwrap_or(0);
        if count_pointer == 0 || pages_pointer == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let mut raw = [0_u8; 8];
        memory
            .read(count_pointer, &mut raw)
            .map_err(|_| GdkError::GuestMemory(count_pointer, 8))?;
        let pages = u64::from_le_bytes(raw);
        let reservation = match self.gpu_pages.plan_gdk_physical_pages(pages) {
            Ok(reservation) => reservation,
            Err(PageError::InvalidPageCount) => {
                let _ = memory.write(count_pointer, &0_u64.to_le_bytes());
                return Ok((0, GdkStatus::InvalidParameter));
            }
            Err(_) => {
                let _ = memory.write(count_pointer, &0_u64.to_le_bytes());
                return Ok((0, GdkStatus::OutOfMemory));
            }
        };
        let Some(space) = self.space.clone() else {
            let _ = memory.write(count_pointer, &0_u64.to_le_bytes());
            return Ok((
                0,
                GdkStatus::NotSupported("physical pages need the loaded image's guest space"),
            ));
        };
        let page_bytes = GPU_PAGE_BYTES as u64;
        let bytes = reservation.pages().saturating_mul(page_bytes);
        let region = space
            .with(|space| {
                space.allocate(
                    bytes,
                    page_bytes,
                    Protection::ReadWrite,
                    RegionKind::Heap,
                    "physical pages",
                )
            })
            .map_err(|_| GdkError::GuestMemory(0, usize::try_from(bytes).unwrap_or(usize::MAX)))?;
        let Ok(region) = region else {
            let _ = memory.write(count_pointer, &0_u64.to_le_bytes());
            return Ok((0, GdkStatus::OutOfMemory));
        };
        let numbers = reservation.frames();
        if let Err(error) = write_u64s(memory, pages_pointer, &numbers) {
            let _ = space.with(|space| space.unmap(region.start));
            let _ = memory.write(count_pointer, &0_u64.to_le_bytes());
            return Err(error);
        }
        if self
            .gpu_pages
            .commit_gdk_physical_pages(reservation, region.start)
            .is_err()
        {
            let _ = space.with(|space| space.unmap(region.start));
            let _ = memory.write(count_pointer, &0_u64.to_le_bytes());
            return Ok((0, GdkStatus::OutOfMemory));
        }
        Ok((1, GdkStatus::Success))
    }

    /// Releases the pages named by `XMemFreePhysicalPages`. Unknown or already-freed page
    /// numbers are ignored; a section is unmapped only after its last live page is freed, so a
    /// caller cannot invalidate a sibling page by freeing one number.
    fn free_physical_pages(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let count = arguments.first().copied().unwrap_or(0);
        let pages_pointer = arguments.get(1).copied().unwrap_or(0);
        if count == 0 {
            return Ok((1, GdkStatus::Success));
        }
        if pages_pointer == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let count =
            usize::try_from(count).map_err(|_| GdkError::GuestMemory(pages_pointer, usize::MAX))?;
        if count > (1 << 24) {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let Some(numbers) = read_u64s(memory, pages_pointer, count)? else {
            return Ok((0, GdkStatus::InvalidParameter));
        };
        let space = self.space.clone();
        let result = self
            .gpu_pages
            .free_gdk_physical_pages_with_unmap(&numbers, |base| {
                space.as_ref().is_none_or(|space| {
                    space
                        .with(|space| space.unmap(base))
                        .ok()
                        .and_then(Result::ok)
                        .is_some()
                })
            });
        match result {
            Ok(()) => Ok((1, GdkStatus::Success)),
            Err(PageError::GdkUnmapFailed) => Ok((
                0,
                GdkStatus::NotSupported("the host refused to unmap a physical-page section"),
            )),
            Err(_) => Ok((0, GdkStatus::OutOfMemory)),
        }
    }

    fn is_free(&self, offset: u64, size: u64) -> bool {
        self.free.iter().any(|run| {
            offset >= run.offset
                && offset
                    .checked_add(size)
                    .is_some_and(|end| end <= run.offset + run.size)
        })
    }

    /// Removes a free range, splitting the surrounding run. The caller has already verified it.
    fn take_range(&mut self, offset: u64, size: u64) -> bool {
        let Some(index) = self.free.iter().position(|run| {
            offset >= run.offset
                && offset
                    .checked_add(size)
                    .is_some_and(|end| end <= run.offset + run.size)
        }) else {
            return false;
        };
        let run = self.free.remove(index);
        let end = offset + size;
        if offset > run.offset {
            self.free.push(FreeRun {
                offset: run.offset,
                size: offset - run.offset,
            });
        }
        if end < run.offset + run.size {
            self.free.push(FreeRun {
                offset: end,
                size: run.offset + run.size - end,
            });
        }
        self.free.sort_by_key(|run| run.offset);
        true
    }

    fn release_range(&mut self, offset: u64, size: u64) {
        self.free.push(FreeRun { offset, size });
        self.free.sort_by_key(|run| run.offset);
        let mut merged: Vec<FreeRun> = Vec::with_capacity(self.free.len());
        for run in self.free.drain(..) {
            if let Some(previous) = merged.last_mut() {
                if previous.offset + previous.size == run.offset {
                    previous.size += run.size;
                    continue;
                }
            }
            merged.push(run);
        }
        self.free = merged;
    }

    fn get_stats(
        &mut self,
        memory: &mut dyn Memory,
        arguments: &[u64],
    ) -> Result<(u64, GdkStatus), GdkError> {
        let pointer = arguments.first().copied().unwrap_or(0);
        if pointer == 0 {
            return Ok((0, GdkStatus::InvalidParameter));
        }
        let stats = self.heap_stats();
        let mut bytes = [0_u8; 32];
        for (slot, value) in
            bytes
                .chunks_mut(8)
                .zip([stats.total, stats.used, stats.free, stats.largest_free])
        {
            slot.copy_from_slice(&value.to_le_bytes());
        }
        memory
            .write(pointer, &bytes)
            .map_err(|_| GdkError::GuestMemory(pointer, bytes.len()))?;
        Ok((0, GdkStatus::Success))
    }
}

/// Zeroes a guest allocation without creating one host buffer proportional to its size.
fn zero_guest(memory: &mut dyn Memory, address: u64, size: u64) -> Result<(), GdkError> {
    const CHUNK: usize = 4096;
    let zeroes = [0_u8; CHUNK];
    let mut done = 0_u64;
    while done < size {
        let chunk = usize::try_from((size - done).min(CHUNK as u64)).unwrap_or(CHUNK);
        let at = address + done;
        memory
            .write(at, &zeroes[..chunk])
            .map_err(|_| GdkError::GuestMemory(at, chunk))?;
        done += chunk as u64;
    }
    Ok(())
}

/// Whether `module` is one of the GDK modules this layer answers for.
pub fn is_gdk_module(module: &str) -> bool {
    let module = normalize_module(module);
    GDK_MODULES
        .iter()
        .any(|known| normalize_module(known) == module)
        || crate::windows::is_module(&module)
}

/// The stable `ws2_32.dll` ordinal table for the numbers this title imports. Windows has kept
/// these assignments from Winsock 2 through Windows 11 (checked against the public
/// `ws2_32.spec` and export tables); the loader uses this to give an ordinal-only import an
/// identity before the ordinary name-based provider lookup. An ordinal outside the table stays
/// unresolved rather than being bound to a guess.
pub fn ordinal_export(module: &str, ordinal: u16) -> Option<&'static str> {
    // GameInput's first export is GameInputCreate; the import by ordinal carries no name.
    if normalize_module(module) == "gameinput" {
        return (ordinal == 1).then_some("GameInputCreate");
    }
    if normalize_module(module) != "ws2_32" {
        return None;
    }
    Some(match ordinal {
        1 => "accept",
        2 => "bind",
        3 => "closesocket",
        4 => "connect",
        52 => "gethostbyname",
        111 => "WSAGetLastError",
        112 => "WSASetLastError",
        115 => "WSAStartup",
        116 => "WSACleanup",
        151 => "__WSAFDIsSet",
        _ => return None,
    })
}

/// Whether an export is implemented, so the loader can bind it or report why it cannot.
///
/// `d3d12_xs` exports bind because the layer answers every `D3D12X*` call with a structured
/// `NotSupported` result — the call is recorded, not silently replaced.
pub fn resolve_export(module: &str, function: &str) -> Result<(), String> {
    let module = normalize_module(module);
    if module == "gameinput" && function == "GameInputCreate" {
        return Ok(());
    }
    if module == "xcrdapi" && function == "DStorageGetFactory" {
        return Ok(());
    }
    // The UCRT heap exports are implemented by the CRT arena in this layer, not by the
    // stateless Windows table. Both the API-set name and msvcrt are accepted so an older
    // import table cannot bypass the allocator.
    if matches!(module.as_str(), "api-ms-win-crt-heap-l1-1-0" | "msvcrt")
        && matches!(
            function,
            "malloc"
                | "calloc"
                | "realloc"
                | "free"
                | "_malloc_base"
                | "_calloc_base"
                | "_realloc_base"
                | "_free_base"
        )
    {
        return Ok(());
    }
    if crate::windows::resolve_export(&module, function) {
        return Ok(());
    }
    let known = match module.as_str() {
        "xgameruntime" => matches!(
            function,
            "XGameRuntimeInitialize"
                | "XGameRuntimeUninitialize"
                | "XGameRuntimeIsInitialized"
                | "XGameGetXboxTitleId"
                | "XGameIsCurrentGameActive"
                | "XGameActivate"
                | "XGameDeactivate"
        ),
        "xmem" => matches!(
            function,
            "XMemVirtualAlloc" | "XMemVirtualFree" | "XMemGetStats"
        ),
        // Device creation and the virtual-memory policy have real handlers. Root-signature
        // serialization remains unresolved: those exports are not bound to a refusal or a
        // guessed object, so the loader cannot count them as ready.
        "d3d12_xs" => {
            function == "D3D12ConfigureVirtualMemoryX" || function == "D3D12XboxCreateDevice"
        }
        // The verified export and its observed first vtable slot. Unknown factory slots are not
        // exports; they are vtable entries answered explicitly with E_NOTIMPL.
        "xcrdapi" => function == "DStorageGetFactory",
        _ => crate::dispatch::is_thread_export(&module, function),
    };
    if known {
        Ok(())
    } else {
        Err("export is not in the Elvora GDK table".to_owned())
    }
}

/// Exports whose handler is real but deliberately narrower than the public contract. The loader
/// installs the handler token and reports the import as `Partial`; it never counts it as bound or
/// as a reason that the image is startable. This is the honest boundary for the default
/// `XMemAlloc`/`XMemFree` hooks: they model the default heap with the zero attribute word only,
/// not custom allocation hooks, physical pages, tools memory or working-set classes.
pub fn partial_export(module: &str, function: &str) -> Option<&'static str> {
    let module = normalize_module(module);
    if module == "xmem"
        && matches!(
            function,
            "XMemAlloc" | "XMemAllocDefault" | "XMemFree" | "XMemFreeDefault"
        )
    {
        return Some(
            "default-heap zero-attribute subset only; allocation hooks, non-heap attributes and physical/tools memory are not modelled",
        );
    }
    if module == "xmem"
        && matches!(
            function,
            "XMemAllocatePhysicalPages" | "XMemFreePhysicalPages"
        )
    {
        return Some(
            "real 64 KiB backing and page numbers; page mapping, scatter maps and GPU-visible aliasing are not implemented",
        );
    }
    if (module == "kernel32" || module.starts_with("api-ms-win-core-memory"))
        && matches!(function, "VirtualAlloc" | "VirtualFree")
    {
        return Some(
            "commit/reserve heap subset only; protection, decommit, fixed-address and full flag semantics are not modelled",
        );
    }
    None
}

/// `xmem.dll` and `D3D12_XS.DLL` name the same module; compare without case or extension.
pub fn normalize_module(module: &str) -> String {
    let lower = module.to_ascii_lowercase();
    lower.strip_suffix(".dll").unwrap_or(&lower).to_owned()
}

/// Returns the command-line text after the program name, honouring a quoted program path. This
/// is the `lpCmdLine` a Windows GUI process passes to WinMain.
/// Module names this runtime can answer at least one export for. `GetModuleHandleW` and
/// `LoadLibraryExW` must agree: a handle must never be handed out for a module with no
/// provider behind it.
fn is_provider_module(name: &str) -> bool {
    name == "kernel32.dll"
        || name == "kernel32"
        || name.starts_with("api-ms-win-")
        || name.starts_with("ext-ms-win-")
        || matches!(
            name,
            "xgameruntime.dll"
                | "xmem.dll"
                | "d3d12_xs.dll"
                | "chad.dll"
                | "xg_xs.dll"
                | "xcrdapi.dll"
                | "xapu.dll"
                | "acphal.dll"
        )
}

fn winmain_arguments(command_line: &str) -> &str {
    let trimmed = command_line.trim_start();
    let rest = if let Some(quoted) = trimmed.strip_prefix('"') {
        match quoted.find('"') {
            Some(end) => &quoted[end + 1..],
            None => "",
        }
    } else {
        trimmed
            .char_indices()
            .find(|(_, character)| character.is_whitespace())
            .map_or("", |(index, _)| &trimmed[index..])
    };
    rest.trim_start()
}

fn crt_total(size: u64) -> Option<u64> {
    size.max(1)
        .checked_add(CRT_HEADER_BYTES)?
        .checked_add(CRT_ALIGNMENT - 1)
        .map(|value| value & !(CRT_ALIGNMENT - 1))
}

fn crt_arena_size(total: u64) -> Option<u64> {
    total
        .max(CRT_ARENA_MIN)
        .checked_add(CRT_ARENA_ALIGN - 1)
        .map(|value| value & !(CRT_ARENA_ALIGN - 1))
}

fn copy_guest(
    memory: &mut dyn Memory,
    mut source: u64,
    mut destination: u64,
    mut length: u64,
) -> Result<(), GdkError> {
    const CHUNK: usize = 8 * 1024;
    let mut buffer = [0_u8; CHUNK];
    while length != 0 {
        let chunk = usize::try_from(length.min(CHUNK as u64)).unwrap_or(CHUNK);
        memory
            .read(source, &mut buffer[..chunk])
            .map_err(|_| GdkError::GuestMemory(source, chunk))?;
        memory
            .write(destination, &buffer[..chunk])
            .map_err(|_| GdkError::GuestMemory(destination, chunk))?;
        length -= chunk as u64;
        source = source.wrapping_add(chunk as u64);
        destination = destination.wrapping_add(chunk as u64);
    }
    Ok(())
}

fn align_eight(value: u64) -> u64 {
    value.saturating_add(7) & !7
}

fn program_name(command_line: &str) -> &str {
    let trimmed = command_line.trim_start();
    if let Some(quoted) = trimmed.strip_prefix('"') {
        return quoted.split('"').next().unwrap_or("");
    }
    trimmed.split_ascii_whitespace().next().unwrap_or(trimmed)
}

fn write_c_string(memory: &mut dyn Memory, pointer: u64, text: &str) -> Result<(), GdkError> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    memory
        .write(pointer, &bytes)
        .map_err(|_| GdkError::GuestMemory(pointer, bytes.len()))
}

fn read_guid(memory: &dyn Memory, pointer: u64) -> Result<[u8; 16], GdkError> {
    let mut bytes = [0_u8; 16];
    memory
        .read(pointer, &mut bytes)
        .map_err(|_| GdkError::GuestMemory(pointer, 16))?;
    Ok(bytes)
}

fn write_pointer(memory: &mut dyn Memory, pointer: u64, value: u64) -> Result<(), GdkError> {
    memory
        .write(pointer, &value.to_le_bytes())
        .map_err(|_| GdkError::GuestMemory(pointer, 8))
}

/// Writes a dense `u64` array into guest memory with checked size arithmetic.
fn write_u64s(memory: &mut dyn Memory, pointer: u64, values: &[u64]) -> Result<(), GdkError> {
    let Some(bytes) = values.len().checked_mul(8) else {
        return Err(GdkError::GuestMemory(pointer, usize::MAX));
    };
    let mut encoded = Vec::with_capacity(bytes);
    for value in values {
        encoded.extend_from_slice(&value.to_le_bytes());
    }
    memory
        .write(pointer, &encoded)
        .map_err(|_| GdkError::GuestMemory(pointer, bytes))
}

/// Reads a dense `u64` array. An unreadable pointer is `None`, not an engine fault: the caller
/// is a Windows API that reports an invalid parameter to the guest.
fn read_u64s(
    memory: &mut dyn Memory,
    pointer: u64,
    count: usize,
) -> Result<Option<Vec<u64>>, GdkError> {
    let Some(bytes) = count.checked_mul(8) else {
        return Ok(None);
    };
    let mut encoded = vec![0_u8; bytes];
    if memory.read(pointer, &mut encoded).is_err() {
        return Ok(None);
    }
    Ok(Some(
        encoded
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| u64::from_le_bytes(*chunk))
            .collect(),
    ))
}

pub(crate) fn guid_text(guid: &[u8; 16]) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        u32::from_le_bytes([guid[0], guid[1], guid[2], guid[3]]),
        u16::from_le_bytes([guid[4], guid[5]]),
        u16::from_le_bytes([guid[6], guid[7]]),
        guid[8],
        guid[9],
        guid[10],
        guid[11],
        guid[12],
        guid[13],
        guid[14],
        guid[15]
    )
}

fn write_window_string(
    memory: &mut dyn Memory,
    pointer: u64,
    capacity: usize,
    text: &str,
    wide: bool,
) -> Result<usize, GdkError> {
    if capacity == 0 {
        return Ok(0);
    }
    if wide {
        let units: Vec<u16> = text.encode_utf16().collect();
        let count = units.len().min(capacity - 1);
        let mut bytes = Vec::with_capacity((count + 1) * 2);
        for unit in units.iter().take(count) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&0_u16.to_le_bytes());
        memory
            .write(pointer, &bytes)
            .map_err(|_| GdkError::GuestMemory(pointer, bytes.len()))?;
        Ok(count)
    } else {
        let bytes = ansi_bytes(text);
        let count = bytes.len().min(capacity - 1);
        memory
            .write(pointer, &bytes[..count])
            .map_err(|_| GdkError::GuestMemory(pointer, count))?;
        memory
            .write(pointer + count as u64, &[0])
            .map_err(|_| GdkError::GuestMemory(pointer + count as u64, 1))?;
        Ok(count)
    }
}

/// Encode a title or class name for the ANSI entry points. The runtime models the Latin-1
/// codepage, so code points through U+00FF have their one-byte value and anything wider becomes
/// `?`; UTF-8 bytes would be the wrong contract for `GetWindowTextA`.
fn ansi_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|character| {
            let value = character as u32;
            if value <= 0xff {
                value as u8
            } else {
                b'?'
            }
        })
        .collect()
}

/// Read a window class name or title from the ANSI entry points using the same Latin-1 mapping
/// as `ansi_bytes`, so an ANSI string round-trips through creation and a query.
fn read_latin1_string(memory: &dyn Memory, pointer: u64) -> Result<String, GdkError> {
    let mut text = String::new();
    for offset in 0..32_768_u64 {
        let mut byte = [0_u8; 1];
        memory
            .read(pointer + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(pointer + offset, 1))?;
        if byte[0] == 0 {
            return Ok(text);
        }
        text.push(byte[0] as char);
    }
    Err(GdkError::GuestMemory(pointer, 32_768))
}

/// Resolve a class-name argument that is an atom. `MAKEINTATOM` uses the low word; some callers
/// also pass the `0xffff0000 | atom` form, which is accepted here because no valid guest string
/// pointer has that shape.
fn class_atom(pointer: u64) -> Option<u64> {
    if pointer == 0 {
        None
    } else if pointer <= u64::from(u16::MAX) {
        Some(pointer)
    } else if pointer >> 16 == u64::from(u16::MAX) {
        Some(pointer & u64::from(u16::MAX))
    } else {
        None
    }
}

fn read_ansi_string(memory: &dyn Memory, pointer: u64) -> Result<String, GdkError> {
    let mut bytes = Vec::new();
    for offset in 0..32_768_u64 {
        let mut byte = [0_u8; 1];
        memory
            .read(pointer + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(pointer + offset, 1))?;
        if byte[0] == 0 {
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
        bytes.push(byte[0]);
    }
    Err(GdkError::GuestMemory(pointer, 32_768))
}

fn read_wide_string(memory: &dyn Memory, pointer: u64) -> Result<String, GdkError> {
    let mut units = Vec::new();
    for offset in 0..32_768_u64 {
        let mut pair = [0_u8; 2];
        memory
            .read(pointer + offset * 2, &mut pair)
            .map_err(|_| GdkError::GuestMemory(pointer + offset * 2, 2))?;
        let unit = u16::from_le_bytes(pair);
        if unit == 0 {
            return Ok(String::from_utf16_lossy(&units));
        }
        units.push(unit);
    }
    Err(GdkError::GuestMemory(pointer, 65_536))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_cpu::CpuError;

    struct TestEventSink {
        expected: u64,
        hits: Arc<std::sync::atomic::AtomicU64>,
    }

    impl GuestEventSink for TestEventSink {
        fn contains(&self, handle: u64) -> bool {
            handle == self.expected
        }

        fn signal(&self, handle: u64) -> bool {
            assert_eq!(handle, self.expected);
            self.hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        }
    }

    /// A fake title image plus a fake heap range at [`HEAP_GUEST_BASE`]. Image addresses are
    /// indices below 4 KiB; heap addresses route into the same buffer past that split.
    struct Image(Vec<u8>);

    impl Image {
        const HEAP_OFFSET: usize = 0x1000;

        fn new(image_len: usize, heap_len: usize) -> Self {
            Self(vec![0_u8; image_len.max(Self::HEAP_OFFSET) + heap_len])
        }

        fn heap(&self, guest: u64, length: usize) -> &[u8] {
            let offset = usize::try_from(guest - HEAP_GUEST_BASE).expect("heap address");
            &self.0[Self::HEAP_OFFSET + offset..Self::HEAP_OFFSET + offset + length]
        }

        fn slot(&self, address: u64, _length: usize) -> usize {
            match address.checked_sub(HEAP_GUEST_BASE) {
                Some(offset) => Self::HEAP_OFFSET + usize::try_from(offset).expect("heap offset"),
                None => usize::try_from(address).expect("image offset"),
            }
        }
    }

    impl Memory for Image {
        fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
            let start = self.slot(address, out.len());
            let end = start + out.len();
            if end > self.0.len() {
                return Err(CpuError::Memory {
                    rip: address,
                    length: out.len(),
                });
            }
            out.copy_from_slice(&self.0[start..end]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
            let start = self.slot(address, bytes.len());
            let end = start + bytes.len();
            if end > self.0.len() {
                return Err(CpuError::Memory {
                    rip: address,
                    length: bytes.len(),
                });
            }
            self.0[start..end].copy_from_slice(bytes);
            Ok(())
        }
    }

    fn gdk() -> Gdk {
        Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x4_0000)
    }

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .chain([0, 0])
            .collect()
    }

    #[test]
    fn initializes_and_reports_the_title_id() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        assert!(!gdk.initialized());
        let call = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "XGameRuntimeInitialize",
                &[],
            )
            .expect("call");
        assert!(call.status.is_success());
        assert!(gdk.initialized());
        assert_eq!(gdk.title_id(), 0x1234_5678);

        let call = gdk
            .call(
                &mut image,
                "XGAMERUNTIME.DLL",
                "XGameGetXboxTitleId",
                &[0x40],
            )
            .expect("title id");
        assert!(call.status.is_success());
        assert_eq!(&image.0[0x40..0x44], &0x1234_5678_u32.to_le_bytes());

        let call = gdk
            .call(&mut image, "xgameruntime", "XGameGetXboxTitleId", &[0])
            .expect("null destination");
        assert_eq!(call.status, GdkStatus::InvalidParameter);
    }

    #[test]
    fn module_file_name_reports_the_main_image_path() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        gdk.set_image_path("C:\\Games\\Game.exe");
        let module = "api-ms-win-core-libraryloader-l1-2-0.dll";
        let call = gdk
            .call(&mut image, module, "GetModuleFileNameW", &[0, 0x50, 32])
            .expect("wide");
        assert!(call.status.is_success());
        assert_eq!(call.value, 17);
        assert_eq!(&image.0[0x50..0x50 + 36], &wide("C:\\Games\\Game.exe")[..]);

        let call = gdk
            .call(&mut image, module, "GetModuleFileNameA", &[0, 0x100, 32])
            .expect("ansi");
        assert_eq!(call.value, 17);
        assert_eq!(&image.0[0x100..0x100 + 18], b"C:\\Games\\Game.exe\0");

        let call = gdk
            .call(&mut image, module, "GetModuleFileNameW", &[0, 0x150, 8])
            .expect("truncated");
        assert_eq!(call.value, 8, "a short buffer reports its own size");
        assert_eq!(&image.0[0x150..0x150 + 16], &wide("C:\\Game")[..]);

        let call = gdk
            .call(
                &mut image,
                module,
                "GetModuleFileNameW",
                &[0x1234, 0x150, 32],
            )
            .expect("unknown module");
        assert_eq!(call.value, 0, "no other module is loaded");
    }

    #[test]
    fn srw_locks_track_ownership_and_refuse_unmodellable_contention() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        let module = "api-ms-win-core-synch-l1-1-0.dll";
        let mut call = |function: &str| {
            gdk.call(&mut image, module, function, &[0x40])
                .expect("srw call")
        };
        assert!(call("AcquireSRWLockExclusive").status.is_success());
        assert!(matches!(
            call("AcquireSRWLockExclusive").status,
            GdkStatus::NotSupported(_)
        ));
        let held = call("TryAcquireSRWLockExclusive");
        assert!(held.status.is_success());
        assert_eq!(held.value, 0, "a conflicting try-acquire reports FALSE");
        assert!(call("ReleaseSRWLockExclusive").status.is_success());
        assert_eq!(
            call("ReleaseSRWLockExclusive").status,
            GdkStatus::InvalidParameter
        );
        assert!(call("AcquireSRWLockShared").status.is_success());
        assert!(call("AcquireSRWLockShared").status.is_success());
        assert_eq!(
            call("AcquireSRWLockExclusive").status,
            GdkStatus::Contended,
            "another holder is reported to the dispatcher, which waits without the GDK lock"
        );
        assert!(call("ReleaseSRWLockShared").status.is_success());
        assert!(call("ReleaseSRWLockShared").status.is_success());
        assert_eq!(
            call("ReleaseSRWLockShared").status,
            GdkStatus::InvalidParameter
        );
        assert!(call("AcquireSRWLockExclusive").status.is_success());
        assert!(call("ReleaseSRWLockExclusive").status.is_success());
    }

    #[test]
    fn contended_critical_section_waits_without_guest_side_effects() {
        use std::sync::{mpsc, Mutex};

        let gdk = Arc::new(Mutex::new(gdk()));
        let image = Arc::new(Mutex::new(Image::new(0x100, 0x4_0000)));
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let owner_gdk = Arc::clone(&gdk);
        let owner_image = Arc::clone(&image);
        let owner = std::thread::spawn(move || {
            {
                let mut gdk = owner_gdk.lock().expect("gdk");
                let mut image = owner_image.lock().expect("image");
                gdk.enter_critical_section(&mut *image, &[0x40])
                    .expect("owner enter");
            }
            held_tx.send(()).expect("held");
            release_rx.recv().expect("release");
            let mut gdk = owner_gdk.lock().expect("gdk");
            let mut image = owner_image.lock().expect("image");
            gdk.leave_critical_section(&mut *image, &[0x40])
                .expect("owner leave");
        });
        held_rx.recv().expect("owner holds the section");
        {
            let mut gdk = gdk.lock().expect("gdk");
            let mut image = image.lock().expect("image");
            let attempted = gdk
                .enter_critical_section(&mut *image, &[0x40])
                .expect("contended enter");
            assert_eq!(attempted.1, GdkStatus::Contended);
            assert_eq!(
                &image.0[0x48..0x4c],
                [0xff; 4],
                "the owner's -1 lock word must survive the failed attempt"
            );
        }
        release_tx.send(()).expect("release owner");
        owner.join().expect("owner thread");
        {
            let mut gdk = gdk.lock().expect("gdk");
            let mut image = image.lock().expect("image");
            assert_eq!(
                gdk.enter_critical_section(&mut *image, &[0x40])
                    .expect("retry enter")
                    .1,
                GdkStatus::Success
            );
            assert!(gdk
                .leave_critical_section(&mut *image, &[0x40])
                .expect("retry leave")
                .1
                .is_success());
        }
    }

    #[test]
    fn contended_srw_lock_reports_a_wait_without_mutating_guest_memory() {
        use std::sync::{mpsc, Mutex};

        let gdk = Arc::new(Mutex::new(gdk()));
        let image = Arc::new(Mutex::new(Image::new(0x100, 0x4_0000)));
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let owner_gdk = Arc::clone(&gdk);
        let owner_image = Arc::clone(&image);
        let owner = std::thread::spawn(move || {
            {
                let mut gdk = owner_gdk.lock().expect("gdk");
                let mut image = owner_image.lock().expect("image");
                assert!(gdk
                    .call(
                        &mut *image,
                        "api-ms-win-core-synch-l1-1-0.dll",
                        "AcquireSRWLockExclusive",
                        &[0x80]
                    )
                    .expect("owner acquire")
                    .status
                    .is_success());
            }
            held_tx.send(()).expect("held");
            release_rx.recv().expect("release");
            let mut gdk = owner_gdk.lock().expect("gdk");
            let mut image = owner_image.lock().expect("image");
            gdk.call(
                &mut *image,
                "api-ms-win-core-synch-l1-1-0.dll",
                "ReleaseSRWLockExclusive",
                &[0x80],
            )
            .expect("owner release");
        });
        held_rx.recv().expect("owner holds the SRW lock");
        {
            let mut gdk = gdk.lock().expect("gdk");
            let mut image = image.lock().expect("image");
            let attempted = gdk
                .call(
                    &mut *image,
                    "api-ms-win-core-synch-l1-1-0.dll",
                    "AcquireSRWLockExclusive",
                    &[0x80],
                )
                .expect("contended acquire");
            assert_eq!(attempted.status, GdkStatus::Contended);
            assert_eq!(&image.0[0x80..0x88], [0_u8; 8]);
        }
        release_tx.send(()).expect("release owner");
        owner.join().expect("owner thread");
        {
            let mut gdk = gdk.lock().expect("gdk");
            let mut image = image.lock().expect("image");
            assert!(gdk
                .call(
                    &mut *image,
                    "api-ms-win-core-synch-l1-1-0.dll",
                    "AcquireSRWLockExclusive",
                    &[0x80]
                )
                .expect("retry acquire")
                .status
                .is_success());
            gdk.call(
                &mut *image,
                "api-ms-win-core-synch-l1-1-0.dll",
                "ReleaseSRWLockExclusive",
                &[0x80],
            )
            .expect("retry release");
        }
    }

    #[test]
    fn winmain_command_line_excludes_the_program_name() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        gdk.set_command_line("\"C:\\Games\\Game.exe\" -windowed -novsync");
        let call = gdk
            .call(
                &mut image,
                "api-ms-win-crt-runtime-l1-1-0.dll",
                "_get_narrow_winmain_command_line",
                &[],
            )
            .expect("call");
        assert!(call.status.is_success());
        let mut buffer = [0_u8; 32];
        image.read(call.value, &mut buffer).expect("read");
        let end = buffer
            .iter()
            .position(|byte| *byte == 0)
            .expect("terminator");
        assert_eq!(&buffer[..end], b"-windowed -novsync");

        gdk.set_command_line("C:\\Games\\Game.exe");
        let call = gdk
            .call(
                &mut image,
                "api-ms-win-crt-runtime-l1-1-0.dll",
                "_get_narrow_winmain_command_line",
                &[],
            )
            .expect("no arguments");
        assert!(call.status.is_success());
        let mut buffer = [0xff_u8; 1];
        image.read(call.value, &mut buffer).expect("read");
        assert_eq!(buffer[0], 0, "an empty argument string, not the path");
    }

    #[test]
    fn thread_local_exit_callbacks_stay_out_of_the_process_atexit_list() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        let module = "api-ms-win-crt-runtime-l1-1-0.dll";
        let call = gdk
            .call(
                &mut image,
                module,
                "_register_thread_local_exe_atexit_callback",
                &[0x1010],
            )
            .expect("call");
        assert!(call.status.is_success());
        assert_eq!(gdk.thread_exit_functions(), &[0x1010]);
        assert!(gdk.onexit_functions().is_empty());

        let call = gdk
            .call(
                &mut image,
                module,
                "_register_thread_local_exe_atexit_callback",
                &[0],
            )
            .expect("null callback");
        assert_eq!(call.status, GdkStatus::InvalidParameter);
        assert_eq!(gdk.thread_exit_functions(), &[0x1010]);
    }

    #[test]
    fn allocates_aligned_guest_heap_and_reports_stats() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        let first = gdk
            .call(
                &mut image,
                "xmem.dll",
                "XMemVirtualAlloc",
                &[0, 0x100, 0, 0],
            )
            .expect("alloc");
        let second = gdk
            .call(
                &mut image,
                "xmem.dll",
                "XMemVirtualAlloc",
                &[0, 0x2100, 0, 0],
            )
            .expect("alloc");
        assert_eq!(first.value, HEAP_GUEST_BASE);
        assert_eq!(second.value, HEAP_GUEST_BASE + ALLOCATION_GRANULARITY);
        assert_eq!(second.value % ALLOCATION_GRANULARITY, 0);
        assert_eq!(gdk.allocations().len(), 2);
        // Each allocation is rounded up to the 64 KiB granularity.
        assert_eq!(gdk.allocations()[1].size, ALLOCATION_GRANULARITY);
        image
            .write(HEAP_GUEST_BASE, b"hello")
            .expect("the allocated heap is guest-writable");
        assert_eq!(image.heap(HEAP_GUEST_BASE, 5), b"hello");

        let call = gdk
            .call(&mut image, "xmem", "XMemGetStats", &[0x20])
            .expect("stats");
        assert!(call.status.is_success());
        let total = u64::from_le_bytes(image.0[0x20..0x28].try_into().unwrap());
        let used = u64::from_le_bytes(image.0[0x28..0x30].try_into().unwrap());
        assert_eq!(total, 0x4_0000);
        assert_eq!(used, 2 * ALLOCATION_GRANULARITY);

        let call = gdk
            .call(&mut image, "xmem", "XMemVirtualFree", &[first.value, 0, 0])
            .expect("free");
        assert!(call.status.is_success());
        assert!(gdk.allocations()[0].freed);
        assert_eq!(gdk.heap_stats().used, ALLOCATION_GRANULARITY);
        assert_eq!(gdk.heap_stats().free_requests, 1);
        assert_eq!(
            gdk.heap_stats().free_fragments,
            2,
            "the freed hole is visible"
        );

        // The old bump allocator could not do this: the free hole is reused, and the reused
        // block is zeroed so stale guest data does not leak through VirtualAlloc.
        let reused = gdk
            .call(
                &mut image,
                "xmem.dll",
                "XMemVirtualAlloc",
                &[0, 0x100, 0, 0],
            )
            .expect("reuse");
        assert_eq!(reused.value, first.value);
        assert_eq!(image.heap(reused.value, 5), [0_u8; 5]);
        assert_eq!(gdk.heap_stats().free_fragments, 1);
        assert_eq!(gdk.heap_stats().peak_used, 2 * ALLOCATION_GRANULARITY);
    }

    #[test]
    fn gpu_virtual_windows_commit_lazily_and_free_reclaims_the_pages() {
        let space = std::sync::Arc::new(SharedSpace::new(
            arcane_mem::GuestSpace::reserve(0x1_0000_0000, 0x40_0000).expect("space"),
        ));
        let mut gdk = gdk();
        gdk.bind_guest_space(space.clone());
        let mut memory = crate::threads::ThreadMemory(space.clone());
        let call = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemVirtualAlloc",
                &[0, 0x2_0000, 0x2000_0000, 0, 0],
            )
            .expect("gpu reservation");
        assert!(call.status.is_success());
        assert_ne!(call.value, 0);
        let base = call.value;
        assert_eq!(
            space.with(|space| space.stats().committed_bytes).unwrap(),
            0,
            "reserving a GPU window commits no guest pages"
        );
        memory.write(base + 0x1000, b"gpu").expect("lazy write");
        let host_page = space.with(|space| space.host_page_size()).unwrap();
        assert_eq!(
            space.with(|space| space.stats().committed_bytes).unwrap(),
            host_page,
            "only the touched host page is committed"
        );
        let mut read = [0xaa_u8; 3];
        memory.read(base + 0x1000, &mut read).expect("read back");
        assert_eq!(&read, b"gpu");
        let mut untouched = [0xaa_u8; 4];
        memory
            .read(base + 0x1_0000, &mut untouched)
            .expect("untouched tail");
        assert_eq!(untouched, [0_u8; 4]);

        let freed = gdk
            .call(&mut memory, "xmem.dll", "XMemVirtualFree", &[base, 0, 0])
            .expect("gpu free");
        assert!(freed.status.is_success());
        assert_eq!(
            space
                .with(|space| { (space.stats().committed_bytes, space.regions().len(),) })
                .unwrap(),
            (0, 0)
        );
    }

    #[test]
    fn windows_virtual_alloc_commits_zeroed_guest_pages_and_free_releases_them() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        let call = gdk
            .call(
                &mut image,
                "api-ms-win-core-memory-l1-1-0.dll",
                "VirtualAlloc",
                &[0, 0xf780, 0x3000, 0x04],
            )
            .expect("VirtualAlloc");
        assert!(call.status.is_success());
        assert_eq!(call.value, HEAP_GUEST_BASE);
        assert_eq!(call.value % ALLOCATION_GRANULARITY, 0);
        assert_eq!(gdk.heap_stats().used, ALLOCATION_GRANULARITY);
        assert_eq!(image.heap(call.value, 0xf780), vec![0_u8; 0xf780]);
        image.write(call.value, b"committed").expect("writable");
        assert_eq!(image.heap(call.value, 9), b"committed");

        let freed = gdk
            .call(
                &mut image,
                "kernel32.dll",
                "VirtualFree",
                &[call.value, 0, 0x8000],
            )
            .expect("VirtualFree");
        assert!(freed.status.is_success());
        assert_eq!(freed.value, 1, "VirtualFree reports BOOL success");
        assert_eq!(gdk.heap_stats().used, 0);
        assert!(resolve_export("kernel32.dll", "VirtualAlloc").is_err());
        assert!(partial_export("kernel32.dll", "VirtualAlloc").is_some());
    }

    #[test]
    fn physical_pages_have_real_backing_and_free_returns_the_section() {
        let space = std::sync::Arc::new(SharedSpace::new(
            arcane_mem::GuestSpace::reserve(0x1_0000_0000, 0x10_0000).expect("space"),
        ));
        let mut gdk = gdk();
        gdk.bind_guest_space(space.clone());
        let mut memory = crate::threads::ThreadMemory(space.clone());
        let control = space
            .with(|space| {
                space.allocate(
                    0x1000,
                    0,
                    Protection::ReadWrite,
                    RegionKind::Custom,
                    "test control block",
                )
            })
            .expect("space lock")
            .expect("control region")
            .start;
        memory.write(control, &3_u64.to_le_bytes()).expect("count");
        let call = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemAllocatePhysicalPages",
                &[0x180, control, control + 0x100],
            )
            .expect("physical allocation");
        assert!(call.status.is_success());
        assert_eq!(call.value, 1);
        let mut encoded = [0_u8; 24];
        memory
            .read(control + 0x100, &mut encoded)
            .expect("page numbers");
        let numbers: Vec<u64> = encoded
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| u64::from_le_bytes(*chunk))
            .collect();
        assert_eq!(numbers, vec![0x10_0000, 0x10_0010, 0x10_0020]);
        let (base, len) = space
            .with(|space| {
                let region = space
                    .regions()
                    .iter()
                    .find(|region| region.label == "physical pages")
                    .expect("physical region");
                (region.start, region.len)
            })
            .expect("space lock");
        assert_eq!(len, 0x3_0000);
        memory.write(base, b"page").expect("writable backing");
        let freed = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemFreePhysicalPages",
                &[1, control + 0x100],
            )
            .expect("physical free");
        assert!(freed.status.is_success());
        assert_eq!(
            space.with(|space| space.regions().len()).unwrap(),
            2,
            "freeing one page must keep its section and the control region"
        );
        let mut sibling = [1_u8; 4];
        memory
            .read(base + 0x1_0000, &mut sibling)
            .expect("sibling page");
        assert_eq!(sibling, [0_u8; 4]);
        let rest = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemFreePhysicalPages",
                &[2, control + 0x108],
            )
            .expect("free remaining pages");
        assert!(rest.status.is_success());
        assert_eq!(space.with(|space| space.regions().len()).unwrap(), 1);
    }

    #[test]
    fn xmem_physical_pages_preserve_validation_rollback_and_manager_ownership() {
        let space = std::sync::Arc::new(SharedSpace::new(
            arcane_mem::GuestSpace::reserve(0x1_0000_0000, 0x10_0000).expect("space"),
        ));
        let mut memory = crate::threads::ThreadMemory(space.clone());
        let control = space
            .with(|space| {
                space.allocate(
                    0x1000,
                    0,
                    Protection::ReadWrite,
                    RegionKind::Custom,
                    "test control block",
                )
            })
            .expect("space lock")
            .expect("control region")
            .start;
        let control_words = control + 0x100;

        // Without the loaded guest space, the request is refused and consumes no frame numbers.
        let mut detached = gdk();
        memory.write(control, &2_u64.to_le_bytes()).expect("count");
        let refused = detached
            .call(
                &mut memory,
                "xmem.dll",
                "XMemAllocatePhysicalPages",
                &[0x180, control, control_words],
            )
            .expect("detached allocation");
        assert_eq!(
            refused.status,
            GdkStatus::NotSupported("physical pages need the loaded image's guest space")
        );
        assert_eq!(refused.value, 0);
        let mut count = [0_u8; 8];
        memory.read(control, &mut count).expect("count write-back");
        assert_eq!(u64::from_le_bytes(count), 0);
        assert_eq!(
            detached.gpu_page_manager().next_gdk_physical_frame(),
            0x10_0000
        );
        assert_eq!(detached.gpu_page_manager().gdk_physical_section_count(), 0);

        let mut gdk = gdk();
        gdk.bind_guest_space(space.clone());

        // Zero pages is InvalidParameter; too many pages is OutOfMemory. Neither advances frames.
        for (requested, status) in [
            (0_u64, GdkStatus::InvalidParameter),
            (
                crate::custom_runtime::GDK_MAX_PHYSICAL_PAGES + 1,
                GdkStatus::OutOfMemory,
            ),
        ] {
            memory
                .write(control, &requested.to_le_bytes())
                .expect("count");
            let call = gdk
                .call(
                    &mut memory,
                    "xmem.dll",
                    "XMemAllocatePhysicalPages",
                    &[0x180, control, control_words],
                )
                .expect("invalid allocation");
            assert_eq!(call.status, status);
            assert_eq!(call.value, 0);
            memory.read(control, &mut count).expect("count write-back");
            assert_eq!(u64::from_le_bytes(count), 0);
            assert_eq!(gdk.gpu_page_manager().next_gdk_physical_frame(), 0x10_0000);
            assert_eq!(gdk.gpu_page_manager().gdk_physical_section_count(), 0);
        }

        // A failed frame write unmaps the new region and leaves the frame counter unchanged.
        memory.write(control, &2_u64.to_le_bytes()).expect("count");
        gdk.call(
            &mut memory,
            "xmem.dll",
            "XMemAllocatePhysicalPages",
            &[0x180, control, 0xffff_ffff_ffff_fff0],
        )
        .expect_err("unwritable frame destination");
        assert_eq!(space.with(|space| space.regions().len()).unwrap(), 1);
        assert_eq!(gdk.gpu_page_manager().next_gdk_physical_frame(), 0x10_0000);
        assert_eq!(gdk.gpu_page_manager().gdk_physical_section_count(), 0);
        memory.read(control, &mut count).expect("count write-back");
        assert_eq!(u64::from_le_bytes(count), 0);

        // The first committed section still receives the original frame numbers.
        memory.write(control, &2_u64.to_le_bytes()).expect("count");
        let allocated = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemAllocatePhysicalPages",
                &[0x180, control, control_words],
            )
            .expect("physical allocation");
        assert!(allocated.status.is_success());
        assert_eq!(allocated.value, 1);
        let mut encoded = [0_u8; 16];
        memory
            .read(control_words, &mut encoded)
            .expect("page numbers");
        let numbers: Vec<u64> = encoded
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| u64::from_le_bytes(*chunk))
            .collect();
        assert_eq!(numbers, vec![0x10_0000, 0x10_0010]);
        assert_eq!(gdk.gpu_page_manager().gdk_physical_section_count(), 1);
        assert_eq!(gdk.gpu_page_manager().gdk_live_physical_pages(), 2);
        assert_eq!(gdk.gpu_page_manager().next_gdk_physical_frame(), 0x10_0020);

        // The manager tracks the partial free and the last free removes the section.
        memory
            .write(control_words, &numbers[0].to_le_bytes())
            .expect("first frame");
        let first = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemFreePhysicalPages",
                &[1, control_words],
            )
            .expect("partial free");
        assert!(first.status.is_success());
        assert_eq!(gdk.gpu_page_manager().gdk_physical_section_count(), 1);
        assert_eq!(gdk.gpu_page_manager().gdk_live_physical_pages(), 1);
        memory
            .write(control_words, &numbers[1].to_le_bytes())
            .expect("second frame");
        let rest = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemFreePhysicalPages",
                &[1, control_words],
            )
            .expect("final free");
        assert!(rest.status.is_success());
        assert_eq!(gdk.gpu_page_manager().gdk_physical_section_count(), 0);
        assert_eq!(gdk.gpu_page_manager().gdk_live_physical_pages(), 0);
        assert_eq!(space.with(|space| space.regions().len()).unwrap(), 1);
        let empty = gdk
            .call(&mut memory, "xmem.dll", "XMemFreePhysicalPages", &[0, 0])
            .expect("empty free");
        assert_eq!((empty.value, empty.status), (1, GdkStatus::Success));

        // Free argument validation is unchanged: null pointer, unreadable array and oversized
        // counts are InvalidParameter.
        for args in [
            [1_u64, 0],
            [1, 0xffff_ffff_ffff_fff0],
            [(1_u64 << 24) + 1, control_words],
        ] {
            let bad = gdk
                .call(&mut memory, "xmem.dll", "XMemFreePhysicalPages", &args)
                .expect("invalid free");
            assert_eq!(bad.status, GdkStatus::InvalidParameter);
            assert_eq!(bad.value, 0);
        }

        // A failed guest unmap returns the preserved NotSupported result and leaves the section
        // in the manager with no live pages and its frame numbers still retired.
        memory.write(control, &1_u64.to_le_bytes()).expect("count");
        let section = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemAllocatePhysicalPages",
                &[0x180, control, control_words],
            )
            .expect("section for failed unmap");
        assert!(section.status.is_success());
        assert_eq!(gdk.gpu_page_manager().gdk_live_physical_pages(), 1);
        let guest_base = space
            .with(|space| {
                space
                    .regions()
                    .iter()
                    .find(|region| region.label == "physical pages")
                    .map(|region| region.start)
            })
            .expect("space lock")
            .expect("physical region");
        let frame =
            crate::custom_runtime::PHYSICAL_FRAME_BASE + 2 * crate::custom_runtime::FRAMES_PER_PAGE;
        space
            .with(|space| space.unmap(guest_base))
            .expect("space lock")
            .expect("unmap externally");
        memory
            .write(control_words, &frame.to_le_bytes())
            .expect("frame");
        let failed = gdk
            .call(
                &mut memory,
                "xmem.dll",
                "XMemFreePhysicalPages",
                &[1, control_words],
            )
            .expect("free with missing guest region");
        assert_eq!(
            failed.status,
            GdkStatus::NotSupported("the host refused to unmap a physical-page section")
        );
        assert_eq!(failed.value, 0);
        assert_eq!(gdk.gpu_page_manager().gdk_physical_section_count(), 1);
        assert_eq!(gdk.gpu_page_manager().gdk_live_physical_pages(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn set_metal_backend_gives_managed_pages_shared_metal_backing() {
        let Ok(metal) = MetalBackend::initialize_in_memory() else {
            eprintln!("skipping GDK Metal page-backing test: this Mac has no Metal device");
            return;
        };
        let mut gdk = gdk();
        gdk.set_metal_backend(Arc::new(metal));
        let pages = gdk
            .gpu_pages
            .allocate_physical(1)
            .expect("managed physical page");
        assert_eq!(gdk.gpu_page_manager().stats().metal_backing_pages, 1);
        assert!(
            gdk.gpu_pages
                .metal_buffer(pages[0])
                .expect("page lookup")
                .is_some(),
            "Gdk::set_metal_backend must give allocate_physical pages Metal shared backing"
        );
    }

    #[test]
    fn custom_runtime_probe_reports_the_custom_gpu_page_manager() {
        let gdk = gdk();
        let report = gdk.custom_runtime_probe().expect("custom runtime probe");
        assert!(report.starts_with("runtime=custom-gpu-pager v1 "));
        for field in [
            "page_bytes=65536",
            "region_bytes=2097152",
            "buddy=split+coalesce",
            "aliases=2",
            "mapped=4",
            "resident=4",
            "evictions=2",
            "restores=1",
            "overflow_events=1",
            "protection=refused",
            "free_mapped=refused",
            "scope=logical-unified-memory",
        ] {
            assert!(report.contains(field), "missing {field} in: {report}");
        }
    }

    #[test]
    fn register_class_ex_reads_the_guest_structure_and_returns_an_atom() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4000);
        let structure = 0x100;
        let mut bytes = [0_u8; 80];
        bytes[..4].copy_from_slice(&80_u32.to_le_bytes());
        bytes[8..16].copy_from_slice(&0x0001_4200_0000_u64.to_le_bytes());
        bytes[64..72].copy_from_slice(&0x200_u64.to_le_bytes());
        image.write(structure, &bytes).expect("class structure");
        image.write(0x200, b"ElvoraWindow\0").expect("class name");
        let call = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "RegisterClassExA",
                &[structure],
            )
            .expect("RegisterClassExA");
        assert!(call.status.is_success());
        assert_eq!(call.value, 0x1000);
        let duplicate = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "RegisterClassExA",
                &[structure],
            )
            .expect("duplicate class");
        assert_eq!(duplicate.value, 0);
        assert!(gdk.window_classes.contains_key("ElvoraWindow"));
        image.write(0x210, b"Elvora\0").expect("window title");
        let window = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "CreateWindowExA",
                &[0, call.value, 0x210, 0x10cf_0000, 0, 0, 1280, 720],
            )
            .expect("CreateWindowExA");
        assert!(window.status.is_success());
        assert_ne!(window.value, 0);
        let created = gdk.windows.get(&window.value).expect("virtual window");
        assert_eq!(created.class, "ElvoraWindow");
        assert_eq!(created.title, "Elvora");
        assert_eq!((created.width, created.height), (1280, 720));
        assert_eq!((created.ex_style, created.style), (0, 0x10cf_0000));
        let shown = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "ShowWindow",
                &[window.value, 5],
            )
            .expect("ShowWindow");
        assert_eq!(
            shown.value, 1,
            "WS_VISIBLE made the window visible at creation"
        );
        let again = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "ShowWindow",
                &[window.value, 0],
            )
            .expect("ShowWindow hide");
        assert_eq!(
            again.value, 1,
            "the second call reports the previous visible state"
        );
        let client = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "GetClientRect",
                &[window.value, 0x220],
            )
            .expect("GetClientRect");
        assert_eq!(client.value, 1);
        let mut rectangle = [0_u8; 16];
        image.read(0x220, &mut rectangle).expect("client rect");
        assert_eq!(
            i32::from_le_bytes(rectangle[8..12].try_into().unwrap()),
            1280
        );
        assert_eq!(
            i32::from_le_bytes(rectangle[12..16].try_into().unwrap()),
            720
        );
        let title = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "GetWindowTextA",
                &[window.value, 0x230, 32],
            )
            .expect("GetWindowTextA");
        assert_eq!(title.value, 6);
        assert_eq!(&image.0[0x230..0x237], b"Elvora\0");
        let class = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "GetClassNameW",
                &[window.value, 0x240, 32],
            )
            .expect("GetClassNameW");
        assert_eq!(class.value, 12);
        let style = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "GetWindowLongPtrW",
                &[window.value, (-16_i64) as u64],
            )
            .expect("GetWindowLongPtrW");
        assert_eq!(style.value, 0x00cf_0000, "hide clears WS_VISIBLE");
        let procedure = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "GetWindowLongPtrW",
                &[window.value, (-4_i64) as u64],
            )
            .expect("GetWindowLongPtrW procedure");
        assert_eq!(procedure.value, 0x0001_4200_0000);
        let user_data = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "GetWindowLongPtrW",
                &[window.value, (-21_i64) as u64],
            )
            .expect("GetWindowLongPtrW user data");
        assert_eq!(user_data.value, 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "ShowWindow",
                &[0xdead, 5],
            )
            .expect("invalid window")
            .value,
            0
        );
    }

    #[test]
    fn window_contracts_cover_unicode_defaults_and_rejection() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x8000);
        let mut class = [0_u8; 80];
        class[..4].copy_from_slice(&80_u32.to_le_bytes());
        class[8..16].copy_from_slice(&0x0001_4200_1000_u64.to_le_bytes());
        class[64..72].copy_from_slice(&0x400_u64.to_le_bytes());
        image.write(0x300, &class).expect("wide class structure");
        image
            .write(0x400, &wide("WideWindow"))
            .expect("wide class name");
        let registration = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "RegisterClassExW",
                &[0x300],
            )
            .expect("RegisterClassExW");
        assert_eq!(registration.value, 0x1000);
        image.write(0x500, &wide("caf\u{e9}")).expect("wide title");
        let created = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "CreateWindowExW",
                &[
                    0,
                    registration.value,
                    0x500,
                    0,
                    0,
                    0,
                    0x8000_0000,
                    0x8000_0000,
                ],
            )
            .expect("CreateWindowExW");
        assert_ne!(created.value, 0);
        let window = gdk.windows.get(&created.value).expect("wide window");
        assert_eq!((window.width, window.height), (1280, 720));
        let text = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "GetWindowTextA",
                &[created.value, 0x700, 8],
            )
            .expect("GetWindowTextA");
        assert_eq!(text.value, 4);
        assert_eq!(&image.0[0x700..0x705], b"caf\xe9\0");
        assert_eq!(
            gdk.call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "GetWindowTextLengthA",
                &[created.value],
            )
            .expect("GetWindowTextLengthA")
            .value,
            4
        );
        let unknown = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "CreateWindowExA",
                &[0, 0xdead_beef, 0, 0, 0, 0, 10, 10],
            )
            .expect("unknown class");
        assert_eq!(unknown.value, 0);
        let bad_title = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
                "CreateWindowExA",
                &[0, registration.value, 0x900000, 0, 0, 0, 10, 10],
            )
            .expect("invalid title pointer");
        assert_eq!(bad_title.value, 0, "an unreadable title must not succeed");
        let mut null_proc = class;
        null_proc[8..16].fill(0);
        null_proc[64..72].copy_from_slice(&0x420_u64.to_le_bytes());
        image.write(0x320, &null_proc).expect("null-proc class");
        image.write(0x420, b"NoProc\0").expect("null-proc name");
        assert_eq!(
            gdk.call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "RegisterClassExA",
                &[0x320],
            )
            .expect("null procedure")
            .value,
            0,
            "a class without a window procedure must be rejected"
        );
        let mut ansi_class = class;
        ansi_class[64..72].copy_from_slice(&0x430_u64.to_le_bytes());
        image.write(0x340, &ansi_class).expect("ansi class");
        image.write(0x430, b"Caf\xe9\0").expect("ansi class name");
        let ansi_registration = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "RegisterClassExA",
                &[0x340],
            )
            .expect("ansi class registration");
        assert_ne!(ansi_registration.value, 0);
        let atom_class = 0xffff_0000 | ansi_registration.value;
        let atom_window = gdk
            .call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "CreateWindowExA",
                &[0, atom_class, 0, 0, 0, 0, 10, 10],
            )
            .expect("MAKEINTATOM class");
        assert_ne!(atom_window.value, 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll",
                "GetClassNameA",
                &[atom_window.value, 0x720, 16],
            )
            .expect("GetClassNameA")
            .value,
            4
        );
        assert_eq!(&image.0[0x720..0x725], b"Caf\xe9\0");
    }

    #[test]
    fn default_xmem_allocator_uses_existing_heap_and_refuses_unknown_attributes() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);

        let allocated = gdk
            .call(&mut image, "xmem.dll", "XMemAlloc", &[0x100, 0])
            .expect("default allocation");
        assert_eq!(allocated.value, HEAP_GUEST_BASE);
        assert!(allocated.status.is_success());
        image
            .write(allocated.value, b"xmem")
            .expect("allocated memory is guest-writable");
        assert_eq!(image.heap(allocated.value, 4), b"xmem");

        let default = gdk
            .call(&mut image, "xmem.dll", "XMemAllocDefault", &[0x200, 0])
            .expect("default-default allocation");
        assert_eq!(default.value, HEAP_GUEST_BASE + ALLOCATION_GRANULARITY);
        assert!(default.status.is_success());

        let freed = gdk
            .call(&mut image, "xmem.dll", "XMemFree", &[allocated.value, 0])
            .expect("default free");
        assert!(freed.status.is_success());
        let freed_default = gdk
            .call(
                &mut image,
                "xmem.dll",
                "XMemFreeDefault",
                &[default.value, 0],
            )
            .expect("default-default free");
        assert!(freed_default.status.is_success());
        assert_eq!(gdk.heap_stats().used, 0);

        let refused = gdk
            .call(&mut image, "xmem.dll", "XMemAlloc", &[0x100, 1])
            .expect("attribute refusal");
        assert_eq!(refused.value, 0);
        assert!(matches!(refused.status, GdkStatus::NotSupported(_)));
        assert_eq!(gdk.heap_stats().allocation_failures, 1);

        let invalid_free = gdk
            .call(&mut image, "xmem.dll", "XMemFree", &[0xdead, 0])
            .expect("invalid free");
        assert_eq!(invalid_free.status, GdkStatus::InvalidParameter);

        for export in [
            "XMemAlloc",
            "XMemAllocDefault",
            "XMemFree",
            "XMemFreeDefault",
        ] {
            assert!(
                resolve_export("xmem.dll", export).is_err(),
                "{export} must not be counted as a complete implementation"
            );
            assert!(
                partial_export("xmem.dll", export).is_some(),
                "{export} must still have an explicitly classified partial handler"
            );
        }
        for export in ["XMemAllocatePhysicalPages", "XMemFreePhysicalPages"] {
            assert!(
                resolve_export("xmem.dll", export).is_err(),
                "{export} must not be counted as a complete implementation"
            );
            assert!(
                partial_export("xmem.dll", export).is_some(),
                "{export} must still have an explicitly classified partial handler"
            );
        }
        for export in ["XMemMapPhysicalPages", "XMemTransferMemory"] {
            assert!(
                resolve_export("xmem.dll", export).is_err(),
                "{export} must remain unresolved until its real semantics exist"
            );
            assert!(
                partial_export("xmem.dll", export).is_none(),
                "{export} must not claim a handler it does not have"
            );
        }
    }

    #[test]
    fn crt_heap_allocates_zeroes_reallocates_and_reuses_freed_blocks() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        let module = "api-ms-win-crt-heap-l1-1-0.dll";

        let first = gdk
            .call(&mut image, module, "malloc", &[0x2d30])
            .expect("malloc");
        assert!(first.status.is_success());
        assert_ne!(first.value, 0);
        assert_eq!(first.value % CRT_ALIGNMENT, 0, "malloc alignment");
        image.write(first.value, b"hello").expect("payload write");
        assert_eq!(image.heap(first.value, 5), b"hello");

        let legacy = gdk
            .call(&mut image, "msvcrt", "malloc", &[0x20])
            .expect("msvcrt malloc");
        assert!(legacy.status.is_success(), "msvcrt resolves at call time");
        assert_eq!(
            gdk.call(&mut image, "msvcrt", "free", &[legacy.value])
                .expect("msvcrt free")
                .status,
            GdkStatus::Success
        );

        let zeroed = gdk
            .call(&mut image, module, "calloc", &[4, 0x20])
            .expect("calloc");
        assert!(zeroed.status.is_success());
        assert_eq!(image.heap(zeroed.value, 0x80), [0_u8; 0x80]);

        let invalid = gdk
            .call(&mut image, module, "realloc", &[first.value + 1, 0x10])
            .expect("invalid realloc");
        assert_eq!(invalid.status, GdkStatus::InvalidParameter);
        assert_eq!(
            image.heap(first.value, 5),
            b"hello",
            "invalid realloc keeps the block"
        );

        let shrunk = gdk
            .call(&mut image, module, "realloc", &[first.value, 0x10])
            .expect("shrinking realloc");
        assert!(shrunk.status.is_success());
        assert_eq!(shrunk.value, first.value, "shrinking keeps the same block");
        assert_eq!(image.heap(first.value, 5), b"hello");

        let grown = gdk
            .call(&mut image, module, "realloc", &[first.value, 0x2e00])
            .expect("realloc");
        assert!(grown.status.is_success());
        assert_ne!(
            grown.value, first.value,
            "the block grew into a new arena slot"
        );
        assert_eq!(
            image.heap(grown.value, 5),
            b"hello",
            "realloc copies payload"
        );

        let freed = gdk
            .call(&mut image, module, "free", &[grown.value])
            .expect("free");
        assert!(freed.status.is_success());
        let reused = gdk
            .call(&mut image, module, "malloc", &[0x2d30])
            .expect("reuse");
        assert!(reused.status.is_success());
        assert_eq!(
            reused.value, first.value,
            "first-fit reuses the freed size class"
        );

        let double_free = gdk
            .call(&mut image, module, "free", &[reused.value])
            .expect("double free is a rejected call");
        assert!(double_free.status.is_success());
        let rejected = gdk
            .call(&mut image, module, "free", &[reused.value])
            .expect("second free");
        assert_eq!(rejected.status, GdkStatus::InvalidParameter);
    }

    #[test]
    fn freed_blocks_coalesce_and_fragmentation_is_reported() {
        let mut gdk = Gdk::new(1, HEAP_GUEST_BASE, 0x3_0000);
        let mut image = Image::new(0x100, 0x3_0000);
        let allocate = |gdk: &mut Gdk, image: &mut Image| {
            gdk.call(image, "xmem", "XMemVirtualAlloc", &[0, 0x100, 0, 0])
                .expect("alloc")
                .value
        };
        let first = allocate(&mut gdk, &mut image);
        let second = allocate(&mut gdk, &mut image);
        let third = allocate(&mut gdk, &mut image);
        assert_eq!(second, first + ALLOCATION_GRANULARITY);
        assert_eq!(third, second + ALLOCATION_GRANULARITY);
        image.write(second, b"stale").expect("write stale bytes");
        let free = gdk
            .call(&mut image, "xmem", "XMemVirtualFree", &[second, 0, 0])
            .expect("free middle");
        assert!(free.status.is_success());
        let reused = allocate(&mut gdk, &mut image);
        assert_eq!(reused, second, "first-fit reuses the middle hole");
        assert_eq!(image.heap(reused, 5), [0_u8; 5], "reused pages are zeroed");
        assert_eq!(
            gdk.heap_stats().free_fragments,
            0,
            "all three blocks are live"
        );
        for address in [first, reused, third] {
            gdk.call(&mut image, "xmem", "XMemVirtualFree", &[address, 0, 0])
                .expect("free");
        }
        let stats = gdk.heap_stats();
        assert_eq!(stats.used, 0);
        assert_eq!(stats.free, stats.total);
        assert_eq!(stats.free_fragments, 1, "all free runs coalesce");
        assert_eq!(stats.peak_used, 3 * ALLOCATION_GRANULARITY);
        assert_eq!(stats.allocation_requests, 4);
        assert_eq!(stats.free_requests, 4);
    }

    #[test]
    fn fixed_address_allocations_use_free_runs_and_reject_conflicts() {
        let mut gdk = Gdk::new(1, HEAP_GUEST_BASE, 0x3_0000);
        let mut image = Image::new(0x100, 0x3_0000);
        let first = gdk
            .call(&mut image, "xmem", "XMemVirtualAlloc", &[0, 0x100, 0, 0])
            .expect("alloc")
            .value;
        gdk.call(&mut image, "xmem", "XMemVirtualFree", &[first, 0, 0])
            .expect("free");
        let hinted = gdk
            .call(
                &mut image,
                "xmem",
                "XMemVirtualAlloc",
                &[first, 0x100, 0, 0],
            )
            .expect("fixed alloc");
        assert_eq!(hinted.value, first);
        assert!(hinted.status.is_success());
        let conflict = gdk
            .call(
                &mut image,
                "xmem",
                "XMemVirtualAlloc",
                &[first, 0x100, 0, 0],
            )
            .expect("conflict");
        assert_eq!(conflict.status, GdkStatus::InvalidParameter);
        let outside = gdk
            .call(
                &mut image,
                "xmem",
                "XMemVirtualAlloc",
                &[HEAP_GUEST_BASE + 0x10_0000, 0x100, 0, 0],
            )
            .expect("outside");
        assert!(matches!(outside.status, GdkStatus::NotSupported(_)));
    }

    #[test]
    fn failed_allocations_are_counted_and_invalid_frees_do_not_corrupt_stats() {
        let mut gdk = Gdk::new(1, HEAP_GUEST_BASE, ALLOCATION_GRANULARITY as usize);
        let mut image = Image::new(0x10, ALLOCATION_GRANULARITY as usize);
        let failed = gdk
            .call(
                &mut image,
                "xmem",
                "XMemVirtualAlloc",
                &[0, 2 * ALLOCATION_GRANULARITY, 0, 0],
            )
            .expect("allocation failure is a status, not an error");
        assert_eq!(failed.status, GdkStatus::OutOfMemory);
        assert_eq!(gdk.heap_stats().allocation_failures, 1);
        let invalid = gdk
            .call(&mut image, "xmem", "XMemVirtualFree", &[0, 0, 0])
            .expect("invalid free is a status");
        assert_eq!(invalid.status, GdkStatus::InvalidParameter);
        assert_eq!(gdk.heap_stats().free_requests, 0);
        assert_eq!(gdk.heap_stats().free_fragments, 1);
    }

    #[test]
    fn an_exhausted_heap_is_out_of_memory_not_a_wild_pointer() {
        let mut gdk = Gdk::new(1, HEAP_GUEST_BASE, 0x1_0000);
        let mut image = Image::new(0x10, 0x4_0000);
        let call = gdk
            .call(&mut image, "xmem", "XMemVirtualAlloc", &[0, 0x2_0000, 0, 0])
            .expect("alloc");
        assert_eq!(call.value, 0);
        assert_eq!(call.status, GdkStatus::OutOfMemory);
    }

    #[test]
    fn d3d12_refuses_a_device_and_records_why() {
        let mut gdk = gdk();
        let mut image = Image::new(0x10, 0x4_0000);
        let call = gdk
            .call(&mut image, "d3d12_xs.dll", "D3D12XCreateDevice", &[0, 0, 0])
            .expect("call");
        assert_eq!(call.value, 0);
        assert!(matches!(call.status, GdkStatus::NotSupported(_)));
        assert!(call.status.reason().unwrap().contains("not implemented"));
        assert_eq!(gdk.unsupported(), 1);
        assert_eq!(gdk.calls().len(), 1);
        assert_eq!(gdk.calls()[0].module, "d3d12_xs");
    }

    #[test]
    fn d3d12_binding_only_claims_the_implemented_policy_export() {
        assert!(resolve_export("d3d12_xs.dll", "D3D12ConfigureVirtualMemoryX").is_ok());
        assert!(resolve_export("d3d12_xs.dll", "D3D12XboxCreateDevice").is_ok());
        for unimplemented in [
            "D3D12SerializeVersionedRootSignature",
            "D3D12CreateRootSignatureDeserializer",
        ] {
            assert!(
                resolve_export("d3d12_xs.dll", unimplemented).is_err(),
                "{unimplemented} must stay unresolved, not count as bound"
            );
        }

        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let explicit = gdk
            .call(
                &mut image,
                "d3d12_xs",
                "D3D12XboxCreateDevice",
                &[0, 0, 0, 0],
            )
            .expect("device refusal");
        assert_eq!(explicit.value, E_POINTER);
        assert!(explicit.status.is_success());
        for function in [
            "D3D12SerializeVersionedRootSignature",
            "D3D12CreateRootSignatureDeserializer",
        ] {
            let call = gdk
                .call(&mut image, "d3d12_xs", function, &[0, 0, 0, 0])
                .expect("explicit refusal");
            assert_eq!(call.value, 0);
            assert!(matches!(call.status, GdkStatus::NotSupported(_)));
        }
    }

    #[test]
    fn diagnostic_history_is_bounded_while_counters_remain_accurate() {
        const CALLS: usize = 5_000;
        const ALLOCATIONS: usize = 5_000;
        let mut gdk = gdk();
        let mut image = Image::new(0x10, 0x4_0000);
        for _ in 0..CALLS {
            gdk.call(&mut image, "kernel32", "GetTickCount", &[])
                .expect("call");
        }
        assert_eq!(gdk.calls().len(), MAX_CALL_RECORDS);
        assert_eq!(gdk.calls_dropped(), (CALLS - MAX_CALL_RECORDS) as u64);

        for _ in 0..ALLOCATIONS {
            let allocated = gdk
                .call(
                    &mut image,
                    "xmem",
                    "XMemVirtualAlloc",
                    &[0, ALLOCATION_GRANULARITY, 0, 0],
                )
                .expect("alloc");
            assert!(allocated.status.is_success());
            let freed = gdk
                .call(
                    &mut image,
                    "xmem",
                    "XMemVirtualFree",
                    &[allocated.value, 0, 0],
                )
                .expect("free");
            assert!(freed.status.is_success());
        }
        assert!(gdk.allocations().len() <= MAX_ALLOCATION_RECORDS);
        assert!(gdk.allocation_history_dropped() > 0);
        assert_eq!(gdk.heap_stats().used, 0);
        assert_eq!(gdk.heap_stats().allocation_requests, ALLOCATIONS as u64);
        assert_eq!(gdk.heap_stats().free_requests, ALLOCATIONS as u64);
        assert_eq!(gdk.heap_stats().free_fragments, 1);
    }

    #[test]
    fn unsupported_count_survives_call_history_eviction() {
        let mut gdk = gdk();
        let mut image = Image::new(0x10, 0x4_0000);
        for _ in 0..(MAX_CALL_RECORDS + 17) {
            gdk.call(&mut image, "xmem", "XMemUnknownThing", &[])
                .expect("refusal");
        }
        assert_eq!(gdk.calls().len(), MAX_CALL_RECORDS);
        assert_eq!(gdk.unsupported(), MAX_CALL_RECORDS + 17);
    }

    #[test]
    fn an_unknown_module_is_an_error_not_a_silent_success() {
        let mut gdk = gdk();
        let mut image = Image::new(0x10, 0x4_0000);
        let error = gdk
            .call(&mut image, "made-up-module.dll", "MessageBoxW", &[0])
            .unwrap_err();
        assert!(matches!(error, GdkError::UnknownModule(_)));
        assert!(gdk.calls().is_empty());
    }

    #[test]
    fn an_unknown_export_is_recorded_as_not_implemented() {
        let mut gdk = gdk();
        let mut image = Image::new(0x10, 0x4_0000);
        let call = gdk
            .call(&mut image, "xmem", "XMemUnknownThing", &[])
            .expect("call");
        assert_eq!(call.value, 0);
        assert!(matches!(call.status, GdkStatus::NotImplemented(_)));
    }

    #[test]
    fn registry_console_mode_reads_a_dword_and_releases_its_handle() {
        let mut gdk = gdk();
        let mut image = Image::new(0x2000, 0x4_0000);
        let key = wide("Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM");
        image.0[0x40..0x40 + key.len()].copy_from_slice(&key);
        let opened = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegOpenKeyW",
                &[0xffff_ffff_8000_0002, 0x40, 0x80],
            )
            .expect("open");
        assert_eq!(opened.value, 0, "ERROR_SUCCESS");
        let handle = u64::from_le_bytes(image.0[0x80..0x88].try_into().unwrap());
        assert_ne!(handle, 0);

        let name = wide("ConsoleMode");
        image.0[0x100..0x100 + name.len()].copy_from_slice(&name);
        image.0[0x160..0x164].copy_from_slice(&0xaaaa_u32.to_le_bytes());
        image.0[0x180..0x184].copy_from_slice(&4_u32.to_le_bytes());
        image.0[0x184..0x188].copy_from_slice(&0xdead_beef_u32.to_le_bytes());
        let queried = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegQueryValueExW",
                &[handle, 0x100, 0, 0x140, 0x160, 0x180],
            )
            .expect("query");
        assert_eq!(queried.value, 0, "ERROR_SUCCESS");
        assert_eq!(&image.0[0x140..0x144], &4_u32.to_le_bytes(), "REG_DWORD");
        assert_eq!(
            &image.0[0x160..0x164],
            &super::OEM_CONSOLE_MODE.to_le_bytes(),
            "a console type the guest accepts"
        );
        assert_eq!(
            &image.0[0x180..0x184],
            &4_u32.to_le_bytes(),
            "lpcbData is a DWORD"
        );
        assert_eq!(
            &image.0[0x184..0x188],
            &0xdead_beef_u32.to_le_bytes(),
            "lpcbData did not overrun its four bytes"
        );

        let closed = gdk
            .call(&mut image, "advapi32.dll", "RegCloseKey", &[handle])
            .expect("close");
        assert_eq!(closed.value, 0, "ERROR_SUCCESS");
        let after = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegQueryValueExW",
                &[handle, 0x100, 0, 0x140, 0x160, 0x180],
            )
            .expect("query after close");
        assert_eq!(after.value, 6, "a closed handle is invalid");
    }

    #[test]
    fn registry_answers_console_mode_case_insensitively() {
        let mut gdk = gdk();
        let mut image = Image::new(0x2000, 0x4_0000);
        let key = wide("software\\microsoft\\windows nt\\currentversion\\oem");
        image.0[0x40..0x40 + key.len()].copy_from_slice(&key);
        let opened = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegOpenKeyW",
                &[0x8000_0002, 0x40, 0x80],
            )
            .expect("open");
        assert_eq!(opened.value, 0);
        let handle = u64::from_le_bytes(image.0[0x80..0x88].try_into().unwrap());
        let name = wide("consolemode");
        image.0[0x100..0x100 + name.len()].copy_from_slice(&name);
        image.0[0x180..0x184].copy_from_slice(&4_u32.to_le_bytes());
        let queried = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegQueryValueExW",
                &[handle, 0x100, 0, 0x140, 0x160, 0x180],
            )
            .expect("query");
        assert_eq!(queried.value, 0, "registry names are case-insensitive");
    }

    #[test]
    fn registry_other_values_are_absent_and_leave_the_buffer_alone() {
        let mut gdk = gdk();
        let mut image = Image::new(0x2000, 0x4_0000);
        let key = wide("Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM");
        image.0[0x40..0x40 + key.len()].copy_from_slice(&key);
        let opened = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegOpenKeyW",
                &[0x8000_0002, 0x40, 0x80],
            )
            .expect("open");
        assert_eq!(opened.value, 0);
        let handle = u64::from_le_bytes(image.0[0x80..0x88].try_into().unwrap());
        let name = wide("SomeOtherValue");
        image.0[0x100..0x100 + name.len()].copy_from_slice(&name);
        image.0[0x160..0x164].copy_from_slice(&0xaaaa_u32.to_le_bytes());
        image.0[0x180..0x184].copy_from_slice(&0x30_u32.to_le_bytes());
        let queried = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegQueryValueExW",
                &[handle, 0x100, 0, 0x140, 0x160, 0x180],
            )
            .expect("query");
        assert_eq!(queried.value, 2, "ERROR_FILE_NOT_FOUND");
        assert_eq!(
            &image.0[0x180..0x184],
            &0x30_u32.to_le_bytes(),
            "a missing value leaves lpcbData untouched"
        );
        assert_eq!(
            &image.0[0x160..0x164],
            &0xaaaa_u32.to_le_bytes(),
            "a missing value leaves the data untouched"
        );
    }

    #[test]
    fn registry_too_small_a_buffer_is_more_data_not_an_overwrite() {
        let mut gdk = gdk();
        let mut image = Image::new(0x2000, 0x4_0000);
        let key = wide("Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM");
        image.0[0x40..0x40 + key.len()].copy_from_slice(&key);
        let opened = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegOpenKeyW",
                &[0x8000_0002, 0x40, 0x80],
            )
            .expect("open");
        assert_eq!(opened.value, 0);
        let handle = u64::from_le_bytes(image.0[0x80..0x88].try_into().unwrap());
        let name = wide("ConsoleMode");
        image.0[0x100..0x100 + name.len()].copy_from_slice(&name);
        image.0[0x160..0x164].copy_from_slice(&0xaaaa_u32.to_le_bytes());
        image.0[0x180..0x184].copy_from_slice(&2_u32.to_le_bytes());
        let queried = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegQueryValueExW",
                &[handle, 0x100, 0, 0x140, 0x160, 0x180],
            )
            .expect("query");
        assert_eq!(queried.value, 234, "ERROR_MORE_DATA");
        assert_eq!(
            &image.0[0x160..0x164],
            &0xaaaa_u32.to_le_bytes(),
            "a short buffer is not overwritten"
        );
        assert_eq!(
            &image.0[0x180..0x184],
            &4_u32.to_le_bytes(),
            "the required size is reported"
        );
    }

    #[test]
    fn registry_accepts_sign_extended_hives_and_rejects_unknown_ones() {
        let mut gdk = gdk();
        let mut image = Image::new(0x1000, 0x4_0000);
        let key = wide("Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM");
        image.0[0x40..0x40 + key.len()].copy_from_slice(&key);
        let opened = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegOpenKeyW",
                &[0xffff_ffff_8000_0002, 0x40, 0x80],
            )
            .expect("sign-extended HKLM");
        assert_eq!(opened.value, 0);
        let rejected = gdk
            .call(
                &mut image,
                "advapi32.dll",
                "RegOpenKeyW",
                &[0x1234, 0x40, 0x80],
            )
            .expect("unknown hive");
        assert_eq!(rejected.value, 87, "ERROR_INVALID_PARAMETER");
        assert_eq!(
            gdk.registry_requests().len(),
            1,
            "only the accepted open is recorded"
        );
    }

    fn read_u64(image: &Image, address: u64) -> u64 {
        let mut bytes = [0_u8; 8];
        image.read(address, &mut bytes).expect("qword");
        u64::from_le_bytes(bytes)
    }

    /// Initializes the resolver and returns the real XThreadingImpl object. COM methods are only
    /// reachable through this object, so tests must pass it as `this` instead of a synthetic word.
    fn threading_object(gdk: &mut Gdk, image: &mut Image) -> u64 {
        gdk.call(image, "xgameruntime", "InitializeApiImpl", &[1, 2])
            .expect("initialize");
        image.write(0x380, &XTHREADING_ID).expect("class");
        image.write(0x3A0, &XTHREADING_ID).expect("interface");
        gdk.call(
            image,
            "xgameruntime",
            "QueryApiImpl",
            &[0x380, 0x3A0, 0x3B0],
        )
        .expect("query");
        read_u64(image, 0x3B0)
    }

    #[test]
    fn gameinput_create_returns_a_real_empty_device_object() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let created = gdk
            .call(&mut image, "GameInput.dll", "GameInputCreate", &[0x100])
            .expect("create");
        assert_eq!(created.value, 0, "S_OK");
        let object = read_u64(&image, 0x100);
        assert_ne!(object, 0, "a real interface object is returned");
        let vtable = read_u64(&image, object);
        for (index, _) in GAMEINPUT_METHODS.iter().enumerate() {
            assert_eq!(
                read_u64(&image, vtable + index as u64 * 8),
                gameinput_token(index),
                "vtable slot {index} is a host token"
            );
        }
        image.write(0x120, &GAMEINPUT_ID).expect("iid");
        let queried = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "QueryInterface",
                &[object, 0x120, 0x140],
            )
            .expect("query interface");
        assert_eq!(queried.value, 0, "S_OK");
        assert_eq!(read_u64(&image, 0x140), object);
        let timestamp = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "GetCurrentTimestamp",
                &[object],
            )
            .expect("timestamp");
        assert_eq!(timestamp.status, GdkStatus::Success);
        assert_ne!(
            timestamp.value, 0,
            "monotonic host microseconds are reported"
        );
        let reading = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "GetCurrentReading",
                &[object, 0, 0, 0x160],
            )
            .expect("reading");
        assert_eq!(reading.value, 0x838a_0003, "READING_NOT_FOUND");
        assert_eq!(
            read_u64(&image, 0x160),
            0,
            "no synthetic reading is written"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "GameInput.dll",
                "GetCurrentReading",
                &[object, 0, 0, 0]
            )
            .expect("null reading output")
            .value,
            0x8000_4003,
            "E_POINTER"
        );
        for function in ["GetNextReading", "GetPreviousReading"] {
            image
                .write(0x160, &0xdead_beef_u64.to_le_bytes())
                .expect("sentinel reading");
            assert_eq!(
                gdk.call(
                    &mut image,
                    "GameInput.dll",
                    function,
                    &[object, 0, 0, 0, 0x160]
                )
                .expect("null reference reading")
                .value,
                0x8007_0057,
                "{function}: E_INVALIDARG"
            );
            assert_eq!(read_u64(&image, 0x160), 0, "{function}: output is cleared");
        }
        image
            .write(0x160, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel temporal reading");
        assert_eq!(
            gdk.call(
                &mut image,
                "GameInput.dll",
                "GetTemporalReading",
                &[object, 0, 0, 0x160]
            )
            .expect("temporal reading")
            .value,
            0x8000_4001,
            "v0 GetTemporalReading is E_NOTIMPL"
        );
        assert_eq!(
            read_u64(&image, 0x160),
            0xdead_beef,
            "the unsupported method does not guess at its conflicting output signature"
        );
        gdk.call(
            &mut image,
            "GameInput.dll",
            "SetFocusPolicy",
            &[object, 0x20],
        )
        .expect("focus policy");
        assert_eq!(gdk.gameinput_focus_policy(), 0x20);
        let invalid_device = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "FindDeviceFromId",
                &[object, 0, 0x180],
            )
            .expect("null device id");
        assert_eq!(invalid_device.value, 0x8007_0057, "E_INVALIDARG");
        assert_eq!(
            read_u64(&image, 0x180),
            0,
            "the failed lookup clears the out pointer"
        );
        let device = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "FindDeviceFromId",
                &[object, 0x190, 0x180],
            )
            .expect("find device");
        assert_eq!(device.value, 0x838a_0002, "DEVICE_NOT_FOUND");
        assert_eq!(read_u64(&image, 0x180), 0, "no synthetic device is written");
        assert_eq!(
            gdk.call(
                &mut image,
                "GameInput.dll",
                "FindDeviceFromPlatformString",
                &[object, 0, 0x180]
            )
            .expect("null platform string")
            .value,
            0x8007_0057,
            "E_INVALIDARG"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "GameInput.dll",
                "FindDeviceFromPlatformString",
                &[object, 0x190, 0x180]
            )
            .expect("unmatched platform string")
            .value,
            0x838a_0002,
            "DEVICE_NOT_FOUND"
        );
        image
            .write(0x1C0, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel dispatcher");
        let dispatcher = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "CreateDispatcher",
                &[object, 0x1C0],
            )
            .expect("dispatcher");
        assert_eq!(dispatcher.value, 0x8000_4001, "E_NOTIMPL");
        assert_eq!(
            read_u64(&image, 0x1C0),
            0,
            "a failed dispatcher creation clears the out pointer"
        );
        let freed = gdk
            .call(&mut image, "xmem", "XMemVirtualFree", &[object, 0, 0])
            .expect("free attempt");
        assert_eq!(
            freed.value, 0,
            "the title cannot free runtime-owned storage"
        );
        assert!(matches!(freed.status, GdkStatus::NotSupported(_)));
        assert_eq!(
            read_u64(&image, object),
            vtable,
            "the vtable survives the free attempt"
        );
        // The legacy v0 registration slots are real registrations even though the device set is
        // empty: no callback can fire, but the token is unique and can be unregistered.
        for (function, callback_index, out_index) in [
            ("RegisterReadingCallback", 5, 6),
            ("RegisterDeviceCallback", 6, 7),
            ("RegisterGuideButtonCallback", 3, 4),
            ("RegisterKeyboardLayoutCallback", 3, 4),
        ] {
            let mut arguments = [0_u64; 8];
            arguments[0] = object;
            arguments[callback_index] = 0x1400_0000;
            arguments[out_index] = 0x1D0;
            let callback = gdk
                .call(&mut image, "GameInput.dll", function, &arguments)
                .expect("callback registration");
            assert_eq!(callback.value, 0, "{function}: S_OK");
            let token = read_u64(&image, 0x1D0);
            assert_ne!(token, 0, "{function}: a real callback token is returned");
            let unregistered = gdk
                .call(
                    &mut image,
                    "GameInput.dll",
                    "UnregisterCallback",
                    &[object, token, 0],
                )
                .expect("unregister callback");
            assert_eq!(unregistered.value, 1, "{function}: token was registered");
            let missing = gdk
                .call(
                    &mut image,
                    "GameInput.dll",
                    "UnregisterCallback",
                    &[object, token, 0],
                )
                .expect("unregister twice");
            assert_eq!(missing.value, 0, "{function}: token is gone after removal");
        }
        // A null callback is invalid and must clear the optional token output.
        image
            .write(0x1D0, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel callback token");
        let invalid = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "RegisterDeviceCallback",
                &[object, 0, 0x40000, 1, 0, 0, 0, 0x1D0],
            )
            .expect("invalid callback");
        assert_eq!(invalid.value, 0x8007_0057, "E_INVALIDARG");
        assert_eq!(read_u64(&image, 0x1D0), 0);
        // A non-null device cannot be accepted when the provider has no device objects.
        image
            .write(0x1D0, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel callback token");
        let missing_device = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "RegisterDeviceCallback",
                &[object, 0x1234, 0x40000, 1, 0, 0, 0x1400_0000, 0x1D0],
            )
            .expect("missing device");
        assert_eq!(missing_device.value, 0x838a_0002, "DEVICE_NOT_FOUND");
        assert_eq!(read_u64(&image, 0x1D0), 0);
        // StopCallback prevents delivery but does not free the token; UnregisterCallback still
        // finds and removes the registration.
        let mut stopped_arguments = [0_u64; 8];
        stopped_arguments[0] = object;
        stopped_arguments[6] = 0x1400_0000;
        stopped_arguments[7] = 0x1E0;
        let stopped_registration = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "RegisterDeviceCallback",
                &stopped_arguments,
            )
            .expect("register callback for stop");
        assert_eq!(stopped_registration.value, 0);
        let stopped_token = read_u64(&image, 0x1E0);
        assert_ne!(stopped_token, 0);
        gdk.call(
            &mut image,
            "GameInput.dll",
            "StopCallback",
            &[object, stopped_token],
        )
        .expect("stop callback");
        assert_eq!(
            gdk.gameinput_callback(stopped_token),
            Some(("RegisterDeviceCallback", 0, 0, 0x1400_0000, true))
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "GameInput.dll",
                "UnregisterCallback",
                &[object, stopped_token, 0],
            )
            .expect("unregister after stop")
            .value,
            1,
            "StopCallback keeps the token alive until unregister"
        );
        image
            .write(0x1F0, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel aggregate device");
        let aggregate = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "CreateAggregateDevice",
                &[object, 0x40000, 0x1F0],
            )
            .expect("aggregate device");
        assert_eq!(aggregate.value, 0x8000_4001, "E_NOTIMPL");
        assert_eq!(read_u64(&image, 0x1F0), 0);
        let again = gdk
            .call(&mut image, "GameInput.dll", "GameInputCreate", &[0x1A0])
            .expect("second create");
        assert_eq!(again.value, 0);
        assert_eq!(read_u64(&image, 0x1A0), object, "the singleton is reused");
        assert_eq!(
            gdk.call(&mut image, "GameInput.dll", "Release", &[object])
                .expect("release")
                .value,
            2,
            "QueryInterface added one reference"
        );
        assert_eq!(
            gdk.call(&mut image, "GameInput.dll", "Release", &[object])
                .expect("release")
                .value,
            1
        );
        assert_eq!(
            gdk.call(&mut image, "GameInput.dll", "Release", &[object])
                .expect("final release")
                .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "GameInput.dll", "AddRef", &[object])
                .expect("addref after final release")
                .value,
            0x8007_0057,
            "a final Release invalidates the interface"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "GameInput.dll",
                "QueryInterface",
                &[object, 0x120, 0x140]
            )
            .expect("query after final release")
            .value,
            0x8007_0057
        );
        assert_eq!(
            gdk.call(&mut image, "GameInput.dll", "GameInputCreate", &[0x1A0])
                .expect("create after final release")
                .value,
            0
        );
        assert_eq!(read_u64(&image, 0x1A0), object);
        assert_eq!(
            gdk.call(&mut image, "GameInput.dll", "AddRef", &[object])
                .expect("addref after fresh create")
                .value,
            2
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_device_creation_returns_a_real_metal_backed_com_object() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 device test: this Mac has no Metal device");
            return;
        };
        let metal = Arc::new(metal);
        let mut gdk = gdk();
        gdk.set_metal_backend(Arc::clone(&metal));
        let mut image = Image::new(0x400, 0x8_0000);
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");

        let create = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100],
            )
            .expect("device creation");
        assert_eq!(create.value, 0);
        assert!(create.status.is_success());
        let object = read_u64(&image, 0x100);
        assert_ne!(object, 0);
        let vtable = read_u64(&image, object);
        assert_eq!(
            read_u64(&image, vtable),
            d3d12_token(0),
            "slot 0 is QueryInterface"
        );
        assert_eq!(
            read_u64(&image, vtable + 26 * 8),
            d3d12_token(26),
            "slot 26 is GetCustomHeapProperties"
        );
        let status = gdk.d3d12_status();
        assert!(status.created);
        assert_eq!(status.last_create_hresult, Some(0));
        assert!(status
            .device
            .as_deref()
            .is_some_and(|name| !name.is_empty()));

        image
            .write(0x140, &crate::d3d12::IID_IUNKNOWN)
            .expect("iunknown");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12QueryInterface",
                &[object, 0x140, 0x108]
            )
            .expect("query interface")
            .value,
            0
        );
        assert_eq!(read_u64(&image, 0x108), object);

        image.write(0x140, &[0xff; 16]).expect("unsupported iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12QueryInterface",
                &[object, 0x140, 0x108]
            )
            .expect("unsupported interface")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x108), 0, "failed query clears output");

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CheckFeatureSupport",
                &[object, 1, 0x1A0, 12]
            )
            .expect("wrong feature size")
            .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CheckFeatureSupport",
                &[object, 0x7fff, 0x1A0, 16]
            )
            .expect("unsupported feature")
            .value,
            E_INVALIDARG
        );

        image
            .write(0x1A0, &7_u32.to_le_bytes())
            .expect("architecture node");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CheckFeatureSupport",
                &[object, 1, 0x1A0, 16]
            )
            .expect("architecture")
            .value,
            0
        );
        let node = u32::from_le_bytes(image.0[0x1A0..0x1A4].try_into().expect("node"));
        assert_eq!(node, 7, "the input NodeIndex is preserved");
        let uma = u32::from_le_bytes(image.0[0x1AC..0x1B0].try_into().expect("uma"));
        assert_eq!(uma, 1, "Apple Silicon has unified memory");

        image
            .write(0x2A0, &3_u32.to_le_bytes())
            .expect("architecture1 node");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CheckFeatureSupport",
                &[object, 16, 0x2A0, 20]
            )
            .expect("architecture1")
            .value,
            0
        );
        let architecture1_node =
            u32::from_le_bytes(image.0[0x2A0..0x2A4].try_into().expect("node"));
        assert_eq!(architecture1_node, 3);
        let isolated_mmu = u32::from_le_bytes(image.0[0x2B0..0x2B4].try_into().expect("mmu"));
        assert_eq!(isolated_mmu, 0);

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12GetCustomHeapProperties",
                &[0x1C0, object, 1, 1]
            )
            .expect("custom heap")
            .value,
            0x1C0,
            "the hidden return is the result storage"
        );
        let heap_type = u32::from_le_bytes(image.0[0x1C0..0x1C4].try_into().expect("heap type"));
        assert_eq!(heap_type, 4, "D3D12_HEAP_TYPE_CUSTOM");

        image
            .write(0x1E0, &[0_u8; crate::d3d12::QUEUE_DESC_BYTES])
            .expect("queue descriptor");
        image
            .write(0x1F0, &crate::d3d12::ID3D12_COMMAND_QUEUE)
            .expect("queue iid");
        image
            .write(0x1D0, &0xdead_beef_u64.to_le_bytes())
            .expect("queue sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueue",
                &[object, 0x1E0, 0x1F0, 0x1D0]
            )
            .expect("queue creation")
            .value,
            0
        );
        let queue = read_u64(&image, 0x1D0);
        assert_ne!(queue, 0, "queue creation publishes a real guest object");
        let queue_vtable = read_u64(&image, queue);
        assert_eq!(read_u64(&image, queue_vtable), d3d12_queue_token(0));
        assert_eq!(
            read_u64(&image, queue_vtable + 10 * 8),
            d3d12_queue_token(10),
            "slot 10 is ExecuteCommandLists"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueGetDesc",
                &[queue, 0x240],
            )
            .expect("queue desc")
            .value,
            0
        );
        assert_eq!(&image.0[0x240..0x244], &0_u32.to_le_bytes());
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 0, 0],
            )
            .expect("empty submission")
            .value,
            0
        );
        assert_eq!(gdk.d3d12.queue(queue).expect("queue record").submissions, 0);
        assert!(gdk
            .d3d12
            .queue(queue)
            .expect("queue record")
            .last_submission
            .is_none());
        assert_eq!(gdk.d3d12.queue_submissions, 0);
        assert_eq!(gdk.d3d12.last_queue_submission.as_deref(), Some("NoWork"));
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueRelease",
                &[queue]
            )
            .expect("queue release")
            .value,
            0
        );

        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12AddRef", &[object])
                .expect("addref")
                .value,
            3
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[object])
                .expect("release")
                .value,
            2
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[object])
                .expect("release")
                .value,
            1
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[object])
                .expect("final release")
                .value,
            0
        );
        assert!(
            gdk.d3d12.metal.is_none(),
            "the final release drops the backend"
        );
        assert!(gdk.d3d12_status().created_any);
        assert!(!gdk.d3d12_status().created);

        // The process-owned Part 1 backend is still alive (`metal` here), so a fresh create
        // upgrades the weak reference and reuses the same guest object instead of a second one.
        let recreate = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100],
            )
            .expect("recreate");
        assert_eq!(recreate.value, 0);
        assert_eq!(read_u64(&image, 0x100), object);
        assert!(gdk.d3d12_status().created);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_command_queues_are_real_metal_objects_and_console_types_map_safely() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 queue test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100]
            )
            .expect("device")
            .value,
            0
        );
        let device = read_u64(&image, 0x100);

        image
            .write(0x300, &[0_u8; crate::d3d12::QUEUE_DESC_BYTES])
            .expect("direct queue descriptor");
        image
            .write(0x320, &crate::d3d12::ID3D12_COMMAND_QUEUE)
            .expect("queue iid");
        image
            .write(0x340, &0xdead_beef_u64.to_le_bytes())
            .expect("queue sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueue",
                &[device, 0x300, 0x320, 0x340]
            )
            .expect("direct queue")
            .value,
            0
        );
        let direct = read_u64(&image, 0x340);
        assert_ne!(direct, 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[direct, 0, 0x400]
            )
            .expect("zero-list no-work submission")
            .value,
            0
        );
        let direct_record = gdk.d3d12.queue(direct).expect("direct record");
        assert_eq!(direct_record.submissions, 0);
        assert_eq!(direct_record.native.pending_submissions(), 0);
        assert!(direct_record.last_submission.is_none());
        assert_eq!(gdk.d3d12.queue_submissions, 0);
        assert_eq!(gdk.d3d12.last_queue_submission.as_deref(), Some("NoWork"));
        image
            .write(0x450, &0xdead_beef_u64.to_le_bytes())
            .expect("query queue sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueQueryInterface",
                &[direct, 0x320, 0x450]
            )
            .expect("queue query interface")
            .value,
            0
        );
        assert_eq!(read_u64(&image, 0x450), direct);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueRelease",
                &[direct]
            )
            .expect("release query reference")
            .value,
            1
        );
        image
            .write(0x460, &0xdead_beef_u64.to_le_bytes())
            .expect("get device sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueGetDevice",
                &[direct, 0x120, 0x460]
            )
            .expect("queue get device")
            .value,
            0
        );
        assert_eq!(read_u64(&image, 0x460), device);
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[device])
                .expect("release caller-owned device")
                .value,
            2
        );

        let mut console = [0_u8; 32];
        console[0..4].copy_from_slice(&0x10_u32.to_le_bytes());
        console[8..12].copy_from_slice(&2_u32.to_le_bytes());
        console[12..16].copy_from_slice(&1_u32.to_le_bytes());
        console[16..20].copy_from_slice(&1_u32.to_le_bytes());
        image
            .write(0x360, &console)
            .expect("console queue descriptor");
        image
            .write(0x390, &crate::d3d12::ID3D12_COMMAND_QUEUE)
            .expect("console queue iid");
        image
            .write(0x3A0, &0xdead_beef_u64.to_le_bytes())
            .expect("console queue sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueueX",
                &[device, 0x360, 0x390, 0x3A0]
            )
            .expect("console queue")
            .value,
            0
        );
        let copy = read_u64(&image, 0x3A0);
        assert_ne!(copy, 0);
        assert_eq!(
            gdk.d3d12
                .queue(copy)
                .expect("console queue record")
                .desc
                .list_type,
            3,
            "console type 0x10 maps to the COPY queue"
        );
        assert_eq!(
            gdk.d3d12
                .queue(copy)
                .expect("console queue record")
                .desc
                .flags,
            0,
            "console flags 2 retain only the timeout bit"
        );

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[direct, 1, 0x400]
            )
            .expect("invalid list refusal")
            .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.d3d12.queue(direct).expect("direct record").submissions,
            0,
            "an invalid list submission does not reach Metal"
        );

        image
            .write(0x400, &[0x99, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .expect("invalid queue type");
        image
            .write(0x420, &0xdead_beef_u64.to_le_bytes())
            .expect("invalid queue sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueue",
                &[device, 0x400, 0x320, 0x420]
            )
            .expect("invalid queue type")
            .value,
            E_INVALIDARG
        );
        assert_eq!(read_u64(&image, 0x420), 0, "invalid queue clears output");
        image.write(0x430, &[0xff; 16]).expect("wrong queue iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueue",
                &[device, 0x300, 0x430, 0x420]
            )
            .expect("wrong queue iid")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x420), 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueue",
                &[device, 0, 0x320, 0x420]
            )
            .expect("null queue descriptor")
            .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueue",
                &[device, 0x300, 0, 0x420]
            )
            .expect("null queue iid")
            .value,
            E_POINTER
        );

        image
            .write(0x480, &crate::d3d12::ID3D12_FENCE)
            .expect("fence iid");
        image
            .write(0x470, &0xdead_beef_u64.to_le_bytes())
            .expect("fence sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateFence",
                &[device, 0, 1, 0x480, 0x470]
            )
            .expect("fence creation")
            .value,
            0
        );
        let fence = read_u64(&image, 0x470);
        assert_ne!(fence, 0, "a real fence object is returned");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12FenceGetCompletedValue",
                &[fence]
            )
            .expect("initial fence value")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12FenceSignal", &[fence, 2])
                .expect("CPU fence signal")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12FenceGetCompletedValue",
                &[fence]
            )
            .expect("CPU-signalled fence value")
            .value,
            2
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueSignal",
                &[direct, fence, 3]
            )
            .expect("queue fence signal")
            .value,
            0
        );
        assert!(
            gdk.d3d12
                .fence(fence)
                .expect("fence record")
                .native
                .wait_until(3, std::time::Duration::from_secs(2))
                .expect("fence wait"),
            "the real Metal queue signal must reach value 3"
        );
        assert_eq!(
            gdk.d3d12.queue(direct).expect("queue record").submissions,
            1
        );
        assert_eq!(gdk.d3d12.queue_submissions, 1);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12FenceGetCompletedValue",
                &[fence]
            )
            .expect("GPU-signalled fence value")
            .value,
            3
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12FenceRelease", &[fence])
                .expect("fence release")
                .value,
            0
        );

        // A resource cannot be destroyed while an asynchronous Metal fence wait is still
        // outstanding. The release is refused, then succeeds once the wait actually completes.
        image
            .write(
                0x500,
                &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
            )
            .expect("buffer heap");
        let mut buffer_desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
        buffer_desc[0..4].copy_from_slice(&1_u32.to_le_bytes());
        buffer_desc[16..24].copy_from_slice(&64_u64.to_le_bytes());
        buffer_desc[24..28].copy_from_slice(&1_u32.to_le_bytes());
        buffer_desc[28..30].copy_from_slice(&1_u16.to_le_bytes());
        buffer_desc[30..32].copy_from_slice(&1_u16.to_le_bytes());
        buffer_desc[36..40].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x520, &buffer_desc).expect("buffer descriptor");
        image
            .write(0x560, &crate::d3d12::ID3D12_RESOURCE)
            .expect("resource iid");
        image
            .write(0x580, &0xdead_beef_u64.to_le_bytes())
            .expect("resource sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommittedResource",
                &[device, 0x500, 0, 0x520, 0, 0, 0x560, 0x580]
            )
            .expect("buffer for lifetime check")
            .value,
            0
        );
        let buffer = read_u64(&image, 0x580);
        assert_ne!(buffer, 0);
        image
            .write(0x5A0, &crate::d3d12::ID3D12_FENCE)
            .expect("lifetime fence iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateFence",
                &[device, 0, 1, 0x5A0, 0x5C0]
            )
            .expect("lifetime fence")
            .value,
            0
        );
        let lifetime_fence = read_u64(&image, 0x5C0);
        assert_ne!(lifetime_fence, 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueWait",
                &[direct, lifetime_fence, 1]
            )
            .expect("asynchronous queue wait")
            .value,
            0
        );
        assert_eq!(
            gdk.d3d12
                .queue(direct)
                .expect("queue record")
                .native
                .pending_submissions(),
            1
        );
        assert_eq!(
            gdk.d3d12.queue(direct).expect("queue record").submissions,
            2
        );
        assert_eq!(gdk.d3d12.queue_submissions, 2);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueRelease",
                &[direct]
            )
            .expect("pending queue release")
            .value,
            E_FAIL,
            "a queue with outstanding native work cannot be destroyed"
        );
        assert!(gdk.d3d12.queue(direct).is_some());
        assert!(gdk
            .d3d12
            .last_queue_error
            .as_deref()
            .is_some_and(|error| error.contains("queue release refused")));
        let residency_before_deferral = gdk.d3d12_status().residency;
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceRelease",
                &[buffer]
            )
            .expect("deferred resource release")
            .value,
            E_FAIL
        );
        assert!(
            gdk.d3d12.resource(buffer).is_some(),
            "the resource must stay alive while Metal work is outstanding"
        );
        let residency_after_deferral = gdk.d3d12_status().residency;
        assert_eq!(
            residency_after_deferral.cached_resources,
            residency_before_deferral.cached_resources
        );
        assert_eq!(
            residency_after_deferral.cached_bytes,
            residency_before_deferral.cached_bytes
        );
        assert_eq!(
            residency_after_deferral.reuse_hits,
            residency_before_deferral.reuse_hits
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12FenceSignal",
                &[lifetime_fence, 1]
            )
            .expect("release wait")
            .value,
            0
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while gdk
            .d3d12
            .queue(direct)
            .expect("queue record")
            .native
            .pending_submissions()
            != 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceRelease",
                &[buffer]
            )
            .expect("resource release after fence")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12FenceSignal",
                &[lifetime_fence, 0]
            )
            .expect("lower fence signal")
            .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12FenceSetEventOnCompletion",
                &[lifetime_fence, 2, 0]
            )
            .expect("null event notification")
            .value,
            E_NOTIMPL
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12FenceRelease",
                &[lifetime_fence]
            )
            .expect("lifetime fence release")
            .value,
            0
        );
        image
            .write(0x5D0, &0xdead_beef_u64.to_le_bytes())
            .expect("invalid fence sentinel");
        image
            .write(0x5E0, &crate::d3d12::ID3D12_FENCE)
            .expect("invalid fence iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateFence",
                &[device, 0, 2, 0x5E0, 0x5D0]
            )
            .expect("unsupported fence flags")
            .value,
            E_INVALIDARG
        );
        assert_eq!(read_u64(&image, 0x5D0), 0);
        image.write(0x5F0, &[0xff; 16]).expect("wrong fence iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateFence",
                &[device, 0, 1, 0x5F0, 0x5D0]
            )
            .expect("wrong fence interface")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x5D0), 0);

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[direct, u64::from(u32::MAX) + 1, 0x400]
            )
            .expect("oversized submission")
            .value,
            E_INVALIDARG
        );

        for queue in [direct, copy] {
            assert_eq!(
                gdk.call(
                    &mut image,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueRelease",
                    &[queue]
                )
                .expect("queue release")
                .value,
                0
            );
        }
        assert!(gdk.d3d12.queues.is_empty());
        assert_eq!(gdk.d3d12_status().queues_live, 0);
        assert_eq!(gdk.d3d12_status().queues_created, 2);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueGetDesc",
                &[direct, 0x450]
            )
            .expect("released queue")
            .value,
            E_INVALIDARG,
            "a released queue handle is refused"
        );
        let free_objects = gdk.d3d12.free_queue_objects.len();
        for _ in 0..4 {
            image
                .write(0x340, &0xdead_beef_u64.to_le_bytes())
                .expect("repeat queue sentinel");
            assert_eq!(
                gdk.call(
                    &mut image,
                    "d3d12_xs.dll",
                    "D3D12CreateCommandQueue",
                    &[device, 0x300, 0x320, 0x340]
                )
                .expect("repeat queue create")
                .value,
                0
            );
            let repeat = read_u64(&image, 0x340);
            assert_eq!(
                gdk.call(
                    &mut image,
                    "d3d12_xs.dll",
                    "D3D12CommandQueueRelease",
                    &[repeat]
                )
                .expect("repeat queue release")
                .value,
                0
            );
        }
        assert_eq!(
            gdk.d3d12.free_queue_objects.len(),
            free_objects,
            "repeated queue creates reuse the bounded guest object pool"
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[device])
                .expect("device release")
                .value,
            0
        );
        assert!(!gdk.d3d12_status().created);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_allocators_and_command_lists_keep_lifetimes_and_real_empty_submission() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 allocator/list test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100]
            )
            .expect("device")
            .value,
            0
        );
        let device = read_u64(&image, 0x100);
        assert_eq!(gdk.device_refs(), 1, "the device owns one reference");

        image
            .write(0x1E0, &[0xff; 16])
            .expect("wrong allocator iid");
        image
            .write(0x1F0, &0xdead_beef_u64.to_le_bytes())
            .expect("wrong allocator sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[device, 0, 0x1E0, 0x1F0]
            )
            .expect("wrong allocator iid")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x1F0), 0);
        image
            .write(0x200, &crate::d3d12::ID3D12_COMMAND_ALLOCATOR)
            .expect("allocator iid");
        image
            .write(0x220, &0xdead_beef_u64.to_le_bytes())
            .expect("allocator sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[device, 0, 0x200, 0x220]
            )
            .expect("allocator creation")
            .value,
            0
        );
        let allocator = read_u64(&image, 0x220);
        assert_ne!(allocator, 0, "allocator creation publishes a guest object");
        let allocator_vtable = read_u64(&image, allocator);
        assert_eq!(
            read_u64(&image, allocator_vtable + 8 * 8),
            d3d12_allocator_token(8),
            "slot 8 is Reset"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorReset",
                &[allocator]
            )
            .expect("allocator reset with no open lists")
            .value,
            0
        );

        let mut desc = [0_u8; crate::d3d12::CONSOLE_COMMAND_LIST_DESC_BYTES];
        desc[0..4].copy_from_slice(&0_u32.to_le_bytes());
        desc[8..12].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x240, &desc).expect("list descriptor");
        image
            .write(0x260, &crate::d3d12::ID3D12_COMMAND_LIST_X)
            .expect("console list iid");
        image
            .write(0x280, &0xdead_beef_u64.to_le_bytes())
            .expect("list sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0, allocator, 0, 0x260, 0x280]
            )
            .expect("null list descriptor")
            .value,
            E_INVALIDARG
        );
        assert_eq!(read_u64(&image, 0x280), 0);
        image
            .write(0x280, &0xdead_beef_u64.to_le_bytes())
            .expect("list sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x240, allocator, 1, 0x260, 0x280]
            )
            .expect("non-null initial state")
            .value,
            E_NOTIMPL,
            "no PSO is fabricated for an initial pipeline state"
        );
        assert_eq!(read_u64(&image, 0x280), 0);
        image
            .write(0x280, &0xdead_beef_u64.to_le_bytes())
            .expect("list sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x240, allocator, 0, 0x260, 0x280]
            )
            .expect("console list creation")
            .value,
            0
        );
        let list = read_u64(&image, 0x280);
        assert_ne!(list, 0);
        let list_vtable = read_u64(&image, list);
        assert_eq!(read_u64(&image, list_vtable), d3d12_command_list_token(0));
        assert_eq!(
            read_u64(&image, list_vtable + 9 * 8),
            d3d12_command_list_token(9),
            "slot 9 is Close"
        );
        assert_eq!(
            read_u64(&image, list_vtable + 132 * 8),
            d3d12_command_list_token(132),
            "the observed extension slot is present in the 133-entry table"
        );
        image
            .write(0x250, &0xdead_beef_u64.to_le_bytes())
            .expect("second-list sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x240, allocator, 0, 0x260, 0x250]
            )
            .expect("second recording list on the same allocator")
            .value,
            E_INVALIDARG,
            "an allocator can have only one recording command list"
        );
        assert_eq!(read_u64(&image, 0x250), 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[allocator]
            )
            .expect("external allocator release while a list holds it")
            .value,
            1,
            "the list's allocator reference keeps the object alive"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorAddRef",
                &[allocator]
            )
            .expect("restore allocator reference")
            .value,
            2
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorReset",
                &[allocator]
            )
            .expect("allocator reset with an open list")
            .value,
            E_FAIL,
            "an allocator cannot reset while its list is open"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListAddRef",
                &[list]
            )
            .expect("list AddRef")
            .value,
            2
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListRelease",
                &[list]
            )
            .expect("list Release")
            .value,
            1
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("double close")
                .value,
            E_FAIL,
            "D3D12 Close on a closed list fails"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[allocator]
            )
            .expect("release external allocator reference before a closed list")
            .value,
            1,
            "a closed list still holds its allocator reference"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[allocator]
            )
            .expect("allocator over-release with a closed list")
            .value,
            E_FAIL,
            "over-release must not destroy an allocator a closed list still holds"
        );
        assert!(gdk
            .d3d12_status()
            .last_allocator_error
            .as_deref()
            .is_some_and(|error| error.contains("no external reference remains")));
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorAddRef",
                &[allocator]
            )
            .expect("restore allocator reference after over-release")
            .value,
            2
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorReset",
                &[allocator]
            )
            .expect("allocator reset after close")
            .value,
            0
        );

        image
            .write(0x2A0, &[0_u8; crate::d3d12::QUEUE_DESC_BYTES])
            .expect("queue descriptor");
        image
            .write(0x2C0, &crate::d3d12::ID3D12_COMMAND_QUEUE)
            .expect("queue iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueue",
                &[device, 0x2A0, 0x2C0, 0x2E0]
            )
            .expect("queue")
            .value,
            0
        );
        let queue = read_u64(&image, 0x2E0);
        image
            .write(0x300, &list.to_le_bytes())
            .expect("list handle array");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x300]
            )
            .expect("stale closed list after allocator Reset")
            .value,
            E_FAIL,
            "allocator Reset invalidates earlier closed recordings"
        );
        assert!(gdk
            .d3d12_status()
            .last_queue_error
            .as_deref()
            .is_some_and(|error| error.contains("allocator was reset")));
        assert_eq!(gdk.d3d12.queue(queue).expect("queue record").submissions, 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("re-record the stale list against the reset allocator")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close re-recorded list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x300]
            )
            .expect("empty list no-work submission")
            .value,
            0,
            "a closed list with no recorded commands is a no-op with no Metal submission"
        );
        assert_eq!(gdk.d3d12.queue(queue).expect("queue record").submissions, 0);
        assert!(gdk
            .d3d12
            .queue(queue)
            .expect("queue record")
            .last_submission
            .is_none());
        assert_eq!(gdk.d3d12.queue_submissions, 0);
        assert_eq!(gdk.d3d12.last_queue_submission.as_deref(), Some("NoWork"));

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("list reset")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListSlot132",
                &[list]
            )
            .expect("unsupported command")
            .value,
            E_NOTIMPL,
            "a command without a Metal lowering is refused, not recorded as GPU work"
        );
        assert!(gdk
            .d3d12_status()
            .last_command_list_error
            .as_deref()
            .is_some_and(|error| error.contains("no verified Metal lowering")));
        gdk.note_command_list_unsupported(130);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListUnsupported",
                &[list]
            )
            .expect("unobserved command-list slot")
            .value,
            E_NOTIMPL
        );
        assert!(gdk
            .d3d12_status()
            .last_unsupported_command
            .as_deref()
            .is_some_and(|command| command.contains("D3D12CommandListSlot130")));
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close recorded list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x300]
            )
            .expect("unsupported recorded submission")
            .value,
            E_NOTIMPL
        );
        assert_eq!(
            gdk.d3d12.queue(queue).expect("queue record").submissions,
            0,
            "the refused recorded list did not reach Metal"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("reset clears the refused recording")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close after clearing")
                .value,
            0
        );
        image
            .write(0x300, &list.to_le_bytes())
            .expect("list handle array");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x300]
            )
            .expect("no-work submission after Reset")
            .value,
            0,
            "Reset must discard the previous refused recording"
        );
        assert_eq!(gdk.d3d12.queue(queue).expect("queue record").submissions, 0);
        assert_eq!(gdk.d3d12.queue_submissions, 0);
        assert_eq!(gdk.d3d12.last_queue_submission.as_deref(), Some("NoWork"));

        image
            .write(0x320, &crate::d3d12::ID3D12_GRAPHICS_COMMAND_LIST)
            .expect("graphics list iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x240, allocator, 0, 0x320, 0x340]
            )
            .expect("desktop GraphicsCommandList creation")
            .value,
            0
        );
        let graphics_list = read_u64(&image, 0x340);
        assert_ne!(graphics_list, 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListClose",
                &[graphics_list]
            )
            .expect("graphics list close")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListRelease",
                &[graphics_list]
            )
            .expect("graphics list release")
            .value,
            0
        );

        image.write(0x360, &[0xff; 16]).expect("unknown iid");
        image
            .write(0x380, &0xdead_beef_u64.to_le_bytes())
            .expect("query sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListQueryInterface",
                &[list, 0x360, 0x380]
            )
            .expect("unknown list interface")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x380), 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListRelease",
                &[list]
            )
            .expect("final list release")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[allocator]
            )
            .expect("allocator release")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("stale list")
                .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorReset",
                &[allocator]
            )
            .expect("stale allocator")
            .value,
            E_INVALIDARG
        );

        // The allocator must die when its external reference and the list's reference are both
        // gone; releasing the external handle while the list lives only decrements the count.
        image
            .write(0x3A0, &crate::d3d12::ID3D12_COMMAND_ALLOCATOR)
            .expect("second allocator iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[device, 0, 0x3A0, 0x3B0]
            )
            .expect("second allocator")
            .value,
            0
        );
        let second_allocator = read_u64(&image, 0x3B0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x240, second_allocator, 0, 0x260, 0x3C0]
            )
            .expect("second list")
            .value,
            0
        );
        let second_list = read_u64(&image, 0x3C0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[second_allocator]
            )
            .expect("release external allocator reference")
            .value,
            1
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListClose",
                &[second_list]
            )
            .expect("close second list")
            .value,
            0
        );
        image
            .write(0x3D0, &crate::d3d12::ID3D12_COMMAND_ALLOCATOR)
            .expect("third allocator iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[device, 0, 0x3D0, 0x3E0]
            )
            .expect("reset target allocator")
            .value,
            0
        );
        let third_allocator = read_u64(&image, 0x3E0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x240, third_allocator, 0, 0x260, 0x400]
            )
            .expect("busy reset target list")
            .value,
            0
        );
        let third_list = read_u64(&image, 0x400);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[second_list, third_allocator, 0]
            )
            .expect("reset to an allocator with another recording list")
            .value,
            E_INVALIDARG,
            "Reset must reject an allocator already used by a recording list"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListClose",
                &[third_list]
            )
            .expect("close busy reset target list")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListRelease",
                &[third_list]
            )
            .expect("release busy reset target list")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[second_list, third_allocator, 0]
            )
            .expect("switch allocator")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorAddRef",
                &[second_allocator]
            )
            .expect("old allocator freed by the switch")
            .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListClose",
                &[second_list]
            )
            .expect("close second list after switch")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListRelease",
                &[second_list]
            )
            .expect("release second list")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[third_allocator]
            )
            .expect("release reset target allocator")
            .value,
            0
        );

        // Video command-list types are published values but this runtime has no video path.
        image
            .write(0x440, &crate::d3d12::ID3D12_COMMAND_ALLOCATOR)
            .expect("video allocator iid");
        image
            .write(0x450, &0xdead_beef_u64.to_le_bytes())
            .expect("video allocator sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[device, 4, 0x440, 0x450]
            )
            .expect("video allocator")
            .value,
            E_NOTIMPL,
            "a valid video type is unsupported, not an invalid argument"
        );
        assert_eq!(read_u64(&image, 0x450), 0);

        // BUNDLE is a valid D3D12 allocator/list type even though no bundle execution path is
        // implemented; creation and lifecycle must not report E_INVALIDARG.
        image
            .write(0x410, &crate::d3d12::ID3D12_COMMAND_ALLOCATOR)
            .expect("bundle allocator iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[device, 1, 0x410, 0x420]
            )
            .expect("bundle allocator")
            .value,
            0
        );
        let bundle_allocator = read_u64(&image, 0x420);
        desc[0..4].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x240, &desc).expect("bundle list descriptor");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x240, bundle_allocator, 0, 0x260, 0x430]
            )
            .expect("bundle command list")
            .value,
            0
        );
        let bundle_list = read_u64(&image, 0x430);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListClose",
                &[bundle_list]
            )
            .expect("bundle list close")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[bundle_allocator]
            )
            .expect("bundle allocator external release")
            .value,
            1,
            "the bundle list still holds the allocator"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListRelease",
                &[bundle_list]
            )
            .expect("bundle list release destroys its allocator")
            .value,
            0
        );

        assert_eq!(
            gdk.device_refs(),
            2,
            "only the device and the live queue hold device references after every allocator/list is gone"
        );
        let status = gdk.d3d12_status();
        assert_eq!(status.allocators_created, 4);
        assert_eq!(status.allocators_live, 0);
        assert_eq!(status.allocator_release_calls, 7);
        assert_eq!(status.allocator_releases, 4);
        assert_eq!(status.command_lists_created, 5);
        assert_eq!(status.command_lists_live, 0);
        assert_eq!(status.command_list_release_calls, 6);
        assert_eq!(status.command_list_releases, 5);
        assert_eq!(status.command_list_closes, 9);
        assert_eq!(status.command_list_resets, 4);
        assert_eq!(status.command_list_calls, 2);
        assert_eq!(status.unsupported_command_calls, 2);
        assert!(status.last_unsupported_command.is_some());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_xbox_queue_extensions_and_dma_lists_preserve_state() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 Xbox extension test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100]
            )
            .expect("device")
            .value,
            0
        );
        let device = read_u64(&image, 0x100);

        let mut console = [0_u8; 32];
        console[0..4].copy_from_slice(&crate::d3d12::XBOX_COMMAND_LIST_TYPE_DMA.to_le_bytes());
        console[8..12].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x300, &console).expect("console queue desc");
        image
            .write(0x340, &crate::d3d12::ID3D12_COMMAND_QUEUE)
            .expect("queue iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueueX",
                &[device, 0x300, 0x340, 0x350]
            )
            .expect("console queue")
            .value,
            0
        );
        let queue = read_u64(&image, 0x350);
        assert_ne!(queue, 0);
        let vtable = read_u64(&image, queue);
        assert_eq!(read_u64(&image, vtable + 16 * 8), d3d12_queue_token(16));
        assert_eq!(read_u64(&image, vtable + 17 * 8), d3d12_queue_token(17));
        assert_eq!(read_u64(&image, vtable + 18 * 8), d3d12_queue_token(18));
        assert_eq!(read_u64(&image, vtable + 20 * 8), d3d12_queue_token(20));
        assert_eq!(read_u64(&image, vtable + 23 * 8), d3d12_queue_token(23));
        assert_eq!(read_u64(&image, vtable + 24 * 8), d3d12_queue_token(24));
        assert_eq!(read_u64(&image, vtable + 25 * 8), d3d12_queue_token(25));
        assert_eq!(read_u64(&image, vtable + 31 * 8), d3d12_queue_token(31));
        assert_eq!(read_u64(&image, vtable + 32 * 8), d3d12_queue_token(32));
        assert_eq!(read_u64(&image, vtable + 35 * 8), d3d12_queue_token(35));
        assert_eq!(read_u64(&image, vtable + 37 * 8), d3d12_queue_token(37));

        // The newer console GetDesc uses hidden-return order (out, this).
        image.write(0x380, &[0xaa; 16]).expect("desc sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueGetDesc",
                &[0x380, queue]
            )
            .expect("console GetDesc")
            .value,
            0x380,
            "hidden-return GetDesc returns the output pointer in RAX"
        );
        assert_eq!(read_u64(&image, 0x380), 3, "console DMA type maps to COPY");
        assert_eq!(read_u64(&image, 0x388), 1, "timeout flag is retained");

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueGetTimestampFrequency",
                &[queue, 0x3A0]
            )
            .expect("queue timestamp frequency")
            .value,
            0
        );
        assert_eq!(
            read_u64(&image, 0x3A0),
            crate::windows::QPC_TICKS_PER_SECOND
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueGetClockCalibration",
                &[queue, 0x3A8, 0x3B0]
            )
            .expect("queue clock calibration")
            .value,
            0
        );
        let gpu_timestamp = read_u64(&image, 0x3A8);
        let cpu_timestamp = read_u64(&image, 0x3B0);
        assert_eq!(gpu_timestamp, cpu_timestamp);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueGetClockCalibration",
                &[queue, 0x3B8, 0x3C0]
            )
            .expect("second queue clock calibration")
            .value,
            0
        );
        let later_gpu_timestamp = read_u64(&image, 0x3B8);
        let later_cpu_timestamp = read_u64(&image, 0x3C0);
        assert!(later_gpu_timestamp > gpu_timestamp);
        assert_eq!(later_gpu_timestamp, later_cpu_timestamp);

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueSuspendX",
                &[queue, 0x1234]
            )
            .expect("SuspendX")
            .value,
            0
        );
        assert!(gdk.d3d12.queue(queue).expect("queue").suspended);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 0, 0]
            )
            .expect("execute while suspended")
            .value,
            E_FAIL
        );
        assert!(gdk
            .d3d12_status()
            .last_queue_error
            .as_deref()
            .is_some_and(|error| error.contains("suspended")));
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueResumeX",
                &[queue]
            )
            .expect("ResumeX")
            .value,
            0
        );
        assert!(!gdk.d3d12.queue(queue).expect("queue").suspended);

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueuePresentX",
                &[queue, 0, 0, 0]
            )
            .expect("blank PresentX")
            .value,
            0
        );
        assert_eq!(
            gdk.d3d12.last_queue_submission.as_deref(),
            Some("PresentX(blank)")
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueuePresentX",
                &[queue, 1, 0x3C0, 0]
            )
            .expect("plane PresentX")
            .value,
            E_INVALIDARG,
            "a zeroed plane block names no resource"
        );
        assert!(gdk
            .d3d12_status()
            .last_queue_error
            .as_deref()
            .is_some_and(|error| error.contains("PresentX plane is invalid")));
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueuePresentX",
                &[queue, 3, 0x3C0, 0]
            )
            .expect("too many PresentX planes")
            .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueCopyPageMappingsBatchX",
                &[queue]
            )
            .expect("page mapping batch")
            .value,
            E_NOTIMPL
        );
        assert!(gdk
            .d3d12_status()
            .last_queue_error
            .as_deref()
            .is_some_and(|error| error.contains("CopyPageMappingsBatchX")));
        gdk.note_queue_unsupported(14);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueUnsupported",
                &[queue]
            )
            .expect("unobserved queue slot")
            .value,
            E_NOTIMPL
        );
        assert!(gdk
            .d3d12_status()
            .last_queue_error
            .as_deref()
            .is_some_and(|error| error.contains("D3D12CommandQueueSlot14")));
        assert_eq!(gdk.pending_queue_unsupported_slot(), None);

        image
            .write(0x400, &crate::d3d12::ID3D12_COMMAND_ALLOCATOR)
            .expect("DMA allocator iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[
                    device,
                    u64::from(crate::d3d12::XBOX_COMMAND_LIST_TYPE_DMA),
                    0x400,
                    0x410,
                ]
            )
            .expect("DMA allocator")
            .value,
            0
        );
        let allocator = read_u64(&image, 0x410);
        assert_eq!(
            gdk.d3d12.allocator(allocator).expect("allocator").list_type,
            3
        );
        assert_eq!(
            gdk.d3d12
                .allocator(allocator)
                .expect("allocator")
                .generation,
            0
        );
        let mut desc = [0_u8; crate::d3d12::CONSOLE_COMMAND_LIST_DESC_BYTES];
        desc[0..4].copy_from_slice(&crate::d3d12::XBOX_COMMAND_LIST_TYPE_DMA.to_le_bytes());
        desc[8..12].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x420, &desc).expect("DMA list descriptor");
        image
            .write(0x440, &crate::d3d12::ID3D12_DMA_COMMAND_LIST)
            .expect("DMA list iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x420, allocator, 0, 0x440, 0x450]
            )
            .expect("DMA list")
            .value,
            0
        );
        let list = read_u64(&image, 0x450);
        assert_ne!(list, 0);
        assert_eq!(gdk.d3d12.command_list(list).expect("list").list_type, 3);
        assert_eq!(
            gdk.d3d12
                .command_list(list)
                .expect("list")
                .allocator_generation,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListQueryInterface",
                &[list, 0x440, 0x460]
            )
            .expect("DMA interface query")
            .value,
            0
        );
        assert_eq!(read_u64(&image, 0x460), list);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListRelease",
                &[list]
            )
            .expect("release queried list reference")
            .value,
            1
        );

        image
            .write(0x480, &list.to_le_bytes())
            .expect("list handle array");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandListsX",
                &[queue, 1, 0x480, 0x1234_5678, 3]
            )
            .expect("open list through ExecuteCommandListsX")
            .value,
            E_FAIL
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close DMA list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandListsX",
                &[queue, 1, 0x480, 0x1234_5678, 3]
            )
            .expect("ExecuteCommandListsX")
            .value,
            0
        );
        assert_eq!(gdk.d3d12.last_queue_submission.as_deref(), Some("NoWork"));
        let queue_record = gdk.d3d12.queue(queue).expect("queue");
        assert_eq!(queue_record.last_frame_token, Some(0x1234_5678));
        assert_eq!(queue_record.last_submit_flags, Some(3));
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorReset",
                &[allocator]
            )
            .expect("allocator reset")
            .value,
            0
        );
        assert_eq!(
            gdk.d3d12
                .allocator(allocator)
                .expect("allocator")
                .generation,
            1
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandListsX",
                &[queue, 1, 0x480, 0x1234_5678, 3]
            )
            .expect("stale list after allocator reset")
            .value,
            E_FAIL
        );
        assert!(gdk
            .d3d12_status()
            .last_queue_error
            .as_deref()
            .is_some_and(|error| error.contains("allocator was reset")));
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("reset list after allocator reset")
            .value,
            0
        );
        assert_eq!(
            gdk.d3d12
                .command_list(list)
                .expect("list")
                .allocator_generation,
            1
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close reset list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandListsX",
                &[queue, 1, 0x480, 0x1234_5678, 3]
            )
            .expect("fresh list after reset")
            .value,
            0
        );

        // A DMA command-list IID is refused for a non-COPY list.
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[device, 0, 0x400, 0x4A0]
            )
            .expect("direct allocator")
            .value,
            0
        );
        let direct_allocator = read_u64(&image, 0x4A0);
        desc[0..4].copy_from_slice(&0_u32.to_le_bytes());
        image.write(0x4B0, &desc).expect("direct list desc");
        image
            .write(0x4D0, &0xdead_beef_u64.to_le_bytes())
            .expect("direct list sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x4B0, direct_allocator, 0, 0x440, 0x4D0]
            )
            .expect("DMA IID on direct list")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x4D0), 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[direct_allocator]
            )
            .expect("release direct allocator")
            .value,
            0
        );

        image
            .write(0x4E0, &crate::d3d12::ID3D12_FENCE)
            .expect("fence iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateFence",
                &[device, 0, 0, 0x4E0, 0x4F0]
            )
            .expect("fence")
            .value,
            0
        );
        let fence = read_u64(&image, 0x4F0);
        assert_ne!(fence, 0);
        let submissions_before = gdk.d3d12.queue(queue).expect("queue").submissions;
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueSignalX",
                &[queue, fence, 1, 1]
            )
            .expect("SignalX")
            .value,
            0
        );
        gdk.d3d12
            .fence(fence)
            .expect("fence")
            .native
            .wait_until(1, std::time::Duration::from_secs(2))
            .expect("SignalX completes through Metal");
        assert_eq!(
            gdk.d3d12.queue(queue).expect("queue").submissions,
            submissions_before + 1
        );
        assert_eq!(gdk.d3d12.queue_submissions, submissions_before + 1);
        assert_eq!(gdk.d3d12.fence_queue_signals, 1);
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12FenceRelease", &[fence])
                .expect("release fence")
                .value,
            0
        );

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListRelease",
                &[list]
            )
            .expect("release list")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandAllocatorRelease",
                &[allocator]
            )
            .expect("release allocator")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueRelease",
                &[queue]
            )
            .expect("release queue")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[device])
                .expect("release device")
                .value,
            0
        );
        let status = gdk.d3d12_status();
        assert_eq!(status.command_lists_live, 0);
        assert_eq!(status.allocators_live, 0);
        assert_eq!(status.queues_live, 0);
        assert!(!status.created);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_queue_probe_skips_empty_work_and_submits_filled_metal_work() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 queue probe test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let report = gdk
            .d3d12_queue_probe(&mut image)
            .expect("real Metal queue probe");
        assert!(report.contains("real Metal queue type=DIRECT"));
        assert!(report.contains("submissions=1"));
        assert!(report.contains("empty=NoWork"));
        assert!(report.contains("fill=Completed"));
        assert!(report.contains("filled=64/64"));
        assert!(report.contains("live=0"));
        assert!(gdk.d3d12.queues.is_empty());
        assert!(gdk.d3d12.resources.is_empty());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_fence_probe_notifies_a_guest_event_after_real_metal_completion() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 fence probe test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let hits = Arc::new(std::sync::atomic::AtomicU64::new(0));
        gdk.set_guest_event_signal(Arc::new(TestEventSink {
            expected: 0x5151,
            hits: Arc::clone(&hits),
        }));
        let mut image = Image::new(0x800, 0x10_0000);
        let report = gdk
            .d3d12_fence_probe(&mut image, 0x5151)
            .expect("real Metal fence probe");
        assert!(report.contains("real Metal fence initial=0 value=1"));
        assert!(report.contains("event=Notified"));
        assert!(report.contains("queue_wait=Completed"));
        assert!(report.contains("value=2"));
        assert!(report.contains("resource_guard=refused_then_released"));
        assert!(report.contains("live=0"));
        assert!(
            hits.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "the actual guest event was not signalled"
        );
        assert!(gdk.d3d12.fences.is_empty());
        assert!(gdk.d3d12.queues.is_empty());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_fence_probe_rejects_an_event_handle_that_is_not_live() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 stale event test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        gdk.set_guest_event_signal(Arc::new(TestEventSink {
            expected: 0x5151,
            hits: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }));
        let mut image = Image::new(0x800, 0x10_0000);
        let error = gdk
            .d3d12_fence_probe(&mut image, 0x9999)
            .expect_err("a stale event must not be accepted");
        assert!(
            error.contains("SetEventOnCompletion returned 0x80070057"),
            "unexpected stale-event error: {error}"
        );
        assert!(gdk.d3d12.fences.is_empty(), "probe leaked a fence record");
        assert!(gdk.d3d12.queues.is_empty(), "probe leaked a queue record");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_committed_resources_are_real_metal_allocations_with_bounded_lifetimes() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 resource test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100],
            )
            .expect("device")
            .value,
            0
        );
        let device = read_u64(&image, 0x100);
        assert_ne!(device, 0);
        image
            .write(
                0x1E0,
                &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
            )
            .expect("default heap");
        image
            .write(0x260, &crate::d3d12::ID3D12_RESOURCE)
            .expect("resource iid");
        let mut buffer = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
        buffer[0..4].copy_from_slice(&1_u32.to_le_bytes());
        buffer[16..24].copy_from_slice(&4096_u64.to_le_bytes());
        buffer[24..28].copy_from_slice(&1_u32.to_le_bytes());
        buffer[28..30].copy_from_slice(&1_u16.to_le_bytes());
        buffer[30..32].copy_from_slice(&1_u16.to_le_bytes());
        buffer[36..40].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x200, &buffer).expect("buffer desc");
        let create = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommittedResource",
                &[device, 0x1E0, 0, 0x200, 0, 0, 0x260, 0x280],
            )
            .expect("buffer");
        assert_eq!(create.value, 0);
        let buffer_object = read_u64(&image, 0x280);
        assert_ne!(buffer_object, 0);
        let vtable = read_u64(&image, buffer_object);
        assert_eq!(
            read_u64(&image, vtable + 10 * 8),
            d3d12_resource_token(10),
            "slot 10 is GetDesc"
        );
        assert_ne!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceGetGPUVirtualAddress",
                &[buffer_object],
            )
            .expect("gpu address")
            .value,
            0,
            "a real Metal buffer has a GPU address"
        );
        image
            .write(0x2A0, &0xdead_beef_u64.to_le_bytes())
            .expect("device sentinel");
        image
            .write(0x2C0, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid for resource");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceGetDevice",
                &[buffer_object, 0x2C0, 0x2A0],
            )
            .expect("resource device")
            .value,
            0
        );
        assert_eq!(read_u64(&image, 0x2A0), device);
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[device])
                .expect("release returned device")
                .value,
            2,
            "the caller owns the GetDevice reference"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceGetDesc",
                &[buffer_object, 0x300],
            )
            .expect("desc")
            .value,
            0
        );
        assert_eq!(&image.0[0x300..0x304], &1_u32.to_le_bytes());
        assert_eq!(&image.0[0x310..0x318], &4096_u64.to_le_bytes());

        // UPLOAD heap: Map gives the guest a writable backing range and Unmap copies it into
        // the real shared MTLBuffer.
        image
            .write(
                0x1E0,
                &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
            )
            .expect("upload heap");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommittedResource",
                &[device, 0x1E0, 0, 0x200, 0, 0, 0x260, 0x280],
            )
            .expect("upload buffer")
            .value,
            0
        );
        let upload = read_u64(&image, 0x280);
        let used_after_upload = gdk.used;
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceMap",
                &[upload, 0, 0, 0],
            )
            .expect("null map output")
            .value,
            E_POINTER
        );
        image
            .write(0x2A0, &0xdead_beef_u64.to_le_bytes())
            .expect("map sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceMap",
                &[upload, 0, 0, 0x2A0],
            )
            .expect("map")
            .value,
            0,
            "Map returns HRESULT and writes ppData"
        );
        let mapped = read_u64(&image, 0x2A0);
        assert_ne!(mapped, 0);
        image
            .write(mapped, b"Metal-backed")
            .expect("guest upload write");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceUnmap",
                &[upload, 0, 0],
            )
            .expect("unmap")
            .value,
            0
        );
        let contents = gdk
            .d3d12
            .resource(upload)
            .and_then(ResourceRecord::buffer)
            .and_then(|buffer| buffer.contents())
            .expect("upload contents");
        let copied = unsafe { std::slice::from_raw_parts(contents.cast::<u8>(), 12) };
        assert_eq!(copied, b"Metal-backed");
        assert_eq!(
            gdk.used, used_after_upload,
            "Unmap releases the guest mirror"
        );

        // A DEFAULT texture is a real MTLTexture and a release removes its live record.
        let mut texture = buffer;
        texture[0..4].copy_from_slice(&3_u32.to_le_bytes());
        texture[16..24].copy_from_slice(&64_u64.to_le_bytes());
        texture[24..28].copy_from_slice(&64_u32.to_le_bytes());
        texture[32..36].copy_from_slice(&28_u32.to_le_bytes());
        image.write(0x200, &texture).expect("texture desc");
        image
            .write(
                0x1E0,
                &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
            )
            .expect("default heap");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommittedResource",
                &[device, 0x1E0, 0, 0x200, 0, 0, 0x260, 0x280],
            )
            .expect("texture")
            .value,
            0,
            "texture error: {:?}",
            gdk.d3d12.last_resource_error
        );
        let texture_object = read_u64(&image, 0x280);
        assert!(matches!(
            gdk.d3d12
                .resource(texture_object)
                .expect("texture record")
                .native,
            crate::d3d12::NativeResource::Texture(_)
        ));
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceRelease",
                &[texture_object],
            )
            .expect("texture release")
            .value,
            0
        );
        assert!(gdk.d3d12.resource(texture_object).is_none());
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceRelease",
                &[upload],
            )
            .expect("upload release")
            .value,
            0
        );

        // Invalid format and an invalid heap clear the output and allocate nothing.
        image.write(0x200, &buffer).expect("restore buffer desc");
        image.0[0x220..0x224].copy_from_slice(&0x7777_u32.to_le_bytes());
        image
            .write(0x280, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel output");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommittedResource",
                &[device, 0x1E0, 0, 0x200, 0, 0, 0x260, 0x280],
            )
            .expect("invalid format")
            .value,
            E_INVALIDARG
        );
        assert_eq!(read_u64(&image, 0x280), 0);

        image
            .write(
                0x1E0,
                &[9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
            )
            .expect("invalid heap");
        image
            .write(0x280, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel output");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommittedResource",
                &[device, 0x1E0, 0, 0x200, 0, 0, 0x260, 0x280],
            )
            .expect("invalid heap")
            .value,
            E_INVALIDARG
        );
        assert_eq!(read_u64(&image, 0x280), 0);
        image
            .write(
                0x1E0,
                &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
            )
            .expect("restore default heap");

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceRelease",
                &[buffer_object],
            )
            .expect("buffer release")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceGetDesc",
                &[buffer_object, 0x300],
            )
            .expect("released resource")
            .value,
            E_INVALIDARG,
            "a released guest handle is refused"
        );
        assert!(gdk.d3d12.resources.is_empty(), "no live resources remain");
        assert_eq!(gdk.d3d12_status().buffers_live, 0);
        assert_eq!(gdk.d3d12_status().textures_live, 0);
        assert_eq!(gdk.d3d12_status().live_native_bytes, 0);
        let free_objects = gdk.d3d12.free_resource_objects.len();
        for _ in 0..4 {
            image.write(0x200, &buffer).expect("repeat buffer desc");
            assert_eq!(
                gdk.call(
                    &mut image,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[device, 0x1E0, 0, 0x200, 0, 0, 0x260, 0x280],
                )
                .expect("repeat create")
                .value,
                0
            );
            let repeat = read_u64(&image, 0x280);
            assert_eq!(
                gdk.call(
                    &mut image,
                    "d3d12_xs.dll",
                    "D3D12ResourceRelease",
                    &[repeat],
                )
                .expect("repeat release")
                .value,
                0
            );
        }
        assert_eq!(
            gdk.d3d12.free_resource_objects.len(),
            free_objects,
            "repeated creates reuse the bounded guest object pool"
        );
        assert!(gdk.d3d12.resources.is_empty());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_resource_cache_reuses_allocations_and_respects_soft_budget() {
        use crate::d3d12::ResourceCacheKey;
        let Ok(metal) = MetalBackend::initialize_in_memory() else {
            eprintln!("skipping D3D12 residency test: this Mac has no Metal device");
            return;
        };
        const U: u64 = 64 << 10;
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let initial = gdk.d3d12_status().residency;
        assert!(
            initial.budget_bytes > 0,
            "Metal must report a working-set budget"
        );
        assert!(initial.headroom_bytes > 0);
        assert_eq!(
            initial.soft_limit_bytes,
            initial.budget_bytes - initial.headroom_bytes
        );
        // 6 units of budget, 1 unit of headroom (soft limit 5 units), 2 units of idle cache.
        gdk.d3d12
            .set_residency_policy(ResidencyPolicy::new(6 * U, U, 2 * U));
        let mut image = Image::new(0x800, 0x10_0000);
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100],
            )
            .expect("device")
            .value,
            0
        );
        let device = read_u64(&image, 0x100);
        assert_ne!(device, 0);
        image
            .write(
                0x1E0,
                &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
            )
            .expect("default heap");
        image
            .write(0x260, &crate::d3d12::ID3D12_RESOURCE)
            .expect("resource iid");

        let create_buffer = |gdk: &mut Gdk, image: &mut Image, size: u64| -> u64 {
            let mut desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
            desc[0..4].copy_from_slice(&1_u32.to_le_bytes());
            desc[16..24].copy_from_slice(&size.to_le_bytes());
            desc[24..28].copy_from_slice(&1_u32.to_le_bytes());
            desc[28..30].copy_from_slice(&1_u16.to_le_bytes());
            desc[30..32].copy_from_slice(&1_u16.to_le_bytes());
            desc[36..40].copy_from_slice(&1_u32.to_le_bytes());
            image.write(0x200, &desc).expect("buffer descriptor");
            let result = gdk
                .call(
                    &mut *image,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[device, 0x1E0, 0, 0x200, 0, 0, 0x260, 0x280],
                )
                .expect("create buffer");
            assert_eq!(
                result.value, 0,
                "create failed: {:?}",
                gdk.d3d12.last_resource_error
            );
            read_u64(image, 0x280)
        };
        let release = |gdk: &mut Gdk, image: &mut Image, resource: u64| {
            assert_eq!(
                gdk.call(
                    &mut *image,
                    "d3d12_xs.dll",
                    "D3D12ResourceRelease",
                    &[resource],
                )
                .expect("release")
                .value,
                0
            );
        };
        let gpu_address = |gdk: &mut Gdk, image: &mut Image, resource: u64| -> u64 {
            gdk.call(
                &mut *image,
                "d3d12_xs.dll",
                "D3D12ResourceGetGPUVirtualAddress",
                &[resource],
            )
            .expect("gpu address")
            .value
        };
        let create_texture = |gdk: &mut Gdk, image: &mut Image| -> u64 {
            let mut desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
            desc[0..4].copy_from_slice(&3_u32.to_le_bytes());
            desc[16..24].copy_from_slice(&64_u64.to_le_bytes());
            desc[24..28].copy_from_slice(&64_u32.to_le_bytes());
            desc[28..30].copy_from_slice(&1_u16.to_le_bytes());
            desc[30..32].copy_from_slice(&1_u16.to_le_bytes());
            desc[32..36].copy_from_slice(&28_u32.to_le_bytes());
            desc[36..40].copy_from_slice(&1_u32.to_le_bytes());
            image.write(0x200, &desc).expect("texture descriptor");
            let result = gdk
                .call(
                    &mut *image,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[device, 0x1E0, 0, 0x200, 0, 0, 0x260, 0x280],
                )
                .expect("create texture");
            assert_eq!(
                result.value, 0,
                "texture create failed: {:?}",
                gdk.d3d12.last_resource_error
            );
            read_u64(image, 0x280)
        };

        // (a) A released buffer is kept and reused for an identical descriptor.
        let first = create_buffer(&mut gdk, &mut image, U);
        let first_address = gpu_address(&mut gdk, &mut image, first);
        assert_ne!(first_address, 0);
        assert_eq!(gdk.d3d12_status().live_native_bytes, U);
        release(&mut gdk, &mut image, first);
        let status = gdk.d3d12_status();
        assert_eq!(status.residency.live_bytes, 0);
        assert_eq!(status.residency.cached_resources, 1);
        assert_eq!(status.residency.cached_bytes, U);

        let reused = create_buffer(&mut gdk, &mut image, U);
        assert_eq!(
            gpu_address(&mut gdk, &mut image, reused),
            first_address,
            "an identical descriptor must reuse the cached native buffer"
        );
        let status = gdk.d3d12_status();
        assert_eq!(status.residency.reuse_hits, 1);
        assert_eq!(status.residency.cached_resources, 0);
        assert_eq!(status.residency.live_bytes, U);
        release(&mut gdk, &mut image, reused);

        // (b) A two-unit resource evicts the older one-unit cache entry under the two-unit cap.
        let two_units = create_buffer(&mut gdk, &mut image, 2 * U);
        release(&mut gdk, &mut image, two_units);
        let status = gdk.d3d12_status();
        assert_eq!(status.residency.evictions, 1);
        assert_eq!(status.residency.evicted_bytes, U);
        assert_eq!(status.residency.cached_resources, 1);
        assert_eq!(status.residency.cached_bytes, 2 * U);

        let one_unit = create_buffer(&mut gdk, &mut image, U);
        let one_unit_address = gpu_address(&mut gdk, &mut image, one_unit);
        assert_ne!(one_unit_address, 0);
        release(&mut gdk, &mut image, one_unit);
        let status = gdk.d3d12_status();
        assert_eq!(status.residency.evictions, 2);
        assert_eq!(status.residency.evicted_bytes, 3 * U);
        assert_eq!(status.residency.cached_resources, 1);
        assert_eq!(status.residency.cached_bytes, U);

        let reused_again = create_buffer(&mut gdk, &mut image, U);
        assert_eq!(
            gpu_address(&mut gdk, &mut image, reused_again),
            one_unit_address,
            "the newest cache entry is reused"
        );
        assert_eq!(gdk.d3d12_status().residency.reuse_hits, 2);
        release(&mut gdk, &mut image, reused_again);

        // (c) A live allocation over the soft limit still succeeds; trimming frees the cache
        // first and the overflow is counted rather than turned into an allocation failure.
        let big = create_buffer(&mut gdk, &mut image, 6 * U);
        let status = gdk.d3d12_status();
        assert_eq!(status.residency.live_bytes, 6 * U);
        assert_eq!(status.residency.soft_limit_bytes, 5 * U);
        assert_eq!(status.residency.overflow_events, 1);
        assert_eq!(status.residency.peak_overflow_bytes, U);
        assert_eq!(status.residency.evictions, 3);
        assert_eq!(status.residency.cached_resources, 0);
        release(&mut gdk, &mut image, big);
        let status = gdk.d3d12_status();
        assert_eq!(status.live_native_bytes, 0);
        assert_eq!(status.residency.cached_resources, 0);
        assert_eq!(status.residency.cached_bytes, 0);

        // (d) Textures use the same exact-match cache and count their estimated bytes.
        let texture_bytes = 64 * 64 * 4;
        let texture = create_texture(&mut gdk, &mut image);
        let status = gdk.d3d12_status();
        assert_eq!(status.live_native_bytes, texture_bytes);
        assert_eq!(status.textures_live, 1);
        release(&mut gdk, &mut image, texture);
        let status = gdk.d3d12_status();
        assert_eq!(status.residency.cached_resources, 1);
        assert_eq!(status.residency.cached_bytes, texture_bytes);
        let texture_again = create_texture(&mut gdk, &mut image);
        let status = gdk.d3d12_status();
        assert_eq!(status.residency.reuse_hits, 3);
        assert_eq!(status.residency.cached_resources, 0);
        assert_eq!(status.live_native_bytes, texture_bytes);
        release(&mut gdk, &mut image, texture_again);

        // (e) Mapped shared resources free their guest mapping and are never cached; the same
        // descriptor is cached after an unmapped release and reused.
        image
            .write(
                0x1E0,
                &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
            )
            .expect("upload heap");
        let mapped = create_buffer(&mut gdk, &mut image, 4096);
        image
            .write(0x2A0, &0_u64.to_le_bytes())
            .expect("map sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceMap",
                &[mapped, 0, 0, 0x2A0]
            )
            .expect("map shared buffer")
            .value,
            0
        );
        assert_ne!(read_u64(&image, 0x2A0), 0);
        let hits_before = gdk.d3d12_status().residency.reuse_hits;
        release(&mut gdk, &mut image, mapped);
        let status = gdk.d3d12_status();
        assert_eq!(status.live_native_bytes, 0);
        assert_eq!(status.residency.cached_resources, 1);
        assert_eq!(status.residency.cached_bytes, texture_bytes);
        assert_eq!(status.residency.reuse_hits, hits_before);

        let unmapped = create_buffer(&mut gdk, &mut image, 4096);
        let unmapped_address = gpu_address(&mut gdk, &mut image, unmapped);
        assert_ne!(unmapped_address, 0);
        assert_eq!(gdk.d3d12_status().residency.reuse_hits, hits_before);
        release(&mut gdk, &mut image, unmapped);
        assert_eq!(gdk.d3d12_status().residency.cached_resources, 2);
        let reused_shared = create_buffer(&mut gdk, &mut image, 4096);
        assert_eq!(
            gpu_address(&mut gdk, &mut image, reused_shared),
            unmapped_address
        );
        assert_eq!(gdk.d3d12_status().residency.reuse_hits, hits_before + 1);
        release(&mut gdk, &mut image, reused_shared);

        // Both storage modes produce a distinct cache key, and no guest handle survived release.
        let desc = crate::d3d12::ResourceDesc::parse(&[0_u8; crate::d3d12::RESOURCE_DESC_BYTES]);
        let heap = crate::d3d12::HeapProperties {
            kind: 1,
            cpu_pages: 0,
            pool: 0,
            creation_nodes: 1,
            visible_nodes: 1,
        };
        let key_private =
            ResourceCacheKey::new(desc, heap, crate::d3d12::MetalResourceStorage::Private);
        let key_shared =
            ResourceCacheKey::new(desc, heap, crate::d3d12::MetalResourceStorage::Shared);
        assert_ne!(key_private, key_shared);

        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[device])
                .expect("device release")
                .value,
            0
        );
        assert!(gdk.d3d12.resources.is_empty());
        let status = gdk.d3d12_status();
        assert_eq!(status.residency.cached_resources, 0);
        assert_eq!(status.residency.cached_bytes, 0);
        assert_eq!(status.residency.live_bytes, 0);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_present_probe_renders_and_traces_the_first_frame() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 present probe test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let report = gdk
            .d3d12_present_probe(&mut image)
            .expect("real Metal present probe");
        assert!(report.contains("real Metal present pass PresentX frame=1"));
        assert!(report.contains("16x16 RGBA8Unorm"));
        assert!(report.contains("first_pixel=(255,0,0,255)"));
        assert!(report.contains("live=0"));
        assert!(gdk.d3d12.resources.is_empty());
        assert!(gdk.d3d12.queues.is_empty());
        let status = gdk.d3d12_status();
        assert_eq!(status.present_attempts, 1);
        assert_eq!(status.presents, 1);
        assert_eq!(status.present_planes, 1);
        let trace = status.first_present.expect("first-present trace");
        assert_eq!(trace.frame_token, 0x6A75_0001);
        assert_eq!((trace.width, trace.height), (16, 16));
        assert_eq!(trace.format_name, "RGBA8Unorm");
        assert_ne!(trace.checksum, 0);
        assert_eq!(status.last_present, Some(trace));
        assert!(status.last_present_error.is_none());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_resource_probe_creates_and_releases_real_metal_allocations() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 resource probe test: this Mac has no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let report = gdk
            .d3d12_resource_probe(&mut image)
            .expect("real Metal resource probe");
        assert!(report.contains("real Metal buffer 4096 bytes"));
        assert!(report.contains("real Metal texture 64x64 RGBA8"));
        assert!(report.contains("live=0"));
        assert!(gdk.d3d12.resources.is_empty());
        assert_eq!(gdk.d3d12_status().live_native_bytes, 0);
    }

    #[test]
    fn d3d12_create_without_metal_is_a_structured_refusal() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x8_0000);
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image
            .write(0x100, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel");
        let create = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100],
            )
            .expect("creation");
        assert_eq!(create.value, DXGI_ERROR_UNSUPPORTED);
        assert_eq!(
            read_u64(&image, 0x100),
            0,
            "failure publishes a null device"
        );
        assert_eq!(
            gdk.d3d12_status().last_create_hresult,
            Some(DXGI_ERROR_UNSUPPORTED as u32)
        );

        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0x1, 0x180, 0x120, 0x100]
            )
            .expect("invalid adapter")
            .value,
            E_INVALIDARG
        );
    }

    #[test]
    fn d3d12_create_validates_guest_arguments_and_iids() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 validation test: this Mac has no Metal device");
            return;
        };
        let mut gdk = gdk();
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x400, 0x8_0000);
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image.write(0x120, &[0xff; 16]).expect("unsupported iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100]
            )
            .expect("unsupported iid")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x100), 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0]
            )
            .expect("null output")
            .value,
            E_POINTER
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0, 0x120, 0x100]
            )
            .expect("null parameters")
            .value,
            E_INVALIDARG
        );
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("restore device iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100]
            )
            .expect("valid after failures")
            .value,
            0
        );
    }

    #[test]
    fn dstorage_factory_returns_a_real_staging_buffer_and_unsupported_slots() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x8_0000);
        image
            .write(0x120, &DSTORAGE_FACTORY_ID)
            .expect("factory iid");
        let create = gdk
            .call(
                &mut image,
                "XCRDAPI.dll",
                "DStorageGetFactory",
                &[0x120, 0x100],
            )
            .expect("factory creation");
        assert_eq!(create.value, 0, "DStorageGetFactory succeeds");
        let object = read_u64(&image, 0x100);
        assert_ne!(object, 0);
        let vtable = read_u64(&image, object);
        assert_eq!(
            read_u64(&image, vtable + (DSTORAGE_STAGING_SLOT as u64) * 8),
            dstorage_token(DSTORAGE_STAGING_SLOT),
            "the observed slot has the real staging-buffer handler"
        );

        image.write(0x140, &IID_IUNKNOWN).expect("iunknown iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "XCRDAPI.dll",
                "QueryInterface",
                &[object, 0x140, 0x108]
            )
            .expect("query interface")
            .value,
            0
        );
        assert_eq!(read_u64(&image, 0x108), object);

        image.write(0x140, &[0xff; 16]).expect("bad iid");
        image
            .write(0x108, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "XCRDAPI.dll",
                "QueryInterface",
                &[object, 0x140, 0x108]
            )
            .expect("unsupported interface")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x108), 0, "failed query clears output");

        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "AddRef", &[object])
                .expect("addref")
                .value,
            3
        );
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "Release", &[object])
                .expect("release")
                .value,
            2
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "XCRDAPI.dll",
                "SetStagingBufferSize",
                &[object, 0x0200_0000]
            )
            .expect("staging size")
            .value,
            0
        );
        assert_eq!(gdk.dstorage_staging_bytes(), 32 * 1024 * 1024);
        assert_eq!(
            gdk.call(
                &mut image,
                "XCRDAPI.dll",
                "SetStagingBufferSize",
                &[object, 1]
            )
            .expect("invalid staging size")
            .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "DStorageUnsupported", &[object])
                .expect("unverified slot")
                .value,
            0x8000_4001,
            "an unverified factory slot is E_NOTIMPL"
        );
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "Release", &[object])
                .expect("release")
                .value,
            1
        );
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "Release", &[object])
                .expect("final release")
                .value,
            0
        );
        assert_eq!(
            gdk.dstorage_staging_bytes(),
            0,
            "final release drops the factory staging allocation"
        );
    }

    #[test]
    fn dstorage_factory_rejects_invalid_arguments_without_committing_an_object() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        image
            .write(0x120, &DSTORAGE_FACTORY_ID)
            .expect("factory iid");
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "DStorageGetFactory", &[0x120, 0])
                .expect("null out")
                .value,
            E_POINTER
        );
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "DStorageGetFactory", &[0, 0x100])
                .expect("null iid")
                .value,
            E_INVALIDARG
        );
        assert_eq!(read_u64(&image, 0x100), 0);
        image.write(0x120, &[0xff; 16]).expect("bad iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "XCRDAPI.dll",
                "DStorageGetFactory",
                &[0x120, 0x100]
            )
            .expect("wrong iid")
            .value,
            E_NOINTERFACE
        );
        assert_eq!(read_u64(&image, 0x100), 0);
        assert!(gdk.dstorage_object.is_none());
        assert_eq!(gdk.dstorage_refs, 0);
    }

    #[test]
    fn file_attributes_are_read_only_g_drive_metadata() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "elvora-file-attributes-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("temp package");
        std::fs::write(root.join("appdata0.rpf"), b"RPF").expect("package file");
        let mut gdk = gdk();
        gdk.set_game_root(root.clone());
        let mut image = Image::new(0x400, 0x4_0000);
        let write_path = |image: &mut Image, text: &str, at: u64| {
            for (index, unit) in text.encode_utf16().chain(std::iter::once(0)).enumerate() {
                image
                    .write(at + index as u64 * 2, &unit.to_le_bytes())
                    .expect("guest path");
            }
        };
        write_path(&mut image, "G:\\appdata0.rpf", 0x100);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "GetFileAttributesW",
                &[0x100]
            )
            .expect("file attributes")
            .value,
            0x80,
            "the real package file is a normal file"
        );
        write_path(&mut image, "G:\\", 0x200);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "GetFileAttributesW",
                &[0x200]
            )
            .expect("directory attributes")
            .value,
            0x10
        );
        for (at, path) in [
            (0x240, "G:\\missing"),
            (0x280, "G:\\..\\appdata0.rpf"),
            (0x2c0, "C:\\appdata0.rpf"),
        ] {
            write_path(&mut image, path, at);
            assert_eq!(
                gdk.call(
                    &mut image,
                    "api-ms-win-core-file-l1-1-0.dll",
                    "GetFileAttributesW",
                    &[at]
                )
                .expect("refused path")
                .value,
                0xffff_ffff,
                "{path} must not resolve"
            );
        }
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn dstorage_open_file_returns_a_real_handle() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "elvora-dstorage-file-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("temp package");
        std::fs::write(root.join("appdata0.rpf"), b"RPF").expect("package file");
        let mut gdk = gdk();
        gdk.set_game_root(root.clone());
        let mut image = Image::new(0x400, 0x4_0000);
        image
            .write(0x120, &DSTORAGE_FACTORY_ID)
            .expect("factory iid");
        let factory = gdk
            .call(
                &mut image,
                "XCRDAPI.dll",
                "DStorageGetFactory",
                &[0x120, 0x100],
            )
            .expect("factory")
            .value;
        assert_eq!(factory, 0);
        let factory = read_u64(&image, 0x100);
        for (index, unit) in "G:\\appdata0.rpf"
            .encode_utf16()
            .chain(std::iter::once(0))
            .enumerate()
        {
            image
                .write(0x200 + index as u64 * 2, &unit.to_le_bytes())
                .expect("path");
        }
        image.write(0x140, &DSTORAGE_FILE_ID).expect("file iid");
        let opened = gdk
            .call(
                &mut image,
                "XCRDAPI.dll",
                "OpenFile",
                &[factory, 0x200, 0x140, 0x108],
            )
            .expect("open file");
        assert_eq!(opened.value, 0, "real package file opens");
        let file = read_u64(&image, 0x108);
        assert_ne!(file, 0);
        let file_vtable = read_u64(&image, file);
        assert_eq!(
            read_u64(&image, file_vtable + 3 * 8),
            dstorage_file_token(3),
            "Close is the documented slot 3"
        );
        assert_eq!(
            read_u64(&image, file_vtable + 4 * 8),
            dstorage_file_token(4),
            "GetHandle is the documented slot 4"
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "XCRDAPI.dll",
                "OpenFile",
                &[0, 0x200, 0x140, 0x118]
            )
            .expect("invalid factory open")
            .value,
            E_INVALIDARG
        );
        std::fs::create_dir(root.join("dir.rpf")).expect("package directory");
        for (index, unit) in "G:\\dir.rpf"
            .encode_utf16()
            .chain(std::iter::once(0))
            .enumerate()
        {
            image
                .write(0x300 + index as u64 * 2, &unit.to_le_bytes())
                .expect("directory path");
        }
        assert_eq!(
            gdk.call(
                &mut image,
                "XCRDAPI.dll",
                "OpenFile",
                &[factory, 0x300, 0x140, 0x118]
            )
            .expect("directory open")
            .value,
            0x8007_0005
        );
        assert_eq!(read_u64(&image, 0x118), 0);
        let handle = gdk
            .call(&mut image, "XCRDAPI.dll", "GetHandle", &[file])
            .expect("get handle")
            .value;
        assert_ne!(handle, 0xffff_ffff_ffff_ffff);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "GetFileSizeEx",
                &[handle, 0x180]
            )
            .expect("size from get-handle")
            .value,
            1
        );
        assert_eq!(read_u64(&image, 0x180), 3);
        image.0[0x1c0..0x1d0].fill(0);
        image.0[0x180..0x183].fill(0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[handle, 0x180, 3, 0x1a0, 0x1c0]
            )
            .expect("get-handle read")
            .value,
            1
        );
        assert_eq!(&image.0[0x180..0x183], b"RPF");
        assert_eq!(read_u64(&image, 0x1a0) as u32, 3);
        assert!(gdk.close_host_file(handle));
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "Close", &[file])
                .expect("close")
                .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "GetHandle", &[file])
                .expect("closed handle")
                .value,
            0xffff_ffff_ffff_ffff
        );
        assert_eq!(
            gdk.call(&mut image, "XCRDAPI.dll", "Release", &[file])
                .expect("release")
                .value,
            0
        );
        assert!(gdk.dstorage_files.is_empty());
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn win32_file_handle_reads_the_package_read_only() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("elvora-win32-file-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp package");
        std::fs::write(root.join("appdata0.rpf"), b"RPF").expect("package file");
        let mut gdk = gdk();
        gdk.set_game_root(root.clone());
        let mut image = Image::new(0x400, 0x4_0000);
        for (index, unit) in "G:\\appdata0.rpf"
            .encode_utf16()
            .chain(std::iter::once(0))
            .enumerate()
        {
            image
                .write(0x100 + index as u64 * 2, &unit.to_le_bytes())
                .expect("path");
        }
        let handle = gdk
            .call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "CreateFileW",
                &[
                    0x100,
                    0x8000_0000,
                    1,
                    0,
                    3,
                    FILE_FLAG_NO_BUFFERING as u64,
                    0,
                ],
            )
            .expect("create file")
            .value;
        assert_ne!(handle, 0xffff_ffff_ffff_ffff);
        image
            .write(0x1a0, &0x1122_3344_5566_7788_u64.to_le_bytes())
            .expect("sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "GetFileSize",
                &[handle, 0x1a0]
            )
            .expect("classic size")
            .value,
            3
        );
        assert_eq!(&image.0[0x1a0..0x1a4], &[0, 0, 0, 0]);
        assert_eq!(&image.0[0x1a4..0x1a8], &[0x44, 0x33, 0x22, 0x11]);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "GetFileSizeEx",
                &[handle, 0x120]
            )
            .expect("size")
            .value,
            1
        );
        assert_eq!(read_u64(&image, 0x120), 3);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "GetFileTime",
                &[handle, 0x1b0, 0x1b8, 0x1c0]
            )
            .expect("file time")
            .value,
            1
        );
        assert_ne!(read_u64(&image, 0x1c0), 0, "modified FILETIME is present");
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[handle, 0x180, 4, 0x124, 0]
            )
            .expect("read")
            .value,
            1
        );
        assert_eq!(read_u64(&image, 0x124) as u32, 3);
        assert_eq!(&image.0[0x180..0x183], b"RPF");
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "SetFilePointerEx",
                &[handle, 0, 0x128, 0]
            )
            .expect("seek")
            .value,
            1
        );
        // An unreadable non-null lpOverlapped is ignored instead of faulting or fabricating an
        // offset, even on the title's explicit-offset handle.
        image.0[0x180..0x183].fill(0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[handle, 0x180, 4, 0x124, 0xdead_beef]
            )
            .expect("ignored overlapped")
            .value,
            1
        );
        assert_eq!(&image.0[0x180..0x183], b"RPF");
        // A readable OVERLAPPED carries an explicit offset even on the title's no-buffering
        // handles; the file position must stay where the caller left it.
        image.0[0x1d0..0x1e0].fill(0);
        image.0[0x180..0x183].fill(0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[handle, 0x180, 4, 0x124, 0x1c0]
            )
            .expect("explicit offset")
            .value,
            1
        );
        assert_eq!(&image.0[0x180..0x183], b"RPF");
        image.0[0x180..0x183].fill(0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[handle, 0x180, 4, 0x124, 0]
            )
            .expect("position preserved")
            .value,
            1
        );
        assert_eq!(
            read_u64(&image, 0x124) as u32,
            0,
            "explicit read moved the pointer"
        );
        assert_eq!(
            &image.0[0x180..0x183],
            &[0, 0, 0],
            "explicit read moved EOF"
        );
        assert!(gdk.close_host_file(handle));
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[handle, 0x180, 4, 0x124, 0]
            )
            .expect("closed read")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "GetFileSize",
                &[handle, 0]
            )
            .expect("closed classic size")
            .value,
            0xffff_ffff
        );
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn no_buffering_handles_use_explicit_offsets_and_overlapped_create_is_refused() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("elvora-overlapped-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp package");
        std::fs::write(root.join("appdata0.rpf"), b"01234567").expect("package file");
        let mut gdk = gdk();
        gdk.set_game_root(root.clone());
        let mut image = Image::new(0x400, 0x4_0000);
        for (index, unit) in "G:\\appdata0.rpf"
            .encode_utf16()
            .chain(std::iter::once(0))
            .enumerate()
        {
            image
                .write(0x100 + index as u64 * 2, &unit.to_le_bytes())
                .expect("path");
        }
        let normal = gdk
            .call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "CreateFileW",
                &[0x100, 0x8000_0000, 1, 0, 3, 0x80, 0],
            )
            .expect("normal handle")
            .value;
        let explicit = gdk
            .call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "CreateFileW",
                &[
                    0x100,
                    0x8000_0000,
                    1,
                    0,
                    3,
                    FILE_FLAG_NO_BUFFERING as u64,
                    0,
                ],
            )
            .expect("explicit handle")
            .value;
        assert_ne!(normal, 0xffff_ffff_ffff_ffff);
        assert_ne!(explicit, 0xffff_ffff_ffff_ffff);
        let rejected = gdk
            .call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "CreateFileW",
                &[0x100, 0x8000_0000, 1, 0, 3, FILE_FLAG_OVERLAPPED as u64, 0],
            )
            .expect("overlapped handle")
            .value;
        assert_eq!(rejected, 0xffff_ffff_ffff_ffff);
        image.0[0x180..0x184].fill(0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[normal, 0x180, 4, 0x124, 0]
            )
            .expect("normal first read")
            .value,
            1
        );
        assert_eq!(&image.0[0x180..0x184], b"0123");
        image.0[0x1c0..0x1d0].fill(0);
        image.0[0x180..0x184].fill(0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[normal, 0x180, 4, 0x124, 0x1c0]
            )
            .expect("normal handle must ignore the offset")
            .value,
            1
        );
        assert_eq!(&image.0[0x180..0x184], b"4567");
        assert_eq!(read_u64(&image, 0x124) as u32, 4);
        image.0[0x180..0x184].fill(0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[explicit, 0x180, 4, 0x124, 0x1c0]
            )
            .expect("explicit offset zero")
            .value,
            1
        );
        assert_eq!(&image.0[0x180..0x184], b"0123");
        assert_eq!(read_u64(&image, 0x124) as u32, 4);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[explicit, 0x180, 4, 0x124, 0]
            )
            .expect("position preserved")
            .value,
            1
        );
        assert_eq!(&image.0[0x180..0x184], b"0123");
        image
            .write(0x1d0, &4_u64.to_le_bytes())
            .expect("offset four");
        image.0[0x180..0x184].fill(0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[explicit, 0x180, 4, 0x124, 0x1c0]
            )
            .expect("explicit offset four")
            .value,
            1
        );
        assert_eq!(&image.0[0x180..0x184], b"4567");
        assert_eq!(read_u64(&image, 0x124) as u32, 4);
        image
            .write(0x1d0, &(1_u64 << 32).to_le_bytes())
            .expect("offset high");
        image.0[0x180..0x184].fill(0xaa);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[explicit, 0x180, 4, 0x124, 0x1c0]
            )
            .expect("offset high")
            .value,
            1
        );
        assert_eq!(read_u64(&image, 0x124) as u32, 0);
        image
            .write(0x1d0, &8_u64.to_le_bytes())
            .expect("offset eof");
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[explicit, 0x180, 4, 0x124, 0x1c0]
            )
            .expect("offset eof")
            .value,
            1
        );
        assert_eq!(read_u64(&image, 0x124) as u32, 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "api-ms-win-core-file-l1-1-0.dll",
                "ReadFile",
                &[0xdead, 0x180, 4, 0x124, 0x1c0]
            )
            .expect("invalid handle")
            .value,
            0
        );
        assert!(gdk.close_host_file(normal));
        assert!(gdk.close_host_file(explicit));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn concurrent_gameinput_callback_registration_returns_unique_tokens() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        gdk.call(&mut image, "GameInput.dll", "GameInputCreate", &[0x100])
            .expect("create");
        let object = read_u64(&image, 0x100);
        let gdk = std::sync::Arc::new(std::sync::Mutex::new(gdk));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let gdk = std::sync::Arc::clone(&gdk);
            handles.push(std::thread::spawn(move || {
                let mut image = Image::new(0x400, 0x4_0000);
                let arguments = [object, 0, 0x40000, 1, 0, 0x1234, 0x1400_0000, 0x1D0];
                let call = gdk
                    .lock()
                    .expect("gdk")
                    .call(
                        &mut image,
                        "GameInput.dll",
                        "RegisterDeviceCallback",
                        &arguments,
                    )
                    .expect("concurrent registration");
                assert_eq!(call.value, 0);
                read_u64(&image, 0x1D0)
            }));
        }
        let tokens: HashSet<u64> = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .collect();
        assert_eq!(tokens.len(), 8);
        assert!(!tokens.contains(&0));
    }

    #[test]
    fn gameinput_create_reports_an_allocation_failure_without_a_pointer() {
        let mut gdk = Gdk::new(0x1234_5678, 0x1_0000, 0);
        let mut image = Image::new(0x400, 0x4_0000);
        let call = gdk
            .call(&mut image, "GameInput.dll", "GameInputCreate", &[0x100])
            .expect("allocation failure is an HRESULT, not a host error");
        assert_eq!(call.value, 0x8007_000e, "E_OUTOFMEMORY");
        assert_eq!(read_u64(&image, 0x100), 0, "no invalid object is returned");
    }

    #[test]
    fn gameinput_create_does_not_commit_an_object_when_the_out_pointer_is_invalid() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let error = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "GameInputCreate",
                &[0x1_0000_0000],
            )
            .expect_err("an invalid guest output pointer must fail");
        assert!(error.to_string().contains("guest address"));
        assert!(
            gdk.gameinput_object.is_none(),
            "no process-lifetime object is committed after a failed output write"
        );
        assert_eq!(gdk.gameinput_refs, 0);
    }

    #[test]
    fn gameinput_callback_registration_stops_at_the_documented_sixty_four_limit() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        gdk.call(&mut image, "GameInput.dll", "GameInputCreate", &[0x100])
            .expect("create");
        let object = read_u64(&image, 0x100);
        for _ in 0..64 {
            let call = gdk
                .call(
                    &mut image,
                    "GameInput.dll",
                    "RegisterDeviceCallback",
                    &[object, 0, 0x40000, 1, 0, 0, 0x1400_0000, 0x1D0],
                )
                .expect("register callback");
            assert_eq!(call.value, 0, "registrations 1 through 64 succeed");
            assert_ne!(read_u64(&image, 0x1D0), 0);
        }
        image
            .write(0x1D0, &0xdead_beef_u64.to_le_bytes())
            .expect("sentinel token");
        let overflow = gdk
            .call(
                &mut image,
                "GameInput.dll",
                "RegisterDeviceCallback",
                &[object, 0, 0x40000, 1, 0, 0, 0x1400_0000, 0x1D0],
            )
            .expect("65th registration");
        assert_eq!(overflow.value, 0x8007_000e, "E_OUTOFMEMORY at the limit");
        assert_eq!(read_u64(&image, 0x1D0), 0, "the failed token is cleared");
    }

    #[test]
    fn query_api_impl_returns_a_real_threading_object_and_refuses_unknown_classes() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        gdk.call(&mut image, "xgameruntime.dll", "InitializeApiImpl", &[1, 2])
            .expect("initialize");
        image.write(0x100, &XTHREADING_ID).expect("class");
        image.write(0x120, &XTHREADING_ID).expect("interface");
        let call = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "QueryApiImpl",
                &[0x100, 0x120, 0x180],
            )
            .expect("query");
        assert_eq!(call.value, 0, "S_OK");
        let object = read_u64(&image, 0x180);
        assert_ne!(object, 0, "a threading object is returned");
        let vtable = read_u64(&image, object);
        for index in [0_usize, 1, 2, 12] {
            assert_eq!(
                read_u64(&image, vtable + index as u64 * 8),
                object_token(index),
                "slot {index} is a host token"
            );
        }
        image.write(0x200, &IID_IUNKNOWN).expect("iunknown");
        let call = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "QueryInterface",
                &[object, 0x200, 0x220],
            )
            .expect("query interface");
        assert_eq!(call.value, 0);
        assert_eq!(read_u64(&image, 0x220), object);
        assert_eq!(
            gdk.call(&mut image, "xgameruntime.dll", "AddRef", &[object])
                .expect("addref")
                .value,
            3
        );
        assert_eq!(
            gdk.call(&mut image, "xgameruntime.dll", "Release", &[object])
                .expect("release")
                .value,
            2
        );
        image.write(0x300, &[0xAA; 16]).expect("unknown class");
        let call = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "QueryApiImpl",
                &[0x300, 0x120, 0x340],
            )
            .expect("unknown class query");
        assert_eq!(call.value, 0x8007_0032, "ERROR_NOT_SUPPORTED as HRESULT");
        assert_eq!(read_u64(&image, 0x340), 0, "no placeholder object");
        image.write(0x360, &[0xBB; 16]).expect("unknown iid");
        let call = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "QueryApiImpl",
                &[0x100, 0x360, 0x380],
            )
            .expect("unknown interface query");
        assert_eq!(call.value, 0x8000_4002, "E_NOINTERFACE");
        assert_eq!(read_u64(&image, 0x380), 0);
    }

    #[test]
    fn task_queues_keep_real_ports_and_refuse_callback_submission() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let object = threading_object(&mut gdk, &mut image);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueCreate",
                &[object, 1, 1, 0x100],
            )
            .expect("create");
        assert_eq!(call.value, 0);
        let queue = read_u64(&image, 0x100);
        assert_ne!(queue, 0);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueGetPort",
                &[object, queue, 1, 0x120],
            )
            .expect("port");
        assert_eq!(call.value, 0);
        assert_ne!(read_u64(&image, 0x120), 0, "a completion port handle");
        assert_eq!(
            gdk.call(
                &mut image,
                "xgameruntime",
                "XTaskQueueIsEmpty",
                &[object, queue]
            )
            .expect("empty")
            .value,
            1
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "xgameruntime",
                "XTaskQueueDispatch",
                &[object, queue, 0, 0]
            )
            .expect("dispatch")
            .value,
            0,
            "an empty queue dispatches nothing"
        );
        let null = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueIsEmpty",
                &[object, 0],
            )
            .expect("null queue");
        assert_eq!(null.value, 0, "a null handle is not an empty queue");
        assert_eq!(null.status, GdkStatus::InvalidParameter);
        let unknown = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueIsEmpty",
                &[object, 0xDEAD],
            )
            .expect("unknown queue");
        assert_eq!(unknown.value, 0);
        assert_eq!(unknown.status, GdkStatus::InvalidParameter);
        let bad_port = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueDispatch",
                &[object, queue, 2, 0],
            )
            .expect("invalid port");
        assert_eq!(bad_port.value, 0);
        assert_eq!(bad_port.status, GdkStatus::InvalidParameter);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueSubmitCallback",
                &[object, queue, 0, 0, 0],
            )
            .expect("submit");
        assert!(
            matches!(call.status, GdkStatus::NotSupported(_)),
            "callback submission must refuse, not pretend to run"
        );
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueCloseHandle",
            &[object, queue],
        )
        .expect("close");
    }

    #[test]
    fn winsock_startup_fills_the_documented_wsadata_and_cleanup_balances() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let call = gdk
            .call(&mut image, "ws2_32.dll", "WSAStartup", &[2, 0x100])
            .expect("startup");
        assert_eq!(call.value, 0);
        let mut data = [0_u8; 408];
        image.read(0x100, &mut data).expect("wsadata");
        assert_eq!(u16::from_le_bytes([data[0], data[1]]), 2);
        assert_eq!(u16::from_le_bytes([data[2], data[3]]), 0x0202);
        assert!(data[4..].starts_with(b"Elvora Winsock 2.0"));
        assert_eq!(
            gdk.call(&mut image, "ws2_32.dll", "WSACleanup", &[])
                .expect("cleanup")
                .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "ws2_32.dll", "WSACleanup", &[])
                .expect("second cleanup")
                .value,
            0xFFFF_FFFF,
            "SOCKET_ERROR"
        );
        assert_eq!(
            gdk.call(&mut image, "ws2_32.dll", "WSAGetLastError", &[])
                .expect("last error")
                .value,
            10093,
            "WSANOTINITIALISED is reported through the last error"
        );
    }

    #[test]
    fn initialize_api_impl_records_the_documented_versions_and_flags() {
        let mut gdk = gdk();
        let mut image = Image::new(0x100, 0x4_0000);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "InitializeApiImplEx2",
                &[0x6336_0000_2712, 0x65f4_0000_1edd, 2, 0],
            )
            .expect("initialize");
        assert_eq!(call.value, 0);
        assert_eq!(
            gdk.api_impl_versions(),
            Some((0x6336_0000_2712, 0x65f4_0000_1edd, 2))
        );
        assert!(gdk.initialized());
    }

    #[test]
    fn time_sensitive_state_is_per_thread() {
        let mut gdk = gdk();
        gdk.set_time_sensitive_for(7, true);
        assert!(gdk.time_sensitive_for(7));
        assert!(!gdk.time_sensitive_for(8), "another thread is unaffected");
        gdk.set_time_sensitive_for(7, false);
        assert!(!gdk.time_sensitive_for(7));
    }

    #[test]
    fn ex2_options_accept_default_configuration_and_refuse_inline_or_file() {
        let mut image = Image::new(0x400, 0x4_0000);
        let write_options =
            |image: &mut Image, pointer: u64, unknown: u32, inline: u32, config: u64| {
                image
                    .write(pointer, &unknown.to_le_bytes())
                    .expect("unknown");
                image
                    .write(pointer + 4, &inline.to_le_bytes())
                    .expect("inline");
                image
                    .write(pointer + 8, &config.to_le_bytes())
                    .expect("config");
            };
        // The default record (unknown=1, non-inline, null config) is accepted.
        let mut default = gdk();
        write_options(&mut image, 0x100, 1, 0, 0);
        let call = default
            .call(
                &mut image,
                "xgameruntime",
                "InitializeApiImplEx2",
                &[1, 2, 3, 0x100],
            )
            .expect("initialize");
        assert_eq!(call.value, 0);
        assert_eq!(
            default.api_impl_options(),
            Some(ApiImplOptions {
                unknown: 1,
                is_inline: false,
                game_config: 0,
            })
        );
        // Inline game configuration is not implemented.
        let mut inline = gdk();
        write_options(&mut image, 0x120, 1, 1, 0x200);
        let call = inline
            .call(
                &mut image,
                "xgameruntime",
                "InitializeApiImplEx2",
                &[1, 2, 3, 0x120],
            )
            .expect("initialize");
        assert_eq!(call.value, ERROR_NOT_SUPPORTED);
        assert!(inline.api_impl_versions().is_none());
        assert_eq!(inline.api_impl_options(), None);
        // A non-inline pointer to a config file is also not implemented.
        let mut file = gdk();
        write_options(&mut image, 0x140, 1, 0, 0x200);
        let call = file
            .call(
                &mut image,
                "xgameruntime",
                "InitializeApiImplEx2",
                &[1, 2, 3, 0x140],
            )
            .expect("initialize");
        assert_eq!(call.value, ERROR_NOT_SUPPORTED);
        // A record whose version is not 1 is malformed.
        let mut malformed = gdk();
        write_options(&mut image, 0x160, 2, 0, 0);
        let call = malformed
            .call(
                &mut image,
                "xgameruntime",
                "InitializeApiImplEx2",
                &[1, 2, 3, 0x160],
            )
            .expect("initialize");
        assert_eq!(call.value, E_INVALIDARG);
    }

    #[test]
    fn reinitialization_after_uninitialize_allocates_a_fresh_object() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let initialize = || [1_u64, 2, 3, 0];
        gdk.call(
            &mut image,
            "xgameruntime",
            "InitializeApiImplEx2",
            &initialize(),
        )
        .expect("first initialize");
        image.write(0x100, &XTHREADING_ID).expect("class");
        image.write(0x120, &XTHREADING_ID).expect("interface");
        gdk.call(
            &mut image,
            "xgameruntime",
            "QueryApiImpl",
            &[0x100, 0x120, 0x180],
        )
        .expect("first query");
        let first = read_u64(&image, 0x180);
        gdk.call(&mut image, "xgameruntime", "UninitializeApiImpl", &[])
            .expect("uninitialize");
        gdk.call(
            &mut image,
            "xgameruntime",
            "InitializeApiImplEx2",
            &initialize(),
        )
        .expect("second initialize");
        gdk.call(
            &mut image,
            "xgameruntime",
            "QueryApiImpl",
            &[0x100, 0x120, 0x1A0],
        )
        .expect("second query");
        let second = read_u64(&image, 0x1A0);
        assert_ne!(first, second, "the retired object is not handed out again");
        let stale = gdk
            .call(&mut image, "xgameruntime", "AddRef", &[first])
            .expect("stale addref");
        assert_eq!(stale.value, E_INVALIDARG);
        let live = gdk
            .call(&mut image, "xgameruntime", "AddRef", &[second])
            .expect("live addref");
        assert_eq!(live.value, 2);
    }

    #[test]
    fn uninitialize_clears_process_task_queue_state() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let object = threading_object(&mut gdk, &mut image);
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueCreate",
            &[object, 1, 1, 0x200],
        )
        .expect("create");
        let queue = read_u64(&image, 0x200);
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueSetCurrentProcessTaskQueue",
            &[object, queue],
        )
        .expect("set current");
        gdk.call(&mut image, "xgameruntime", "UninitializeApiImpl", &[])
            .expect("uninitialize");
        gdk.call(&mut image, "xgameruntime", "InitializeApiImpl", &[1, 2])
            .expect("reinitialize");
        image.write(0x100, &XTHREADING_ID).expect("class");
        image.write(0x120, &XTHREADING_ID).expect("interface");
        gdk.call(
            &mut image,
            "xgameruntime",
            "QueryApiImpl",
            &[0x100, 0x120, 0x180],
        )
        .expect("query");
        let second = read_u64(&image, 0x180);
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueGetCurrentProcessTaskQueue",
            &[second, 0x240],
        )
        .expect("get current");
        assert_eq!(read_u64(&image, 0x240), 0, "no stale current queue");
        assert_eq!(gdk.task_queue_modes(queue), None, "queues are retired");
    }

    #[test]
    fn high_level_initialize_and_uninitialize_drive_the_resolver_state() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let initialize = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "XGameRuntimeInitialize",
                &[],
            )
            .expect("high-level initialize");
        assert_eq!(initialize.value, 0);
        image.write(0x100, &XTHREADING_ID).expect("class");
        image.write(0x120, &XTHREADING_ID).expect("interface");
        let query = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "QueryApiImpl",
                &[0x100, 0x120, 0x180],
            )
            .expect("query after high-level initialize");
        assert_eq!(query.value, 0, "the high-level path enables the resolver");
        assert_ne!(read_u64(&image, 0x180), 0);
        let uninitialize = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "XGameRuntimeUninitialize",
                &[],
            )
            .expect("high-level uninitialize");
        assert_eq!(uninitialize.value, 0);
        let query = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "QueryApiImpl",
                &[0x100, 0x120, 0x1A0],
            )
            .expect("query after high-level uninitialize");
        assert_eq!(query.value, ERROR_NOT_SUPPORTED);
        assert_eq!(read_u64(&image, 0x1A0), 0);
        let state = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "XGameRuntimeIsInitialized",
                &[],
            )
            .expect("is initialized");
        assert_eq!(state.value, 0);
    }

    #[test]
    fn all_three_initializer_forms_record_their_arguments() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let plain = gdk
            .call(
                &mut image,
                "xgameruntime",
                "InitializeApiImpl",
                &[0x11, 0x22],
            )
            .expect("plain initialize");
        assert_eq!(plain.value, 0);
        assert_eq!(gdk.api_impl_versions(), Some((0x11, 0x22, 0)));
        let ex = gdk
            .call(
                &mut image,
                "xgameruntime",
                "InitializeApiImplEx",
                &[0x33, 0x44, 0x55],
            )
            .expect("Ex initialize");
        assert_eq!(ex.value, 0);
        assert_eq!(gdk.api_impl_versions(), Some((0x33, 0x44, 0x55)));
        assert_eq!(gdk.api_impl_options(), None);
    }

    #[test]
    fn uninitialize_invalidates_the_object_and_later_queries_are_refused() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        gdk.call(
            &mut image,
            "xgameruntime",
            "InitializeApiImplEx2",
            &[1, 2, 3, 0],
        )
        .expect("initialize");
        image.write(0x100, &XTHREADING_ID).expect("class");
        image.write(0x120, &XTHREADING_ID).expect("interface");
        let query = gdk
            .call(
                &mut image,
                "xgameruntime",
                "QueryApiImpl",
                &[0x100, 0x120, 0x180],
            )
            .expect("query");
        assert_eq!(query.value, 0);
        assert_ne!(read_u64(&image, 0x180), 0);
        let uninitialize = gdk
            .call(&mut image, "xgameruntime", "UninitializeApiImpl", &[])
            .expect("uninitialize");
        assert_eq!(uninitialize.value, 0);
        let query = gdk
            .call(
                &mut image,
                "xgameruntime",
                "QueryApiImpl",
                &[0x100, 0x120, 0x1A0],
            )
            .expect("post-uninitialize query");
        assert_eq!(query.value, ERROR_NOT_SUPPORTED);
        assert_eq!(read_u64(&image, 0x1A0), 0, "no object after uninitialize");
        assert!(gdk.api_impl_versions().is_none());
        assert_eq!(gdk.api_impl_options(), None);
    }

    #[test]
    fn task_queue_terminate_reads_the_callback_after_the_context() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let object = threading_object(&mut gdk, &mut image);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueCreate",
                &[object, 1, 1, 0x100],
            )
            .expect("create");
        assert_eq!(call.value, 0);
        let queue = read_u64(&image, 0x100);
        assert_eq!(gdk.task_queue_modes(queue), Some((1, 1)));
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueTerminate",
                &[object, queue, 0, 0, 0x1234],
            )
            .expect("terminate with callback");
        assert!(
            matches!(call.status, GdkStatus::NotSupported(_)),
            "a non-null callback at argument 4 must not be ignored"
        );
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueTerminate",
                &[object, queue, 0, 0, 0],
            )
            .expect("terminate");
        assert_eq!(call.value, 0);
        assert_eq!(gdk.task_queue_terminated(queue), Some(true));
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueTerminate",
                &[object, 0xDEAD, 0, 0, 0],
            )
            .expect("terminate unknown");
        assert!(
            matches!(call.status, GdkStatus::NotSupported(_)),
            "an unknown queue must not report success"
        );
    }

    #[test]
    fn duplicated_task_queues_share_one_queue_and_one_refcount() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let object = threading_object(&mut gdk, &mut image);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueCreate",
                &[object, 1, 1, 0x100],
            )
            .expect("create");
        assert_eq!(call.value, 0);
        let queue = read_u64(&image, 0x100);
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueGetPort",
            &[object, queue, 0, 0x120],
        )
        .expect("work port");
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueGetPort",
            &[object, queue, 1, 0x140],
        )
        .expect("completion port");
        let work_port = read_u64(&image, 0x120);
        let completion_port = read_u64(&image, 0x140);
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueDuplicateHandle",
            &[object, queue, 0x160],
        )
        .expect("duplicate");
        let duplicate = read_u64(&image, 0x160);
        assert_ne!(duplicate, queue);
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueGetPort",
            &[object, duplicate, 0, 0x180],
        )
        .expect("duplicate work port");
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueGetPort",
            &[object, duplicate, 1, 0x1A0],
        )
        .expect("duplicate completion port");
        assert_eq!(
            read_u64(&image, 0x180),
            work_port,
            "one work port per queue"
        );
        assert_eq!(
            read_u64(&image, 0x1A0),
            completion_port,
            "one completion port per queue"
        );
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueCloseHandle",
            &[object, queue],
        )
        .expect("close original");
        assert_eq!(
            gdk.task_queue_modes(duplicate),
            Some((1, 1)),
            "the duplicate keeps the queue alive"
        );
        assert_eq!(gdk.task_queue_modes(queue), None);
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueCloseHandle",
            &[object, duplicate],
        )
        .expect("close duplicate");
        assert_eq!(
            gdk.task_queue_modes(duplicate),
            None,
            "the last handle releases the queue"
        );
    }

    #[test]
    fn thread_and_task_queue_com_accessors_read_their_arguments_not_this() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        gdk.call(&mut image, "xgameruntime", "InitializeApiImpl", &[1, 2])
            .expect("initialize");
        image.write(0x100, &XTHREADING_ID).expect("class");
        image.write(0x120, &XTHREADING_ID).expect("interface");
        gdk.call(
            &mut image,
            "xgameruntime.dll",
            "QueryApiImpl",
            &[0x100, 0x120, 0x180],
        )
        .expect("query");
        let object = read_u64(&image, 0x180);
        let vtable = read_u64(&image, object);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueGetCurrentProcessTaskQueue",
                &[object, 0x200],
            )
            .expect("get process queue");
        assert_eq!(call.value, 0);
        assert_eq!(read_u64(&image, 0x200), 0, "no queue is current yet");
        assert_eq!(
            read_u64(&image, object),
            vtable,
            "argument 0 is this, not the out pointer"
        );
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueCreate",
            &[object, 1, 1, 0x220],
        )
        .expect("create");
        let queue = read_u64(&image, 0x220);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueSetCurrentProcessTaskQueue",
                &[object, queue],
            )
            .expect("set process queue");
        assert_eq!(call.value, 0);
        gdk.call(
            &mut image,
            "xgameruntime",
            "XTaskQueueGetCurrentProcessTaskQueue",
            &[object, 0x240],
        )
        .expect("get process queue");
        assert_eq!(read_u64(&image, 0x240), queue);
        assert_eq!(
            gdk.call(
                &mut image,
                "xgameruntime",
                "XTaskQueueIsEmpty",
                &[object, queue]
            )
            .expect("empty")
            .value,
            1
        );
        gdk.call(
            &mut image,
            "xgameruntime",
            "XThreadSetTimeSensitive",
            &[object, 1],
        )
        .expect("sensitive");
        assert_eq!(
            gdk.call(
                &mut image,
                "xgameruntime",
                "XThreadIsTimeSensitive",
                &[object]
            )
            .expect("is sensitive")
            .value,
            1
        );
        gdk.call(
            &mut image,
            "xgameruntime",
            "XThreadSetTimeSensitive",
            &[object, 0],
        )
        .expect("not sensitive");
        assert_eq!(
            gdk.call(
                &mut image,
                "xgameruntime",
                "XThreadIsTimeSensitive",
                &[object]
            )
            .expect("is sensitive")
            .value,
            0
        );
    }

    #[test]
    fn app_state_registrations_are_recorded_and_unregistered() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let call = gdk
            .call(
                &mut image,
                "api-ms-win-core-psm-appnotify-l1-1-0.dll",
                "RegisterAppStateChangeNotification",
                &[0x1000, 0x2000, 0x300],
            )
            .expect("register state");
        assert_eq!(call.value, 0);
        let state = read_u64(&image, 0x300);
        assert_ne!(state, 0);
        let call = gdk
            .call(
                &mut image,
                "api-ms-win-core-psm-appnotify-l1-1-1.dll",
                "RegisterAppConstrainedChangeNotification",
                &[0x1400, 0x2400, 0x320],
            )
            .expect("register constrained");
        assert_eq!(call.value, 0);
        let constrained = read_u64(&image, 0x320);
        assert_ne!(constrained, state, "registrations get distinct handles");
        assert_eq!(gdk.app_state_registration_counts(), (1, 1));
        gdk.call(
            &mut image,
            "api-ms-win-core-psm-appnotify-l1-1-0.dll",
            "UnregisterAppStateChangeNotification",
            &[state],
        )
        .expect("unregister state");
        gdk.call(
            &mut image,
            "api-ms-win-core-psm-appnotify-l1-1-1.dll",
            "UnregisterAppConstrainedChangeNotification",
            &[constrained],
        )
        .expect("unregister constrained");
        assert_eq!(gdk.app_state_registration_counts(), (0, 0));
        let again = gdk
            .call(
                &mut image,
                "api-ms-win-core-psm-appnotify-l1-1-0.dll",
                "UnregisterAppStateChangeNotification",
                &[state],
            )
            .expect("second unregister");
        assert_eq!(again.value, 87, "ERROR_INVALID_PARAMETER");
    }

    #[test]
    fn task_queue_immediate_mode_is_unsupported_not_invalid() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        let object = threading_object(&mut gdk, &mut image);
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueCreate",
                &[object, 3, 1, 0x100],
            )
            .expect("immediate");
        assert!(matches!(call.status, GdkStatus::NotSupported(_)));
        let call = gdk
            .call(
                &mut image,
                "xgameruntime",
                "XTaskQueueCreate",
                &[object, 4, 1, 0x100],
            )
            .expect("invalid mode");
        assert_eq!(call.value, 0x8007_0057);
    }

    #[test]
    fn the_title_cannot_free_the_runtime_threading_object() {
        let mut gdk = gdk();
        let mut image = Image::new(0x400, 0x4_0000);
        gdk.call(&mut image, "xgameruntime.dll", "InitializeApiImpl", &[1, 2])
            .expect("initialize");
        image.write(0x100, &XTHREADING_ID).expect("class");
        image.write(0x120, &XTHREADING_ID).expect("interface");
        gdk.call(
            &mut image,
            "xgameruntime.dll",
            "QueryApiImpl",
            &[0x100, 0x120, 0x180],
        )
        .expect("query");
        let object = read_u64(&image, 0x180);
        let call = gdk
            .call(&mut image, "xmem.dll", "XMemVirtualFree", &[object, 0, 0])
            .expect("free attempt");
        assert!(
            matches!(call.status, GdkStatus::NotSupported(_)),
            "runtime-owned memory must not be released to the guest heap"
        );
        let again = gdk
            .call(
                &mut image,
                "xgameruntime.dll",
                "QueryApiImpl",
                &[0x100, 0x120, 0x1A0],
            )
            .expect("second query");
        assert_eq!(again.value, 0);
        assert_eq!(read_u64(&image, 0x1A0), object);
    }

    #[test]
    fn crt_argv_is_a_terminated_program_name_array() {
        let mut gdk = gdk();
        gdk.set_image_path("C:\\game_scarlett_master.exe".to_owned());
        let mut image = Image::new(0x400, 0x4_0000);
        let call = gdk
            .call(
                &mut image,
                "api-ms-win-crt-runtime-l1-1-0.dll",
                "__p___argv",
                &[],
            )
            .expect("argv");
        let cell = call.value;
        assert_ne!(cell, 0);
        let array = read_u64(&image, cell);
        let program = read_u64(&image, array);
        let mut text = Vec::new();
        for offset in 0..64 {
            let mut byte = [0_u8; 1];
            image.read(program + offset, &mut byte).expect("string");
            if byte[0] == 0 {
                break;
            }
            text.push(byte[0]);
        }
        assert_eq!(text, b"C:\\game_scarlett_master.exe");
        let argc = gdk
            .call(
                &mut image,
                "api-ms-win-crt-runtime-l1-1-0.dll",
                "__p___argc",
                &[],
            )
            .expect("argc");
        let mut count = [0_u8; 4];
        image.read(argc.value, &mut count).expect("argc value");
        assert_eq!(u32::from_le_bytes(count), 1);
        let mut terminator = [0xAA_u8; 8];
        image.read(array + 8, &mut terminator).expect("terminator");
        assert_eq!(u64::from_le_bytes(terminator), 0);
    }

    #[test]
    fn ws2_32_ordinals_map_to_stable_names_and_unimplemented_exports_stay_unresolved() {
        assert_eq!(ordinal_export("ws2_32.dll", 115), Some("WSAStartup"));
        assert_eq!(ordinal_export("WS2_32", 111), Some("WSAGetLastError"));
        assert_eq!(ordinal_export("ws2_32.dll", 151), Some("__WSAFDIsSet"));
        assert_eq!(ordinal_export("ws2_32.dll", 999), None);
        assert_eq!(ordinal_export("xmem.dll", 115), None);
        assert!(resolve_export("ws2_32.dll", "WSAStartup").is_ok());
        assert!(resolve_export("ws2_32.dll", "socket").is_err());
    }

    #[test]
    fn a_dynamic_lookup_reaches_a_loaded_support_image_export() {
        use crate::exports::{ExportEntry, ExportIndex, ExportTable, ExportTarget};

        let mut gdk = gdk();
        let mut table = ExportTable {
            named: 1,
            ..ExportTable::default()
        };
        table.entries.push(ExportEntry {
            name: Some("FixtureExport".to_owned()),
            ordinal: 1,
            target: ExportTarget::Rva(0x1010),
        });
        let mut index = ExportIndex::default();
        assert!(index.insert("fixture.dll", "fixture.dll", 0x1_9000_0000, table));
        gdk.set_support_exports(Arc::new(index));

        let mut image = Image::new(0x200, 0x4_0000);
        assert!(
            gdk.can_provide("fixture.dll"),
            "the index must answer for the image"
        );
        // `LoadLibraryExW` takes a UTF-16 name; `GetProcAddress` takes an ANSI export name.
        image
            .write(0x10, &wide("fixture.dll"))
            .expect("module name");
        let loaded = gdk
            .call(&mut image, "kernel32", "LoadLibraryExW", &[0x10, 0, 0])
            .expect("LoadLibraryExW");
        assert_eq!(loaded.status, GdkStatus::Success);
        assert_ne!(loaded.value, 0, "a loaded image must get a handle");

        image.write(0x40, b"FixtureExport\0").expect("export name");
        let resolved = gdk
            .call(
                &mut image,
                "kernel32",
                "GetProcAddress",
                &[loaded.value, 0x40],
            )
            .expect("GetProcAddress");
        assert_eq!(resolved.value, 0x1_9000_1010);

        // A name the image does not export still fails instead of returning a guessed pointer.
        image.write(0x60, b"Absent\0").expect("absent name");
        let missing = gdk
            .call(
                &mut image,
                "kernel32",
                "GetProcAddress",
                &[loaded.value, 0x60],
            )
            .expect("GetProcAddress");
        assert_eq!(missing.value, 0);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_command_lists_execute_barriers_and_batched_metal_buffer_copies() {
        fn create_buffer(
            gdk: &mut Gdk,
            image: &mut Image,
            device: u64,
            heap_kind: u32,
            initial_state: u32,
        ) -> u64 {
            let mut heap = [0_u8; 20];
            heap[0..4].copy_from_slice(&heap_kind.to_le_bytes());
            heap[12..16].copy_from_slice(&1_u32.to_le_bytes());
            heap[16..20].copy_from_slice(&1_u32.to_le_bytes());
            image.write(0x200, &heap).expect("buffer heap");
            let mut desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
            desc[0..4].copy_from_slice(&1_u32.to_le_bytes());
            desc[16..24].copy_from_slice(&64_u64.to_le_bytes());
            desc[24..28].copy_from_slice(&1_u32.to_le_bytes());
            desc[28..30].copy_from_slice(&1_u16.to_le_bytes());
            desc[30..32].copy_from_slice(&1_u16.to_le_bytes());
            desc[36..40].copy_from_slice(&1_u32.to_le_bytes());
            image.write(0x220, &desc).expect("buffer descriptor");
            image
                .write(0x260, &crate::d3d12::ID3D12_RESOURCE)
                .expect("resource iid");
            image
                .write(0x280, &0xdead_beef_u64.to_le_bytes())
                .expect("resource sentinel");
            assert_eq!(
                gdk.call(
                    image,
                    "d3d12_xs.dll",
                    "D3D12CreateCommittedResource",
                    &[
                        device,
                        0x200,
                        0,
                        0x220,
                        u64::from(initial_state),
                        0,
                        0x260,
                        0x280
                    ]
                )
                .expect("committed buffer")
                .value,
                0
            );
            read_u64(image, 0x280)
        }

        fn transition(resource: u64, before: u32, after: u32) -> [u8; 32] {
            let mut bytes = [0_u8; 32];
            bytes[8..16].copy_from_slice(&resource.to_le_bytes());
            bytes[16..20].copy_from_slice(&0_u32.to_le_bytes());
            bytes[20..24].copy_from_slice(&before.to_le_bytes());
            bytes[24..28].copy_from_slice(&after.to_le_bytes());
            bytes
        }

        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 command execution test: no Metal device");
            return;
        };
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100]
            )
            .expect("device")
            .value,
            0
        );
        let device = read_u64(&image, 0x100);

        // Invalid initial states are rejected before a Metal allocation is created.
        image
            .write(0x280, &0xdead_beef_u64.to_le_bytes())
            .expect("resource sentinel");
        let mut invalid_desc = [0_u8; crate::d3d12::RESOURCE_DESC_BYTES];
        invalid_desc[0..4].copy_from_slice(&1_u32.to_le_bytes());
        invalid_desc[16..24].copy_from_slice(&64_u64.to_le_bytes());
        invalid_desc[24..28].copy_from_slice(&1_u32.to_le_bytes());
        invalid_desc[28..30].copy_from_slice(&1_u16.to_le_bytes());
        invalid_desc[30..32].copy_from_slice(&1_u16.to_le_bytes());
        invalid_desc[36..40].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x220, &invalid_desc).expect("invalid desc");
        let mut upload_heap = [0_u8; 20];
        upload_heap[0..4].copy_from_slice(&2_u32.to_le_bytes());
        upload_heap[12..16].copy_from_slice(&1_u32.to_le_bytes());
        upload_heap[16..20].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x200, &upload_heap).expect("upload heap");
        image
            .write(0x260, &crate::d3d12::ID3D12_RESOURCE)
            .expect("resource iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommittedResource",
                &[device, 0x200, 0, 0x220, 0x4000_0000, 0, 0x260, 0x280]
            )
            .expect("unknown initial state")
            .value,
            E_INVALIDARG
        );
        assert_eq!(read_u64(&image, 0x280), 0);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommittedResource",
                &[device, 0x200, 0, 0x220, 0x4, 0, 0x260, 0x280]
            )
            .expect("render-target buffer")
            .value,
            E_INVALIDARG
        );
        assert_eq!(gdk.d3d12_status().gpu_va_ranges, 0);

        let source = create_buffer(&mut gdk, &mut image, device, 2, 0);
        let readback = create_buffer(&mut gdk, &mut image, device, 3, 0);
        // READBACK storage lets the test map the Metal-written bytes after completion.
        let upload_destination = create_buffer(&mut gdk, &mut image, device, 3, 0);
        let wrong_state = create_buffer(&mut gdk, &mut image, device, 2, 1);
        assert!(source != 0 && readback != 0 && upload_destination != 0 && wrong_state != 0);
        let status = gdk.d3d12_status();
        assert_eq!(status.gpu_va_ranges, 4);
        assert_eq!(status.gpu_va_bytes, 256);

        let mut source_bytes = vec![0_u8; 64];
        source_bytes[..12].copy_from_slice(b"GPU pipeline");
        for (index, byte) in source_bytes.iter_mut().enumerate().skip(12) {
            *byte = index as u8;
        }
        image
            .write(0x2A0, &0xdead_beef_u64.to_le_bytes())
            .expect("map sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceMap",
                &[source, 0, 0, 0x2A0]
            )
            .expect("map source")
            .value,
            0
        );
        let source_mapped = read_u64(&image, 0x2A0);
        image
            .write(source_mapped, &source_bytes)
            .expect("write source");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceUnmap",
                &[source, 0, 0]
            )
            .expect("unmap source")
            .value,
            0
        );

        image
            .write(0x300, &[0_u8; crate::d3d12::QUEUE_DESC_BYTES])
            .expect("queue descriptor");
        image
            .write(0x320, &crate::d3d12::ID3D12_COMMAND_QUEUE)
            .expect("queue iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandQueue",
                &[device, 0x300, 0x320, 0x340]
            )
            .expect("queue")
            .value,
            0
        );
        let queue = read_u64(&image, 0x340);
        image
            .write(0x360, &crate::d3d12::ID3D12_COMMAND_ALLOCATOR)
            .expect("allocator iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandAllocator",
                &[device, 0, 0x360, 0x380]
            )
            .expect("allocator")
            .value,
            0
        );
        let allocator = read_u64(&image, 0x380);
        let mut list_desc = [0_u8; crate::d3d12::CONSOLE_COMMAND_LIST_DESC_BYTES];
        list_desc[0..4].copy_from_slice(&0_u32.to_le_bytes());
        list_desc[8..12].copy_from_slice(&1_u32.to_le_bytes());
        image.write(0x3A0, &list_desc).expect("list descriptor");
        image
            .write(0x3C0, &crate::d3d12::ID3D12_COMMAND_LIST_X)
            .expect("list iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CreateCommandListX",
                &[device, 0x3A0, allocator, 0, 0x3C0, 0x3E0]
            )
            .expect("command list")
            .value,
            0
        );
        let list = read_u64(&image, 0x3E0);

        // Three barriers, two copies and ClearState are recorded in order.
        image
            .write(
                0x600,
                &transition(
                    readback,
                    crate::d3d12::RESOURCE_STATE_COMMON,
                    crate::d3d12::RESOURCE_STATE_COPY_DEST,
                ),
            )
            .expect("barrier 1");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListResourceBarrier",
                &[list, 1, 0x600]
            )
            .expect("record barrier 1")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListCopyBufferRegion",
                &[list, readback, 0, source, 0, 12]
            )
            .expect("record CopyBufferRegion")
            .value,
            0
        );
        image
            .write(
                0x620,
                &transition(
                    readback,
                    crate::d3d12::RESOURCE_STATE_COPY_DEST,
                    crate::d3d12::RESOURCE_STATE_COMMON,
                ),
            )
            .expect("barrier 2");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListResourceBarrier",
                &[list, 1, 0x620]
            )
            .expect("record barrier 2")
            .value,
            0
        );
        image
            .write(
                0x640,
                &transition(
                    upload_destination,
                    crate::d3d12::RESOURCE_STATE_COMMON,
                    crate::d3d12::RESOURCE_STATE_COPY_DEST,
                ),
            )
            .expect("barrier 3");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListResourceBarrier",
                &[list, 1, 0x640]
            )
            .expect("record barrier 3")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListCopyResource",
                &[list, upload_destination, source]
            )
            .expect("record CopyResource")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListClearState",
                &[list]
            )
            .expect("ClearState")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close list")
                .value,
            0
        );
        image
            .write(0x700, &list.to_le_bytes())
            .expect("list handle array");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x700]
            )
            .expect("execute copy list")
            .value,
            0
        );
        let status = gdk.d3d12_status();
        assert_eq!(status.supported_command_calls, 6);
        assert_eq!(status.barriers_recorded, 3);
        assert_eq!(status.barriers_applied, 3);
        assert_eq!(status.copy_commands_recorded, 2);
        assert_eq!(status.copy_commands_executed, 2);
        assert_eq!(status.copy_batches_submitted, 1);
        assert_eq!(gdk.d3d12.queue(queue).expect("queue").submissions, 1);
        assert_eq!(gdk.d3d12.queue_submissions, 1);
        assert_eq!(
            gdk.d3d12.last_queue_submission.as_deref(),
            Some("MetalCopyBatch")
        );
        assert_eq!(
            gdk.d3d12.resource(readback).expect("readback").state,
            crate::d3d12::RESOURCE_STATE_COMMON
        );
        assert_eq!(
            gdk.d3d12
                .resource(upload_destination)
                .expect("upload destination")
                .state,
            crate::d3d12::RESOURCE_STATE_COPY_DEST
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while gdk
            .d3d12
            .queue(queue)
            .expect("queue")
            .native
            .pending_submissions()
            != 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            gdk.d3d12
                .queue(queue)
                .expect("queue")
                .native
                .pending_submissions(),
            0,
            "the Metal copy command buffer must complete"
        );
        image
            .write(0x720, &0xdead_beef_u64.to_le_bytes())
            .expect("map sentinel");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceMap",
                &[readback, 0, 0, 0x720]
            )
            .expect("map readback")
            .value,
            0
        );
        let readback_mapped = read_u64(&image, 0x720);
        let mut copied = [0_u8; 12];
        image
            .read(readback_mapped, &mut copied)
            .expect("read copied bytes");
        assert_eq!(&copied, b"GPU pipeline");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceUnmap",
                &[readback, 0, 0]
            )
            .expect("unmap readback")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceMap",
                &[upload_destination, 0, 0, 0x720]
            )
            .expect("map uploaded destination")
            .value,
            0
        );
        let upload_mapped = read_u64(&image, 0x720);
        let mut uploaded = [0_u8; 64];
        image
            .read(upload_mapped, &mut uploaded)
            .expect("read uploaded bytes");
        assert_eq!(&uploaded[..], &source_bytes[..]);
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ResourceUnmap",
                &[upload_destination, 0, 0]
            )
            .expect("unmap destination")
            .value,
            0
        );

        // A copy from a buffer whose tracked state is not COPY_DEST/COMMON fails before Metal.
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("reset invalid copy list")
            .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListCopyBufferRegion",
                &[list, wrong_state, 0, source, 0, 4]
            )
            .expect("record invalid copy")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close invalid copy list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x700]
            )
            .expect("execute invalid copy list")
            .value,
            E_INVALIDARG
        );
        assert!(gdk
            .d3d12_status()
            .last_queue_error
            .as_deref()
            .is_some_and(|error| error.contains("COPY_DEST or COMMON")));
        assert_eq!(gdk.d3d12.queue(queue).expect("queue").submissions, 1);
        assert_eq!(gdk.d3d12_status().copy_commands_executed, 2);
        assert_eq!(
            gdk.d3d12.resource(wrong_state).expect("wrong state").state,
            1
        );

        // Barrier-only lists update tracked state without creating Metal command buffers.
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("reset barrier list")
            .value,
            0
        );
        image
            .write(
                0x660,
                &transition(
                    source,
                    crate::d3d12::RESOURCE_STATE_COMMON,
                    crate::d3d12::RESOURCE_STATE_COPY_SOURCE,
                ),
            )
            .expect("source barrier");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListResourceBarrier",
                &[list, 1, 0x660]
            )
            .expect("record barrier-only list")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close barrier list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x700]
            )
            .expect("execute barrier-only list")
            .value,
            0
        );
        assert_eq!(
            gdk.d3d12.last_queue_submission.as_deref(),
            Some("BarriersOnly")
        );
        assert_eq!(gdk.d3d12.queue(queue).expect("queue").submissions, 1);
        assert_eq!(
            gdk.d3d12.resource(source).expect("source").state,
            crate::d3d12::RESOURCE_STATE_COPY_SOURCE
        );
        assert_eq!(gdk.d3d12_status().barriers_applied, 4);

        // A barrier whose StateBefore disagrees with a non-COMMON tracked state is rejected
        // without changing state or applying the barrier.
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("reset mismatched barrier list")
            .value,
            0
        );
        image
            .write(
                0x680,
                &transition(
                    source,
                    crate::d3d12::RESOURCE_STATE_COMMON,
                    crate::d3d12::RESOURCE_STATE_COPY_DEST,
                ),
            )
            .expect("mismatched barrier");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListResourceBarrier",
                &[list, 1, 0x680]
            )
            .expect("record mismatched barrier")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close mismatched barrier list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x700]
            )
            .expect("execute mismatched barrier list")
            .value,
            E_INVALIDARG
        );
        assert_eq!(
            gdk.d3d12.resource(source).expect("source").state,
            crate::d3d12::RESOURCE_STATE_COPY_SOURCE
        );
        assert_eq!(gdk.d3d12_status().barriers_applied, 4);

        // Split barriers keep the old state after BEGIN_ONLY and finish on END_ONLY.
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("reset split barrier list")
            .value,
            0
        );
        let mut split = transition(
            source,
            crate::d3d12::RESOURCE_STATE_COPY_SOURCE,
            crate::d3d12::RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        );
        split[4..8].copy_from_slice(&crate::d3d12::RESOURCE_BARRIER_FLAG_BEGIN_ONLY.to_le_bytes());
        image.write(0x680, &split).expect("begin-only barrier");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListResourceBarrier",
                &[list, 1, 0x680]
            )
            .expect("record begin-only barrier")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close begin-only barrier list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x700]
            )
            .expect("execute begin-only barrier")
            .value,
            0
        );
        assert_eq!(
            gdk.d3d12.resource(source).expect("source").state,
            crate::d3d12::RESOURCE_STATE_COPY_SOURCE
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListReset",
                &[list, allocator, 0]
            )
            .expect("reset end-only barrier list")
            .value,
            0
        );
        split[4..8].copy_from_slice(&crate::d3d12::RESOURCE_BARRIER_FLAG_END_ONLY.to_le_bytes());
        image.write(0x680, &split).expect("end-only barrier");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandListResourceBarrier",
                &[list, 1, 0x680]
            )
            .expect("record end-only barrier")
            .value,
            0
        );
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12CommandListClose", &[list])
                .expect("close end-only barrier list")
                .value,
            0
        );
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12CommandQueueExecuteCommandLists",
                &[queue, 1, 0x700]
            )
            .expect("execute end-only barrier")
            .value,
            0
        );
        assert_eq!(
            gdk.d3d12.resource(source).expect("source").state,
            crate::d3d12::RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
        );
        assert_eq!(gdk.d3d12_status().barriers_applied, 6);

        // Releasing buffers removes their registered GPU VA ranges.
        for resource in [readback, upload_destination, wrong_state, source] {
            assert_eq!(
                gdk.call(
                    &mut image,
                    "d3d12_xs.dll",
                    "D3D12ResourceRelease",
                    &[resource]
                )
                .expect("release resource")
                .value,
                0
            );
        }
        let status = gdk.d3d12_status();
        assert_eq!(status.gpu_va_ranges, 0);
        assert_eq!(status.gpu_va_bytes, 0);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn d3d12_frame_clock_handles_title_calls_without_unsupported_slots() {
        let Ok(metal) = MetalBackend::initialize() else {
            eprintln!("skipping D3D12 frame-clock test: this Mac has no Metal device");
            return;
        };
        // Prime the monotonic 10 MHz clock so the first frame origin is non-zero.
        let _ = crate::windows::qpc();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let mut gdk = Gdk::new(0x1234_5678, HEAP_GUEST_BASE, 0x10_0000);
        gdk.set_metal_backend(Arc::new(metal));
        let mut image = Image::new(0x800, 0x10_0000);
        let mut parameters = [0_u8; crate::d3d12::CREATE_PARAMETERS_BYTES as usize];
        parameters[0..4].copy_from_slice(&crate::d3d12::SDK_VERSION.to_le_bytes());
        image.write(0x180, &parameters).expect("parameters");
        image
            .write(0x120, &crate::d3d12::ID3D12_DEVICE11)
            .expect("device iid");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12XboxCreateDevice",
                &[0, 0x180, 0x120, 0x100]
            )
            .expect("device")
            .value,
            0
        );
        let device = read_u64(&image, 0x100);

        // The observed title call leaves a high value in the fifth argument slot. Only the
        // interval and periodicity are significant for this call; it must still return S_FALSE.
        let result = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12SetFrameIntervalX",
                &[device, 0, 33_333, 3, 0x1_0000_0000],
            )
            .expect("set interval");
        assert_eq!(result.value, 1, "SetFrameIntervalX returns S_FALSE");
        assert_eq!(gdk.d3d12_status().frame_interval_us, Some(33_333));
        assert_eq!(gdk.d3d12_status().frame_periodicity, Some(3));

        let result = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ScheduleFrameEventX",
                &[device, 0, 0, 0, 0],
            )
            .expect("schedule origin");
        assert_eq!(
            result.value, 0x1000_0000,
            "scheduling the origin starts the clock"
        );
        let result = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12ScheduleFrameEventX",
                &[device, 2, 0, 0, 0xffff_0000_0000],
            )
            .expect("schedule later event");
        assert_eq!(result.value, 1, "a later event returns S_FALSE");

        image
            .write(0x300, &u64::MAX.to_le_bytes())
            .expect("token sentinel");
        let result = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12WaitFrameEventX",
                &[device, 0, 16, 0, 0, 0x300],
            )
            .expect("wait origin");
        assert_eq!(result.value, 0);
        let token = read_u64(&image, 0x300);
        assert_ne!(token, 0);
        assert_ne!(token, u64::MAX);
        let result = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12WaitFrameEventX",
                &[device, 2, 16, 0, 0, 0],
            )
            .expect("wait later event");
        assert_eq!(result.value, 0);

        image
            .write(0x310, &1_u32.to_le_bytes())
            .expect("statistics count");
        let result = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12GetFrameStatisticsX",
                &[device, token, 0, 0x310, 0x320],
            )
            .expect("frame statistics");
        assert_eq!(result.value, 0);
        assert_eq!(
            u32::from_le_bytes(image.0[0x310..0x314].try_into().unwrap()),
            1
        );
        let origin = i64::from_le_bytes(image.0[0x330..0x338].try_into().unwrap());
        let flip = i64::from_le_bytes(image.0[0x338..0x340].try_into().unwrap());
        assert!(origin > 0, "the clock origin is recorded");
        assert_eq!(flip, origin, "no matching present yet");
        assert_eq!(
            gdk.call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12GetFrameStatisticsX",
                &[device, 0xdead_beef, 0, 0x310, 0x320]
            )
            .expect("unknown token")
            .value,
            E_FAIL
        );
        // Present a real Metal plane carrying the token issued by WaitFrameEventX, then read
        // that token's statistics again. The link is proven through the same PresentX dispatch
        // the title calls, not by marking the frame flipped directly.
        std::thread::sleep(std::time::Duration::from_millis(1));
        let report = gdk
            .d3d12_present_probe_with_token(&mut image, token)
            .expect("present issued frame token");
        assert!(report.contains(&format!("token=0x{token:x}")), "{report}");
        image
            .write(0x310, &1_u32.to_le_bytes())
            .expect("flipped statistics count");
        image
            .write(0x320, &[0_u8; 0x40])
            .expect("clear flipped statistics");
        let result = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12GetFrameStatisticsX",
                &[device, token, 0, 0x310, 0x320],
            )
            .expect("flipped frame statistics");
        assert_eq!(result.value, 0);
        let flipped_origin = i64::from_le_bytes(image.0[0x330..0x338].try_into().unwrap());
        let flipped_flip = i64::from_le_bytes(image.0[0x338..0x340].try_into().unwrap());
        assert_eq!(flipped_origin, origin);
        assert!(
            flipped_flip > flipped_origin,
            "PresentX must record a flip time later than the wait origin"
        );
        assert_eq!(gdk.d3d12_status().frames_flipped, 1);
        let result = gdk
            .call(
                &mut image,
                "d3d12_xs.dll",
                "D3D12SetFrameIntervalX",
                &[device, 0, 0, 0, 0],
            )
            .expect("stop clock");
        assert_eq!(result.value, 1);
        let status = gdk.d3d12_status();
        assert!(!status.frame_clock_active);
        assert_eq!(status.frame_clock_started, 1);
        assert_eq!(status.frame_events_scheduled, 2);
        assert_eq!(status.frame_waits, 2);
        assert_eq!(status.frame_tokens_issued, 1);
        assert_eq!(status.frame_statistics_calls, 3);
        assert_eq!(status.frames_flipped, 1);
        assert_eq!(status.unsupported_slots, Vec::<usize>::new());
        assert_eq!(
            gdk.call(&mut image, "d3d12_xs.dll", "D3D12Release", &[device])
                .expect("device release")
                .value,
            0
        );
    }
}
