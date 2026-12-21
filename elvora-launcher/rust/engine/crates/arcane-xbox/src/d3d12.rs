//! The D3D12.X device object GTA VI asks for through `d3d12_xs!D3D12XboxCreateDevice`.
//!
//! The guest sees a real COM interface: a guest-allocated vtable whose entries are host-call
//! tokens interpreted by the existing ARCADE interpreter. The object owns the genuine Metal
//! device created by Part 1; it is not a dummy pointer and it creates no second GPU manager.
//! Part 4 adds genuine `ID3D12CommandQueue` objects over Metal command queues. Part 5 adds
//! genuine `ID3D12Fence` objects over `MTLSharedEvent`, including CPU signals, queue signals and
//! waits, and completion notifications. Swap chains, command lists and shader execution remain
//! explicit refusals rather than fabricated success.

use arcane_platform::gpu::{MetalBackend, MetalFence, MetalInfo};
pub(crate) use arcane_platform::gpu::{
    MetalBuffer, MetalCommandQueue, MetalResourceStorage, MetalSubmission, MetalTexture,
    MetalTextureSpec, MetalTextureType,
};
use arcane_platform::memory_pressure::MemoryPressureEvent;
use arcane_platform::memory_pressure::MemoryPressureMonitor;
use arcane_platform::residency::{
    Kept, KeptCache, ResidencyManager, ResidencyPolicy, ResidencyStats, IDLE_TIMEOUT,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// `ID3D12Device11`, the interface GTA VI requests at the observed creation call.
pub(crate) const ID3D12_DEVICE11: [u8; 16] = [
    0x44, 0xc3, 0x05, 0x54, 0x57, 0xd4, 0x4e, 0x44, 0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39,
];
/// The base `ID3D12Device` interface, whose methods are the prefix of the device-11 table.
pub(crate) const ID3D12_DEVICE: [u8; 16] = [
    0xf1, 0x19, 0x98, 0x18, 0xb6, 0x1d, 0x57, 0x4b, 0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7,
];
/// `IID_IUnknown`.
pub(crate) const IID_IUNKNOWN: [u8; 16] = [
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

/// The observed `D3D12XBOX_CREATE_DEVICE_PARAMETERS.Version`.
pub(crate) const SDK_VERSION: u32 = 0x0002_0004;
/// The full published creation-parameter block. The title initializes the first 0x40 bytes and
/// keeps the caller's XMM state at +0x50; the call itself must be given a readable 0x50 bytes.
pub(crate) const CREATE_PARAMETERS_BYTES: u64 = 0x50;
/// `ID3D12Device11` has 160 entries through the console additions observed at 0x428.
pub(crate) const DEVICE_SLOT_COUNT: usize = 160;

/// `ID3D12Resource`, the interface returned by committed-resource creation.
pub(crate) const ID3D12_RESOURCE: [u8; 16] = [
    0xbe, 0x42, 0x64, 0x69, 0x2e, 0xa7, 0x59, 0x40, 0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad,
];

/// `ID3D12CommandQueue`, the interface returned by committed command-queue creation.
pub(crate) const ID3D12_COMMAND_QUEUE: [u8; 16] = [
    0xa6, 0x70, 0xc8, 0x0e, 0x7e, 0x5d, 0x22, 0x4c, 0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed,
];

/// `ID3D12Fence`, the base fence interface GTA VI requests after device creation.
pub(crate) const ID3D12_FENCE: [u8; 16] = [
    0xcf, 0x3d, 0x75, 0x0a, 0xd8, 0xc4, 0x91, 0x4b, 0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76,
];
/// The base `ID3D12Fence` table has eleven entries: IUnknown, four object methods, then
/// `GetCompletedValue`, `SetEventOnCompletion` and `Signal`.
pub(crate) const FENCE_SLOT_COUNT: usize = 11;
pub(crate) const FENCE_METHODS: [&str; FENCE_SLOT_COUNT] = [
    "D3D12FenceQueryInterface",
    "D3D12FenceAddRef",
    "D3D12FenceRelease",
    "D3D12FenceSetPrivateData",
    "D3D12FenceSetPrivateDataInterface",
    "D3D12FenceGetPrivateData",
    "D3D12FenceSetName",
    "D3D12FenceGetDevice",
    "D3D12FenceGetCompletedValue",
    "D3D12FenceSetEventOnCompletion",
    "D3D12FenceSignal",
];

pub(crate) fn fence_argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "D3D12FenceQueryInterface" => 3,
        "D3D12FenceAddRef" | "D3D12FenceRelease" | "D3D12FenceGetCompletedValue" => 1,
        "D3D12FenceSetPrivateData" | "D3D12FenceGetPrivateData" => 4,
        "D3D12FenceSetPrivateDataInterface" => 3,
        "D3D12FenceSetName" | "D3D12FenceSignal" => 2,
        "D3D12FenceGetDevice" => 3,
        "D3D12FenceSetEventOnCompletion" => 3,
        _ => return None,
    })
}

pub(crate) fn is_fence_method(function: &str) -> bool {
    FENCE_METHODS.contains(&function)
}

/// `D3D12_FENCE_FLAG_SHARED`: the only fence flag GTA VI has requested. A non-shared fence is
/// still backed by a local `MTLSharedEvent`; no cross-process handle is fabricated.
pub(crate) const FENCE_FLAG_SHARED: u32 = 0x1;

/// The newer Xbox console `ID3D12CommandQueue` table has 38 entries. Slots 0 to 13 keep the
/// desktop order (with the canonical COM private-data order). The console adds two methods
/// before `Signal`, so `Signal` is slot 16, `Wait` 17, the clock methods 18/19 and `GetDesc` 20.
/// The extension methods observed in the newer layout are `SuspendX` 23, `ResumeX` 24,
/// `SignalX` 25, `CopyPageMappingsBatchX` 31, `PresentX` 32 and `ExecuteCommandListsX` 35.
pub(crate) const QUEUE_SLOT_COUNT: usize = 38;
pub(crate) const QUEUE_METHODS: [&str; QUEUE_SLOT_COUNT] = {
    let mut methods = ["D3D12CommandQueueUnsupported"; QUEUE_SLOT_COUNT];
    methods[0] = "D3D12CommandQueueQueryInterface";
    methods[1] = "D3D12CommandQueueAddRef";
    methods[2] = "D3D12CommandQueueRelease";
    methods[3] = "D3D12CommandQueueGetPrivateData";
    methods[4] = "D3D12CommandQueueSetPrivateData";
    methods[5] = "D3D12CommandQueueSetPrivateDataInterface";
    methods[6] = "D3D12CommandQueueSetName";
    methods[7] = "D3D12CommandQueueGetDevice";
    methods[8] = "D3D12CommandQueueUpdateTileMappings";
    methods[9] = "D3D12CommandQueueCopyTileMappings";
    methods[10] = "D3D12CommandQueueExecuteCommandLists";
    methods[11] = "D3D12CommandQueueSetMarker";
    methods[12] = "D3D12CommandQueueBeginEvent";
    methods[13] = "D3D12CommandQueueEndEvent";
    methods[16] = "D3D12CommandQueueSignal";
    methods[17] = "D3D12CommandQueueWait";
    methods[18] = "D3D12CommandQueueGetTimestampFrequency";
    methods[19] = "D3D12CommandQueueGetClockCalibration";
    methods[20] = "D3D12CommandQueueGetDesc";
    methods[23] = "D3D12CommandQueueSuspendX";
    methods[24] = "D3D12CommandQueueResumeX";
    methods[25] = "D3D12CommandQueueSignalX";
    methods[31] = "D3D12CommandQueueCopyPageMappingsBatchX";
    methods[32] = "D3D12CommandQueuePresentX";
    methods[35] = "D3D12CommandQueueExecuteCommandListsX";
    methods
};

pub(crate) fn queue_argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "D3D12CommandQueueQueryInterface" => 3,
        "D3D12CommandQueueAddRef" | "D3D12CommandQueueRelease" | "D3D12CommandQueueResumeX" => 1,
        "D3D12CommandQueueSetPrivateData" | "D3D12CommandQueueGetPrivateData" => 4,
        "D3D12CommandQueueSetPrivateDataInterface" => 3,
        "D3D12CommandQueueSetName"
        | "D3D12CommandQueueGetDesc"
        | "D3D12CommandQueueGetTimestampFrequency"
        | "D3D12CommandQueueSuspendX" => 2,
        "D3D12CommandQueueGetDevice" => 3,
        "D3D12CommandQueueExecuteCommandLists" => 3,
        "D3D12CommandQueueUpdateTileMappings" => 9,
        "D3D12CommandQueueCopyTileMappings" => 7,
        "D3D12CommandQueueSetMarker"
        | "D3D12CommandQueueBeginEvent"
        | "D3D12CommandQueueSignal"
        | "D3D12CommandQueueWait"
        | "D3D12CommandQueueGetClockCalibration" => 3,
        "D3D12CommandQueueEndEvent" => 1,
        "D3D12CommandQueuePresentX" => 4,
        "D3D12CommandQueueSignalX" => 4,
        "D3D12CommandQueueExecuteCommandListsX" => 5,
        "D3D12CommandQueueCopyPageMappingsBatchX" | "D3D12CommandQueueUnsupported" => 8,
        _ => return None,
    })
}

pub(crate) fn is_queue_method(function: &str) -> bool {
    QUEUE_METHODS.contains(&function)
}

/// `ID3D12CommandAllocator`, the interface GTA VI requests at its first allocator call.
pub(crate) const ID3D12_COMMAND_ALLOCATOR: [u8; 16] = [
    0xe4, 0xde, 0x02, 0x61, 0x59, 0xaf, 0x09, 0x4b, 0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24,
];

/// The console command-list IID observed at the title's device-slot-73 call
/// (`c3827890-4024-474c-98cf-645b51dc4874`). This is deliberately not the desktop
/// `ID3D12GraphicsCommandList6` IID; the console layout is the one the title calls.
pub(crate) const ID3D12_COMMAND_LIST_X: [u8; 16] = [
    0x90, 0x78, 0x82, 0xc3, 0x24, 0x40, 0x4c, 0x47, 0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74,
];

/// The desktop `ID3D12GraphicsCommandList` IID. The title asks for this interface on a later
/// list creation after its console-IID lists; its inherited Close/Reset prefix matches the
/// observed console table, so the same guest object can answer both identities.
pub(crate) const ID3D12_GRAPHICS_COMMAND_LIST: [u8; 16] = [
    0x0f, 0x0d, 0x16, 0x5b, 0x1b, 0xac, 0x85, 0x41, 0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55,
];

/// The console DMA command-list IID (`30bc77b9-8379-4b25-95de-b8588c42275d`). XCL maps this
/// interface to the graphics-list object while creating a COPY-type (console type `0x10`) list,
/// so only COPY lists accept it here.
pub(crate) const ID3D12_DMA_COMMAND_LIST: [u8; 16] = [
    0xb9, 0x77, 0xbc, 0x30, 0x79, 0x83, 0x25, 0x4b, 0x95, 0xde, 0xb8, 0x58, 0x8c, 0x42, 0x27, 0x5d,
];

/// The published console DMA command-list type. Console allocators, queues and lists map it to
/// the canonical COPY type (`3`); the guest sees COPY from `GetType` and in queue descriptors.
pub(crate) const XBOX_COMMAND_LIST_TYPE_DMA: u32 = 0x10;

pub(crate) fn normalize_command_list_type(list_type: u32) -> u32 {
    if list_type == XBOX_COMMAND_LIST_TYPE_DMA {
        3
    } else {
        list_type
    }
}

/// Published `D3D12_RESOURCE_STATES` bits. The runtime tracks the guest-visible state mask so
/// barriers and copy commands can be validated; Metal performs its own dependency tracking, so
/// the tracked state is validation and diagnostics rather than a native Metal transition.
pub(crate) const RESOURCE_STATE_COMMON: u32 = 0;
pub(crate) const RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER: u32 = 0x1;
pub(crate) const RESOURCE_STATE_INDEX_BUFFER: u32 = 0x2;
pub(crate) const RESOURCE_STATE_RENDER_TARGET: u32 = 0x4;
pub(crate) const RESOURCE_STATE_UNORDERED_ACCESS: u32 = 0x8;
pub(crate) const RESOURCE_STATE_DEPTH_WRITE: u32 = 0x10;
pub(crate) const RESOURCE_STATE_DEPTH_READ: u32 = 0x20;
pub(crate) const RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
pub(crate) const RESOURCE_STATE_PIXEL_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const RESOURCE_STATE_STREAM_OUT: u32 = 0x100;
pub(crate) const RESOURCE_STATE_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const RESOURCE_STATE_COPY_DEST: u32 = 0x400;
pub(crate) const RESOURCE_STATE_COPY_SOURCE: u32 = 0x800;
pub(crate) const RESOURCE_STATE_RESOLVE_DEST: u32 = 0x1000;
pub(crate) const RESOURCE_STATE_RESOLVE_SOURCE: u32 = 0x2000;
pub(crate) const RESOURCE_STATE_VIDEO_DECODE_READ: u32 = 0x1_0000;
pub(crate) const RESOURCE_STATE_VIDEO_DECODE_WRITE: u32 = 0x2_0000;
pub(crate) const RESOURCE_STATE_VIDEO_PROCESS_READ: u32 = 0x4_0000;
pub(crate) const RESOURCE_STATE_VIDEO_PROCESS_WRITE: u32 = 0x8_0000;
pub(crate) const RESOURCE_STATE_VIDEO_ENCODE_READ: u32 = 0x20_0000;
pub(crate) const RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE: u32 = 0x40_0000;
pub(crate) const RESOURCE_STATE_VIDEO_ENCODE_WRITE: u32 = 0x80_0000;
pub(crate) const RESOURCE_STATE_SHADING_RATE_SOURCE: u32 = 0x100_0000;
/// Every non-reserved state bit defined by the published enum, including video states.
pub(crate) const RESOURCE_STATE_KNOWN_MASK: u32 = RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
    | RESOURCE_STATE_INDEX_BUFFER
    | RESOURCE_STATE_RENDER_TARGET
    | RESOURCE_STATE_UNORDERED_ACCESS
    | RESOURCE_STATE_DEPTH_WRITE
    | RESOURCE_STATE_DEPTH_READ
    | RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
    | RESOURCE_STATE_PIXEL_SHADER_RESOURCE
    | RESOURCE_STATE_STREAM_OUT
    | RESOURCE_STATE_INDIRECT_ARGUMENT
    | RESOURCE_STATE_COPY_DEST
    | RESOURCE_STATE_COPY_SOURCE
    | RESOURCE_STATE_RESOLVE_DEST
    | RESOURCE_STATE_RESOLVE_SOURCE
    | RESOURCE_STATE_VIDEO_DECODE_READ
    | RESOURCE_STATE_VIDEO_DECODE_WRITE
    | RESOURCE_STATE_VIDEO_PROCESS_READ
    | RESOURCE_STATE_VIDEO_PROCESS_WRITE
    | RESOURCE_STATE_VIDEO_ENCODE_READ
    | RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE
    | RESOURCE_STATE_VIDEO_ENCODE_WRITE
    | RESOURCE_STATE_SHADING_RATE_SOURCE;

pub(crate) fn resource_state_is_valid(state: u32) -> bool {
    state & !RESOURCE_STATE_KNOWN_MASK == 0
}

/// Buffers cannot be render targets, depth targets or resolve targets.
pub(crate) fn buffer_state_is_valid(state: u32) -> bool {
    resource_state_is_valid(state)
        && state
            & (RESOURCE_STATE_RENDER_TARGET
                | RESOURCE_STATE_DEPTH_WRITE
                | RESOURCE_STATE_DEPTH_READ
                | RESOURCE_STATE_RESOLVE_DEST
                | RESOURCE_STATE_RESOLVE_SOURCE)
            == 0
        && state & 0x00f8_0000 == 0
}

/// One `D3D12_RESOURCE_BARRIER` is 32 bytes on x64: type and flags, then a 24-byte union.
pub(crate) const RESOURCE_BARRIER_BYTES: usize = 32;
pub(crate) const RESOURCE_BARRIER_TYPE_TRANSITION: u32 = 0;
pub(crate) const RESOURCE_BARRIER_TYPE_ALIASING: u32 = 1;
pub(crate) const RESOURCE_BARRIER_TYPE_UAV: u32 = 2;
pub(crate) const RESOURCE_BARRIER_FLAG_BEGIN_ONLY: u32 = 0x1;
pub(crate) const RESOURCE_BARRIER_FLAG_END_ONLY: u32 = 0x2;
pub(crate) const XBOX_RESOURCE_BARRIER_FLAG_PREVENT_PIPELINE_FLUSH: u32 = 0x1_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResourceBarrier {
    Transition {
        resource: u64,
        subresource: u32,
        before: u32,
        after: u32,
        flags: u32,
    },
    Aliasing {
        before: u64,
        after: u64,
    },
    Uav {
        resource: u64,
    },
}

impl ResourceBarrier {
    pub(crate) fn parse(bytes: &[u8; RESOURCE_BARRIER_BYTES]) -> Result<Self, &'static str> {
        let kind = u32::from_le_bytes(bytes[0..4].try_into().expect("barrier type"));
        let raw_flags = u32::from_le_bytes(bytes[4..8].try_into().expect("barrier flags"));
        if raw_flags
            & !(RESOURCE_BARRIER_FLAG_BEGIN_ONLY
                | RESOURCE_BARRIER_FLAG_END_ONLY
                | XBOX_RESOURCE_BARRIER_FLAG_PREVENT_PIPELINE_FLUSH)
            != 0
        {
            return Err("barrier flags contain an unknown bit");
        }
        let flags = raw_flags & (RESOURCE_BARRIER_FLAG_BEGIN_ONLY | RESOURCE_BARRIER_FLAG_END_ONLY);
        match kind {
            RESOURCE_BARRIER_TYPE_TRANSITION => {
                let resource = u64::from_le_bytes(bytes[8..16].try_into().expect("resource"));
                let subresource =
                    u32::from_le_bytes(bytes[16..20].try_into().expect("subresource"));
                let before = u32::from_le_bytes(bytes[20..24].try_into().expect("state before"));
                let after = u32::from_le_bytes(bytes[24..28].try_into().expect("state after"));
                if resource == 0 {
                    return Err("transition barrier has no resource");
                }
                if !resource_state_is_valid(before) || !resource_state_is_valid(after) {
                    return Err("transition barrier names an unknown resource state");
                }
                if flags == (RESOURCE_BARRIER_FLAG_BEGIN_ONLY | RESOURCE_BARRIER_FLAG_END_ONLY) {
                    return Err("transition barrier cannot be both begin-only and end-only");
                }
                Ok(Self::Transition {
                    resource,
                    subresource,
                    before,
                    after,
                    flags,
                })
            }
            RESOURCE_BARRIER_TYPE_ALIASING => {
                if flags != 0 {
                    return Err("split barrier flags require a transition barrier");
                }
                let before = u64::from_le_bytes(bytes[8..16].try_into().expect("before"));
                let after = u64::from_le_bytes(bytes[16..24].try_into().expect("after"));
                if before == 0 && after == 0 {
                    return Err("aliasing barrier names neither resource");
                }
                Ok(Self::Aliasing { before, after })
            }
            RESOURCE_BARRIER_TYPE_UAV => {
                if flags != 0 {
                    return Err("split barrier flags require a transition barrier");
                }
                let resource = u64::from_le_bytes(bytes[8..16].try_into().expect("resource"));
                Ok(Self::Uav { resource })
            }
            _ => Err("barrier type is not a published D3D12 resource barrier type"),
        }
    }
}

/// One validated command-list operation that can execute on the Metal queue. Commands that
/// need an unmodeled pipeline or descriptor binding stay in the unsupported diagnostic list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandOp {
    Barrier(ResourceBarrier),
    CopyBufferRegion {
        destination: u64,
        destination_offset: u64,
        source: u64,
        source_offset: u64,
        bytes: u64,
    },
    CopyResource {
        destination: u64,
        source: u64,
    },
}

#[derive(Clone, Copy, Debug)]
struct GpuRange {
    end: u64,
    storage: u64,
    bytes: u64,
}

/// The canonical `ID3D12CommandAllocator` table. The inherited object methods use the
/// DirectX-Headers order: `GetPrivateData`, `SetPrivateData`, `SetPrivateDataInterface`,
/// `SetName`, then `GetDevice` and `Reset`.
pub(crate) const ALLOCATOR_SLOT_COUNT: usize = 9;
pub(crate) const ALLOCATOR_METHODS: [&str; ALLOCATOR_SLOT_COUNT] = [
    "D3D12CommandAllocatorQueryInterface",
    "D3D12CommandAllocatorAddRef",
    "D3D12CommandAllocatorRelease",
    "D3D12CommandAllocatorGetPrivateData",
    "D3D12CommandAllocatorSetPrivateData",
    "D3D12CommandAllocatorSetPrivateDataInterface",
    "D3D12CommandAllocatorSetName",
    "D3D12CommandAllocatorGetDevice",
    "D3D12CommandAllocatorReset",
];

pub(crate) fn allocator_argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "D3D12CommandAllocatorQueryInterface" => 3,
        "D3D12CommandAllocatorAddRef"
        | "D3D12CommandAllocatorRelease"
        | "D3D12CommandAllocatorReset" => 1,
        "D3D12CommandAllocatorGetPrivateData" | "D3D12CommandAllocatorSetPrivateData" => 4,
        "D3D12CommandAllocatorSetPrivateDataInterface" => 3,
        "D3D12CommandAllocatorSetName" => 2,
        "D3D12CommandAllocatorGetDevice" => 3,
        _ => return None,
    })
}

pub(crate) fn is_allocator_method(function: &str) -> bool {
    ALLOCATOR_METHODS.contains(&function)
}

/// The console command-list table observed in the title. It has at least the two ignored calls
/// at 131 and 132, so the guest vtable must have 133 entries. Only methods whose meaning is
/// evidenced are named; every other slot is an explicit unsupported result.
pub(crate) const COMMAND_LIST_SLOT_COUNT: usize = 133;
pub(crate) const COMMAND_LIST_METHODS: [&str; COMMAND_LIST_SLOT_COUNT] = {
    let mut methods = ["D3D12CommandListUnsupported"; COMMAND_LIST_SLOT_COUNT];
    methods[0] = "D3D12CommandListQueryInterface";
    methods[1] = "D3D12CommandListAddRef";
    methods[2] = "D3D12CommandListRelease";
    methods[3] = "D3D12CommandListGetPrivateData";
    methods[4] = "D3D12CommandListSetPrivateData";
    methods[5] = "D3D12CommandListSetPrivateDataInterface";
    methods[6] = "D3D12CommandListSetName";
    methods[7] = "D3D12CommandListGetDevice";
    methods[8] = "D3D12CommandListGetType";
    methods[9] = "D3D12CommandListClose";
    methods[10] = "D3D12CommandListReset";
    // The console command list matches the desktop `ID3D12GraphicsCommandList` order through
    // slot 26. Slots 27-30 are console-only insertions, so later desktop slots shift by four.
    methods[11] = "D3D12CommandListClearState";
    methods[15] = "D3D12CommandListCopyBufferRegion";
    methods[17] = "D3D12CommandListCopyResource";
    methods[26] = "D3D12CommandListResourceBarrier";
    methods[131] = "D3D12CommandListSlot131";
    methods[132] = "D3D12CommandListSlot132";
    methods
};

pub(crate) fn command_list_argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "D3D12CommandListQueryInterface" => 3,
        "D3D12CommandListAddRef"
        | "D3D12CommandListRelease"
        | "D3D12CommandListGetType"
        | "D3D12CommandListClose"
        | "D3D12CommandListClearState" => 1,
        "D3D12CommandListCopyResource" | "D3D12CommandListResourceBarrier" => 3,
        "D3D12CommandListCopyBufferRegion" => 6,
        "D3D12CommandListGetPrivateData" | "D3D12CommandListSetPrivateData" => 4,
        "D3D12CommandListSetPrivateDataInterface" => 3,
        "D3D12CommandListSetName" => 2,
        "D3D12CommandListGetDevice" => 3,
        "D3D12CommandListReset" => 3,
        // The two observed console extensions receive five integer/stack positions. Retaining all
        // eight Win64 positions makes the refusal diagnostic and prevents a later signature from
        // shifting arguments; no output is written.
        "D3D12CommandListSlot131" | "D3D12CommandListSlot132" => 8,
        "D3D12CommandListUnsupported" => 8,
        _ => return None,
    })
}

pub(crate) fn is_command_list_method(function: &str) -> bool {
    COMMAND_LIST_METHODS.contains(&function)
}

pub(crate) const QUEUE_DESC_BYTES: usize = 16;

/// The only queue flag with guest-visible meaning here. Metal does not expose a GPU-timeout
/// policy, so the flag is retained as validated metadata rather than translated to native state.
pub(crate) const COMMAND_QUEUE_FLAG_DISABLE_GPU_TIMEOUT: u32 = 0x1;

/// The published `D3D12_COMMAND_QUEUE_DESC`. Queue priority and flags are metadata: Metal has a
/// single command-queue object and does not expose the D3D12 priority classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QueueDesc {
    pub list_type: u32,
    pub priority: i32,
    pub flags: u32,
    pub node_mask: u32,
}

impl QueueDesc {
    pub(crate) fn parse(bytes: &[u8; QUEUE_DESC_BYTES]) -> Self {
        Self {
            list_type: u32::from_le_bytes(bytes[0..4].try_into().expect("queue type")),
            priority: i32::from_le_bytes(bytes[4..8].try_into().expect("queue priority")),
            flags: u32::from_le_bytes(bytes[8..12].try_into().expect("queue flags")),
            node_mask: u32::from_le_bytes(bytes[12..16].try_into().expect("queue node mask")),
        }
    }

    pub(crate) fn to_bytes(self) -> [u8; QUEUE_DESC_BYTES] {
        let mut bytes = [0_u8; QUEUE_DESC_BYTES];
        bytes[0..4].copy_from_slice(&self.list_type.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.priority.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.flags.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.node_mask.to_le_bytes());
        bytes
    }

    pub(crate) fn type_name(self) -> &'static str {
        match self.list_type {
            0 => "DIRECT",
            1 => "BUNDLE",
            2 => "COMPUTE",
            3 => "COPY",
            _ => "UNKNOWN",
        }
    }

    pub(crate) fn validate(self) -> Result<(), &'static str> {
        if !matches!(self.list_type, 0 | 2 | 3) {
            return Err("D3D12_COMMAND_LIST_TYPE must be DIRECT, COMPUTE or COPY (BUNDLE is not a queue type)");
        }
        if !matches!(self.priority, 0 | 100 | 10_000) {
            return Err("queue priority must be NORMAL, HIGH or GLOBAL_REALTIME");
        }
        if self.flags & !COMMAND_QUEUE_FLAG_DISABLE_GPU_TIMEOUT != 0 {
            return Err("queue flags contain an unsupported bit");
        }
        if self.node_mask > 1 {
            return Err("queue node mask must address node 0 or 1");
        }
        Ok(())
    }

    /// The console's slot-48 descriptor is 32 bytes: the desktop fields followed by four
    /// console words. The documented console mapping keeps the DISABLE_GPU_TIMEOUT bit, maps
    /// type `0x10` to COPY, normalizes an unknown priority and uses the first node. The extra
    /// words are retained by the caller for diagnostics, not given invented meanings.
    pub(crate) fn parse_console(bytes: &[u8; 32]) -> Self {
        let mut base = [0_u8; QUEUE_DESC_BYTES];
        base.copy_from_slice(&bytes[..QUEUE_DESC_BYTES]);
        let mut desc = Self::parse(&base);
        desc.list_type = normalize_command_list_type(desc.list_type);
        // Console descriptors use the same bit 0 for the timeout policy as the canonical
        // D3D12 value. Drop every other bit without inventing native state.
        let timeout = desc.flags & COMMAND_QUEUE_FLAG_DISABLE_GPU_TIMEOUT != 0;
        desc.flags = if timeout {
            COMMAND_QUEUE_FLAG_DISABLE_GPU_TIMEOUT
        } else {
            0
        };
        if !matches!(desc.priority, 0 | 100 | 10_000) {
            desc.priority = 0;
        }
        desc.node_mask = 0;
        desc
    }
}

/// The resource object table. The desktop `ID3D12Resource` table has fifteen entries through
/// `GetHeapProperties`; the console object keeps the same prefix.
pub(crate) const RESOURCE_SLOT_COUNT: usize = 15;
pub(crate) const RESOURCE_METHODS: [&str; RESOURCE_SLOT_COUNT] = [
    "D3D12ResourceQueryInterface",
    "D3D12ResourceAddRef",
    "D3D12ResourceRelease",
    "D3D12ResourceUnsupported",
    "D3D12ResourceUnsupported",
    "D3D12ResourceUnsupported",
    "D3D12ResourceSetName",
    "D3D12ResourceGetDevice",
    "D3D12ResourceMap",
    "D3D12ResourceUnmap",
    "D3D12ResourceGetDesc",
    "D3D12ResourceGetGPUVirtualAddress",
    "D3D12ResourceWriteToSubresource",
    "D3D12ResourceReadFromSubresource",
    "D3D12ResourceGetHeapProperties",
];

pub(crate) fn resource_argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "D3D12ResourceQueryInterface" => 3,
        "D3D12ResourceAddRef" | "D3D12ResourceRelease" | "D3D12ResourceGetGPUVirtualAddress" => 1,
        "D3D12ResourceGetDevice" => 3,
        "D3D12ResourceSetName" | "D3D12ResourceGetDesc" => 2,
        "D3D12ResourceMap" => 4,
        "D3D12ResourceUnmap" => 3,
        "D3D12ResourceWriteToSubresource" | "D3D12ResourceReadFromSubresource" => 6,
        "D3D12ResourceGetHeapProperties" => 3,
        "D3D12ResourceUnsupported" => 8,
        _ => return None,
    })
}

pub(crate) fn is_resource_method(function: &str) -> bool {
    RESOURCE_METHODS.contains(&function)
}

pub(crate) const RESOURCE_DESC_BYTES: usize = 56;
pub(crate) const HEAP_PROPERTIES_BYTES: usize = 20;

/// The fields of the published 56-byte `D3D12_RESOURCE_DESC`. Fields are read only after the
/// caller's full descriptor has been validated as readable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mip_levels: u16,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub layout: u32,
    pub flags: u32,
}

impl ResourceDesc {
    pub(crate) fn parse(bytes: &[u8; RESOURCE_DESC_BYTES]) -> Self {
        Self {
            dimension: u32::from_le_bytes(bytes[0..4].try_into().expect("dimension")),
            alignment: u64::from_le_bytes(bytes[8..16].try_into().expect("alignment")),
            width: u64::from_le_bytes(bytes[16..24].try_into().expect("width")),
            height: u32::from_le_bytes(bytes[24..28].try_into().expect("height")),
            depth_or_array: u16::from_le_bytes(bytes[28..30].try_into().expect("depth")),
            mip_levels: u16::from_le_bytes(bytes[30..32].try_into().expect("mips")),
            format: u32::from_le_bytes(bytes[32..36].try_into().expect("format")),
            sample_count: u32::from_le_bytes(bytes[36..40].try_into().expect("samples")),
            sample_quality: u32::from_le_bytes(bytes[40..44].try_into().expect("quality")),
            layout: u32::from_le_bytes(bytes[44..48].try_into().expect("layout")),
            flags: u32::from_le_bytes(bytes[48..52].try_into().expect("flags")),
        }
    }

    pub(crate) fn is_buffer(self) -> bool {
        self.dimension == 1
    }

    pub(crate) fn to_bytes(self) -> [u8; RESOURCE_DESC_BYTES] {
        let mut bytes = [0_u8; RESOURCE_DESC_BYTES];
        bytes[0..4].copy_from_slice(&self.dimension.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.alignment.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.width.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.height.to_le_bytes());
        bytes[28..30].copy_from_slice(&self.depth_or_array.to_le_bytes());
        bytes[30..32].copy_from_slice(&self.mip_levels.to_le_bytes());
        bytes[32..36].copy_from_slice(&self.format.to_le_bytes());
        bytes[36..40].copy_from_slice(&self.sample_count.to_le_bytes());
        bytes[40..44].copy_from_slice(&self.sample_quality.to_le_bytes());
        bytes[44..48].copy_from_slice(&self.layout.to_le_bytes());
        bytes[48..52].copy_from_slice(&self.flags.to_le_bytes());
        bytes
    }

    /// Validate usage flags against the format and resource kind. Render-target, depth-stencil
    /// and unordered-access flags each require a compatible format; buffers cannot be targets.
    pub(crate) fn validate_usage(self) -> Result<(), &'static str> {
        if self.is_buffer() {
            if self.flags & (RESOURCE_FLAG_ALLOW_RENDER_TARGET | RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
                != 0
            {
                return Err("buffers cannot be created as render targets or depth targets");
            }
            return Ok(());
        }
        if self.flags & RESOURCE_FLAG_ALLOW_RENDER_TARGET != 0
            && self.flags & RESOURCE_FLAG_ALLOW_DEPTH_STENCIL != 0
        {
            return Err("a resource cannot be both a render target and a depth-stencil target");
        }
        if self.flags & RESOURCE_FLAG_ALLOW_RENDER_TARGET != 0
            && !render_target_format_supported(self.format)
        {
            return Err("format is not a supported render-target format");
        }
        if self.flags & RESOURCE_FLAG_ALLOW_DEPTH_STENCIL != 0
            && !depth_stencil_format_supported(self.format)
        {
            return Err("format is not a supported depth-stencil format");
        }
        if self.flags & RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS != 0
            && depth_stencil_format_supported(self.format)
        {
            return Err("depth-stencil formats cannot be unordered-access resources");
        }
        Ok(())
    }

    /// A plane presented by `PresentX` must be a single-sample, single-mip, single-slice 2D
    /// render target whose format the presentation pass can sample.
    pub(crate) fn validate_present_target(self) -> Result<(), &'static str> {
        if self.is_buffer() || self.dimension != 3 {
            return Err("PresentX resource must be a 2D texture");
        }
        if self.depth_or_array != 1 {
            return Err("PresentX resource must have exactly one array slice");
        }
        if self.mip_levels != 1 {
            return Err("PresentX resource must have exactly one mip level");
        }
        if self.sample_count != 1 {
            return Err("PresentX resource must not be multisampled");
        }
        if self.flags & RESOURCE_FLAG_ALLOW_RENDER_TARGET == 0 {
            return Err("PresentX resource was not created with ALLOW_RENDER_TARGET");
        }
        if !present_format_supported(self.format) {
            return Err("PresentX resource format is not a supported display format");
        }
        Ok(())
    }

    /// Approximate native footprint for diagnostics and bounded-accounting. The actual Metal
    /// buffer length is read back from Metal; this estimate covers textures, which have no
    /// public `length` accessor.
    pub(crate) fn estimated_bytes(self) -> u64 {
        if self.is_buffer() {
            return self.width;
        }
        let Some((block_bytes, block_width, block_height)) = format_blocks(self.format) else {
            return 0;
        };
        let mut bytes = 0_u64;
        let mut width = self.width.max(1);
        let mut height = u64::from(self.height.max(1));
        let slices = u64::from(self.depth_or_array.max(1));
        let samples = u64::from(self.sample_count.max(1));
        for _ in 0..self.mip_levels.max(1) {
            let blocks_x = width.div_ceil(block_width);
            let blocks_y = height.div_ceil(block_height);
            bytes = bytes.saturating_add(
                blocks_x
                    .saturating_mul(blocks_y)
                    .saturating_mul(block_bytes)
                    .saturating_mul(slices)
                    .saturating_mul(samples),
            );
            width = (width / 2).max(1);
            height = (height / 2).max(1);
        }
        bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct HeapProperties {
    pub kind: u32,
    pub cpu_pages: u32,
    pub pool: u32,
    pub creation_nodes: u32,
    pub visible_nodes: u32,
}

impl HeapProperties {
    pub(crate) fn parse(bytes: &[u8; HEAP_PROPERTIES_BYTES]) -> Self {
        Self {
            kind: u32::from_le_bytes(bytes[0..4].try_into().expect("heap type")),
            cpu_pages: u32::from_le_bytes(bytes[4..8].try_into().expect("cpu pages")),
            pool: u32::from_le_bytes(bytes[8..12].try_into().expect("pool")),
            creation_nodes: u32::from_le_bytes(bytes[12..16].try_into().expect("creation")),
            visible_nodes: u32::from_le_bytes(bytes[16..20].try_into().expect("visible")),
        }
    }

    pub(crate) fn to_bytes(self) -> [u8; HEAP_PROPERTIES_BYTES] {
        let mut bytes = [0_u8; HEAP_PROPERTIES_BYTES];
        for (offset, value) in [
            self.kind,
            self.cpu_pages,
            self.pool,
            self.creation_nodes,
            self.visible_nodes,
        ]
        .into_iter()
        .enumerate()
        {
            bytes[offset * 4..offset * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ResourceKind {
    Buffer,
    Texture,
}

pub(crate) enum NativeResource {
    Buffer(MetalBuffer),
    Texture(MetalTexture),
}

/// One guest-visible resource and its native allocation. The resource object storage and the
/// map entry are removed together on the final `Release`; a later create may reuse the guest
/// block, which is why a stale guest call is rejected by the resource membership check, not by
/// trusting the vtable bytes alone.
pub(crate) struct ResourceRecord {
    pub refs: u32,
    pub kind: ResourceKind,
    pub key: ResourceCacheKey,
    pub desc: ResourceDesc,
    pub heap: HeapProperties,
    pub mapped: Option<u64>,
    pub native: NativeResource,
    pub bytes: u64,
    /// Guest-visible `D3D12_RESOURCE_STATES` mask tracked through resource barriers.
    pub state: u32,
}

/// Exact identity of a released native allocation that may be reused. Two committed resources
/// with the same descriptor, heap properties and Metal storage mode need the same native object,
/// and D3D12 leaves a newly created resource's contents undefined, so reuse is safe once no
/// queue work can still name the old resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ResourceCacheKey {
    kind: ResourceKind,
    desc: ResourceDesc,
    heap: HeapProperties,
    storage: MetalResourceStorage,
}

impl ResourceCacheKey {
    pub(crate) fn new(
        desc: ResourceDesc,
        heap: HeapProperties,
        storage: MetalResourceStorage,
    ) -> Self {
        Self {
            kind: if desc.is_buffer() {
                ResourceKind::Buffer
            } else {
                ResourceKind::Texture
            },
            desc,
            heap,
            storage,
        }
    }
}

/// One guest-visible command queue. It owns one real `MTLCommandQueue` and one device
/// reference; a final `Release` destroys both. A submission status is recorded only after Metal
/// has returned from `wait_until_completed`.
pub(crate) struct QueueRecord {
    pub refs: u32,
    pub desc: QueueDesc,
    /// Shared so a pending Metal completion handler can keep the native queue alive without
    /// holding the GDK lock. Queue order remains the single `MTLCommandQueue`'s order.
    pub native: Arc<MetalCommandQueue>,
    pub submissions: u64,
    /// Most recent native submission. Synchronous probe work stores it after completion;
    /// asynchronous queue `Signal`/`Wait` stores the just-committed handle.
    pub last_submission: Option<MetalSubmission>,
    /// Set by the console `SuspendX`/`ResumeX` pair. New queue submissions are refused with
    /// `E_FAIL` while set; native fence work already committed continues in Metal queue order.
    pub suspended: bool,
    /// Frame token and flags from the most recent `ExecuteCommandListsX` attempt. The runtime
    /// has no swap-chain association, so these are recorded as submission metadata only.
    pub last_frame_token: Option<u64>,
    pub last_submit_flags: Option<u64>,
}

/// One guest-visible `ID3D12Fence` and its real shared event. The Arc is also retained by every
/// pending queue signal or event waiter, so releasing the guest reference cannot free a native
/// event that Metal will still signal.
pub(crate) struct FenceRecord {
    pub refs: u32,
    pub flags: u32,
    pub native: Arc<MetalFence>,
}

/// One guest-visible `ID3D12CommandAllocator`. The guest object is backed by a bounded guest
/// heap block; no GPU allocation happens until a command list records a supported command.
pub(crate) struct AllocatorRecord {
    /// Guest COM references. `Release` only decrements this count, so an invalid over-release
    /// cannot consume a reference held by a command list.
    pub external_refs: u32,
    /// References held by every associated command list, open or closed. The allocator object is
    /// destroyed only when both this and `external_refs` reach zero.
    pub list_refs: u32,
    pub list_type: u32,
    /// Command lists that are currently open and hold this allocator. D3D12 requires this to be
    /// zero before `Reset`.
    pub open_lists: u32,
    /// Incremented by `Reset`. A list records the generation it was recorded against; submission
    /// rejects a closed list whose allocator has since been reset (D3D12 debug error 541).
    pub generation: u64,
}

/// One recorded guest command-list call. The observed list does not yet expose a supported
/// rendering command, so these are bounded diagnostics until a real command can be lowered to
/// Metal. No record is treated as GPU execution.
pub(crate) struct RecordedCommand {
    pub method: String,
    pub arguments: Vec<u64>,
}

/// One guest-visible console command list. Its allocator association is a live guest handle and
/// a reference on the allocator record; the list never owns a second Metal device or queue.
pub(crate) struct CommandListRecord {
    pub refs: u32,
    pub allocator: u64,
    pub list_type: u32,
    /// Allocator generation at the list's creation or most recent `Reset`.
    pub allocator_generation: u64,
    pub closed: bool,
    /// Unsupported calls retained as bounded diagnostics. Any entry makes submission refuse.
    pub commands: Vec<RecordedCommand>,
    /// Validated operations that execute in order when the list is submitted.
    pub operations: Vec<CommandOp>,
    pub dropped_commands: u64,
}

/// The observed console command-list descriptor is sixteen bytes. The call site proves type at
/// `+0` and node mask at `+8`; the other two words are retained by the caller but not given a
/// guessed meaning.
pub(crate) const CONSOLE_COMMAND_LIST_DESC_BYTES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConsoleCommandListDesc {
    pub list_type: u32,
    pub node_mask: u32,
}

impl ConsoleCommandListDesc {
    pub(crate) fn parse(bytes: &[u8; CONSOLE_COMMAND_LIST_DESC_BYTES]) -> Self {
        let raw_type = u32::from_le_bytes(bytes[0..4].try_into().expect("list type"));
        Self {
            list_type: normalize_command_list_type(raw_type),
            node_mask: u32::from_le_bytes(bytes[8..12].try_into().expect("node mask")),
        }
    }

    pub(crate) fn validate(self) -> Result<(), &'static str> {
        if !matches!(self.list_type, 0..=6) {
            return Err("command-list type is not a published D3D12 type");
        }
        if self.node_mask > 1 {
            return Err("command-list node mask must address node 0 or 1");
        }
        Ok(())
    }

    pub(crate) fn is_video(self) -> bool {
        matches!(self.list_type, 4..=6)
    }

    pub(crate) fn is_copy(self) -> bool {
        self.list_type == 3
    }

    pub(crate) fn type_name(self) -> &'static str {
        match self.list_type {
            0 => "DIRECT",
            1 => "BUNDLE",
            2 => "COMPUTE",
            3 => "COPY",
            4 => "VIDEO_DECODE",
            5 => "VIDEO_PROCESS",
            6 => "VIDEO_ENCODE",
            _ => "UNKNOWN",
        }
    }
}

impl ResourceRecord {
    pub(crate) fn buffer(&self) -> Option<&MetalBuffer> {
        match &self.native {
            NativeResource::Buffer(buffer) => Some(buffer),
            NativeResource::Texture(_) => None,
        }
    }
}

pub(crate) fn format_blocks(format: u32) -> Option<(u64, u64, u64)> {
    Some(match format {
        // One texel per block.
        2..=4 => (16, 1, 1),
        10 | 11 | 16 | 17 => (8, 1, 1),
        24 | 25 | 28 | 29 | 30 | 31 | 41 | 42 | 43 | 87 | 91 => (4, 1, 1),
        49 | 50 | 54 | 55 | 56 => (2, 1, 1),
        61 | 62 => (1, 1, 1),
        // Depth formats.
        40 | 45 => (4, 1, 1),
        // BC formats are four-by-four blocks.
        71 | 72 | 74 | 75 | 77 | 78 | 80 | 81 | 83 | 84 => (8, 4, 4),
        95 | 96 | 98 | 99 => (16, 4, 4),
        _ => return None,
    })
}

/// Published `D3D12_RESOURCE_FLAGS` values accepted by the runtime. Xbox display resources are
/// committed render targets with `ALLOW_RENDER_TARGET` (1).
pub(crate) const RESOURCE_FLAG_ALLOW_RENDER_TARGET: u32 = 0x1;
pub(crate) const RESOURCE_FLAG_ALLOW_DEPTH_STENCIL: u32 = 0x2;
pub(crate) const RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS: u32 = 0x4;
pub(crate) const RESOURCE_FLAGS_KNOWN_MASK: u32 = 0x7;

/// Colour formats that Metal can use as a render-target attachment and that the presentation
/// shader can sample.
pub(crate) fn render_target_format_supported(format: u32) -> bool {
    matches!(format, 2 | 10 | 11 | 24 | 28 | 29 | 87 | 91)
}

pub(crate) fn depth_stencil_format_supported(format: u32) -> bool {
    matches!(format, 40 | 45 | 55)
}

/// Formats accepted on a `PresentX` plane: linear 8-bit RGBA/BGRA, 10-bit RGB and 16-bit float
/// RGBA. sRGB formats are excluded until the pass has matching sRGB encode/decode, so a source
/// sampled as linear is never written to a linear target with changed gamma.
pub(crate) fn present_format_supported(format: u32) -> bool {
    matches!(format, 10 | 24 | 28 | 87)
}

/// Stable human-readable name for trace lines and status output.
pub fn format_name(format: u32) -> &'static str {
    match format {
        2 => "RGBA32Float",
        10 => "RGBA16Float",
        11 => "RGBA16Unorm",
        24 => "RGB10A2Unorm",
        28 => "RGBA8Unorm",
        29 => "RGBA8Unorm_sRGB",
        40 => "Depth32Float",
        45 => "Depth32Float_Stencil8",
        55 => "Depth16Unorm",
        87 => "BGRA8Unorm",
        91 => "BGRA8Unorm_sRGB",
        _ => "Unknown",
    }
}

pub(crate) fn format_pixel_format(format: u32) -> Option<metal::MTLPixelFormat> {
    use metal::MTLPixelFormat as M;
    Some(match format {
        2 => M::RGBA32Float,
        3 => M::RGBA32Uint,
        4 => M::RGBA32Sint,
        10 => M::RGBA16Float,
        11 => M::RGBA16Unorm,
        16 => M::RG32Float,
        17 => M::RG32Uint,
        24 => M::RGB10A2Unorm,
        26 => M::RG11B10Float,
        28 => M::RGBA8Unorm,
        29 => M::RGBA8Unorm_sRGB,
        30 => M::RGBA8Uint,
        34 => M::RG16Float,
        35 => M::RG16Unorm,
        41 => M::R32Float,
        42 => M::R32Uint,
        43 => M::R32Sint,
        49 => M::RG8Unorm,
        54 => M::R16Float,
        55 => M::Depth16Unorm,
        56 => M::R16Unorm,
        61 => M::R8Unorm,
        40 => M::Depth32Float,
        45 => M::Depth32Float_Stencil8,
        87 => M::BGRA8Unorm,
        91 => M::BGRA8Unorm_sRGB,
        71 => M::BC1_RGBA,
        72 => M::BC1_RGBA_sRGB,
        74 => M::BC2_RGBA,
        75 => M::BC2_RGBA_sRGB,
        77 => M::BC3_RGBA,
        78 => M::BC3_RGBA_sRGB,
        80 => M::BC4_RUnorm,
        81 => M::BC4_RSnorm,
        83 => M::BC5_RGUnorm,
        84 => M::BC5_RGSnorm,
        95 => M::BC6H_RGBFloat,
        96 => M::BC6H_RGBUfloat,
        98 => M::BC7_RGBAUnorm,
        99 => M::BC7_RGBAUnorm_sRGB,
        _ => return None,
    })
}

/// The guest object's method table. Only the methods this milestone actually implements have
/// names; every other slot routes to `D3D12DeviceUnsupported`, which returns E_NOTIMPL and never
/// writes a fake queue, resource or swap chain.
pub(crate) const DEVICE_METHODS: [&str; DEVICE_SLOT_COUNT] = {
    let mut methods = ["D3D12DeviceUnsupported"; DEVICE_SLOT_COUNT];
    methods[0] = "D3D12QueryInterface";
    methods[1] = "D3D12AddRef";
    methods[2] = "D3D12Release";
    methods[7] = "D3D12GetNodeCount";
    methods[8] = "D3D12CreateCommandQueue";
    methods[9] = "D3D12CreateCommandAllocator";
    methods[13] = "D3D12CheckFeatureSupport";
    methods[26] = "D3D12GetCustomHeapProperties";
    methods[27] = "D3D12CreateCommittedResource";
    methods[36] = "D3D12CreateFence";
    methods[37] = "D3D12GetDeviceRemovedReason";
    methods[48] = "D3D12CreateCommandQueueX";
    methods[49] = "D3D12DeviceSlot49";
    // The real title's next call after allocator success is the console list creation at slot
    // 73 (0x248), not the desktop slot 12. Its observed signature has six arguments including
    // `this`: a 16-byte descriptor, allocator, initial PSO, RIID and output pointer.
    methods[73] = "D3D12CreateCommandListX";
    // Public sibling evidence identifies slots 78..=81 as the console frame-pacing clock. The
    // naming and ABI are external evidence, not a measured local contract; only the argument
    // shapes observed on the title (33,333 us, period 3, null output/handle blocks) are exercised.
    methods[78] = "D3D12SetFrameIntervalX";
    methods[79] = "D3D12ScheduleFrameEventX";
    methods[80] = "D3D12WaitFrameEventX";
    methods[81] = "D3D12GetFrameStatisticsX";
    methods
};

/// Argument counts for the device methods, including `this`. The hidden-return
/// `GetCustomHeapProperties` uses four registers exactly like the observed console call.
pub(crate) fn argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "D3D12XboxCreateDevice" => 4,
        "D3D12QueryInterface" => 3,
        "D3D12AddRef" | "D3D12Release" => 1,
        "D3D12GetNodeCount" | "D3D12GetDeviceRemovedReason" => 1,
        "D3D12CheckFeatureSupport" => 4,
        "D3D12GetCustomHeapProperties" => 4,
        "D3D12CreateCommandQueue" => 4,
        "D3D12CreateCommandQueueX" => 4,
        "D3D12CreateCommandAllocator" => 4,
        "D3D12CreateCommandListX" => 6,
        "D3D12CreateCommittedResource" => 8,
        "D3D12CreateFence" => 5,
        "D3D12SetFrameIntervalX" => 5,
        "D3D12ScheduleFrameEventX" => 5,
        "D3D12WaitFrameEventX" => 6,
        "D3D12GetFrameStatisticsX" => 5,
        "D3D12DeviceSlot49" => 8,
        "D3D12DeviceUnsupported" => 8,
        _ => return None,
    })
}

/// Whether a host name is one of the named slots in the guest device's vtable. A similarly
/// prefixed export such as `D3D12XCreateDevice` must not be mistaken for an indirect method.
pub(crate) fn is_device_method(function: &str) -> bool {
    DEVICE_METHODS.contains(&function)
}

/// Facts a creation call must carry. Only fields verified at the real call site are interpreted;
/// the rest are recorded without being given unverified semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CreateParameters {
    pub version: u32,
}

impl CreateParameters {
    pub(crate) fn parse(bytes: &[u8; CREATE_PARAMETERS_BYTES as usize]) -> Self {
        Self {
            version: u32::from_le_bytes(bytes[0..4].try_into().expect("version")),
        }
    }
}

/// Idle resource cache and its pressure-trim totals, shared with the macOS memory-pressure
/// callback, which never takes the GDK lock.
struct IdleCache {
    entries: KeptCache<ResourceCacheKey, NativeResource>,
    pressure_trims: u64,
    pressure_trimmed_bytes: u64,
    /// True from a warning/critical event until macOS reports normal pressure again. While set,
    /// newly released resources are dropped instead of being cached.
    pressure_active: bool,
    /// The backend installed most recently, so the one pressure monitor always trims its shader
    /// cache even after `set_metal` replaces the backend.
    shader_backend: Option<Weak<MetalBackend>>,
}

impl IdleCache {
    fn new() -> Self {
        Self {
            entries: KeptCache::new(),
            pressure_trims: 0,
            pressure_trimmed_bytes: 0,
            pressure_active: false,
            shader_backend: None,
        }
    }
}

type ResourceCache = Arc<Mutex<IdleCache>>;

fn lock_resource_cache(cache: &ResourceCache) -> MutexGuard<'_, IdleCache> {
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn removed_totals(removed: &[Kept<ResourceCacheKey, NativeResource>]) -> (u64, u64) {
    let bytes = removed
        .iter()
        .fold(0_u64, |total, entry| total.saturating_add(entry.bytes));
    (removed.len() as u64, bytes)
}

/// Drop every idle cached native allocation under system memory pressure. The lock is released
/// before the native objects are dropped; the pressure totals are updated in the same locked
/// snapshot as the cache and stay separate from LRU/limit eviction counters.
fn clear_cache_for_pressure(cache: &ResourceCache) -> (u64, u64) {
    let (removed, totals) = {
        let mut cache = lock_resource_cache(cache);
        let removed = cache.entries.clear();
        let totals = removed_totals(&removed);
        if totals.0 != 0 {
            cache.pressure_trims = cache.pressure_trims.saturating_add(1);
            cache.pressure_trimmed_bytes = cache.pressure_trimmed_bytes.saturating_add(totals.1);
        }
        (removed, totals)
    };
    drop(removed);
    totals
}

/// Apply one memory-pressure event to the idle cache. `WARN` and `CRITICAL` mark pressure active
/// and drop every cached resource; `NORMAL` clears the active flag so caching can resume. The
/// dispatch callback and the test hook both call this function.
fn trim_cache_on_memory_pressure(cache: &ResourceCache, event: MemoryPressureEvent) -> (u64, u64) {
    if event.is_pressure() {
        lock_resource_cache(cache).pressure_active = true;
        return clear_cache_for_pressure(cache);
    }
    if event.is_normal() {
        lock_resource_cache(cache).pressure_active = false;
    }
    (0, 0)
}

/// Console frame event types: origin, then two later points in the frame.
pub(crate) const FRAME_EVENT_TYPES: usize = 3;
const MAX_FRAME_RECORDS: usize = 64;
/// `S_FALSE`, the non-failing result used by the frame clock when it has no new state to report.
pub(crate) const FRAME_CLOCK_S_FALSE: u32 = 1;
/// Result for the call that schedules the first event and starts the clock.
pub(crate) const FRAME_CLOCK_STARTED: u32 = 0x1000_0000;
const FRAME_E_INVALIDARG: u32 = 0x8007_0057;
const FRAME_TOKEN_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// One scheduled point in the frame clock. Offsets are held relative to the frame interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FrameEventState {
    pub(crate) offset_us: u32,
    pub(crate) scheduled: bool,
}

/// One logical frame handed to the guest. The token is issued at the origin wait; a matching
/// single-plane `PresentX` records the flip time. Timestamps use the existing 10 MHz host QPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameRecord {
    pub(crate) token: u64,
    pub(crate) origin_qpc: u64,
    pub(crate) flip_qpc: Option<u64>,
}

/// The record `GetFrameStatisticsX` writes for one frame token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameStatistics {
    pub(crate) kind: u32,
    pub(crate) origin_qpc: u64,
    pub(crate) flip_qpc: u64,
}

/// The one device state owned by a `Gdk`. The guest object and vtable are process-owned guest
/// heap storage; the Metal backend is dropped when the last guest reference is released.
pub(crate) struct State {
    pub(crate) object: Option<u64>,
    pub(crate) refs: u32,
    pub(crate) metal: Option<Arc<MetalBackend>>,
    /// The Part 1 backend remains reachable while `xbox-start` holds its Arc. Releasing the last
    /// guest reference drops the strong reference; a later create can upgrade this weak one
    /// without creating a second Metal device.
    pub(crate) backend: Option<Weak<MetalBackend>>,
    pub(crate) info: Option<MetalInfo>,
    pub(crate) create_calls: u64,
    pub(crate) created_any: bool,
    pub(crate) last_create_hresult: Option<u32>,
    pub(crate) last_method: Option<String>,
    pub(crate) last_method_hresult: Option<u32>,
    pub(crate) unsupported_slots: Vec<usize>,
    /// The device-vtable slot for the next `D3D12DeviceUnsupported` call. Dispatch knows the
    /// slot from the host token; the shared fallback symbol does not.
    pub(crate) pending_device_unsupported_slot: Option<usize>,
    /// The command-list slot for the next `D3D12CommandListUnsupported` call. Without this the
    /// shared fallback symbol would hide which unobserved list method the title reached.
    pub(crate) pending_command_list_unsupported_slot: Option<usize>,
    /// The queue slot for the next `D3D12CommandQueueUnsupported` call.
    pub(crate) pending_queue_unsupported_slot: Option<usize>,
    pub(crate) resources: HashMap<u64, ResourceRecord>,
    resource_cache: ResourceCache,
    memory_pressure_monitor: Option<MemoryPressureMonitor>,
    last_pressure_error: Option<String>,
    pub(crate) residency: ResidencyManager,
    pub(crate) free_resource_objects: Vec<u64>,
    pub(crate) resource_creates: u64,
    pub(crate) resource_failures: u64,
    pub(crate) resource_releases: u64,
    pub(crate) buffer_creates: u64,
    pub(crate) texture_creates: u64,
    pub(crate) last_resource_error: Option<String>,
    pub(crate) queues: HashMap<u64, QueueRecord>,
    pub(crate) free_queue_objects: Vec<u64>,
    pub(crate) queue_creates: u64,
    pub(crate) queue_releases: u64,
    pub(crate) queue_submissions: u64,
    pub(crate) last_queue_type: Option<u32>,
    pub(crate) last_queue_submission: Option<String>,
    pub(crate) last_queue_error: Option<String>,
    pub(crate) fences: HashMap<u64, FenceRecord>,
    pub(crate) free_fence_objects: Vec<u64>,
    pub(crate) fence_creates: u64,
    pub(crate) shared_fence_creates: u64,
    pub(crate) fence_releases: u64,
    pub(crate) fence_signals: u64,
    pub(crate) fence_queue_signals: u64,
    pub(crate) fence_queue_waits: u64,
    pub(crate) fence_notifications: u64,
    pub(crate) last_fence_value: Option<u64>,
    pub(crate) last_fence_error: Option<String>,
    /// A native Metal command-buffer failure, separate from a rejected API value. This drives
    /// `GetDeviceRemovedReason`; a lower fence value or a bad handle must not look like a lost
    /// device.
    pub(crate) fence_device_failure: Option<String>,
    pub(crate) allocators: HashMap<u64, AllocatorRecord>,
    pub(crate) free_allocator_objects: Vec<u64>,
    pub(crate) allocator_creates: u64,
    /// Guest `Release` calls, including refused over-releases. A release normally only decrements
    /// the external count, so this is separate from object destruction.
    pub(crate) allocator_release_calls: u64,
    pub(crate) allocator_releases: u64,
    pub(crate) allocator_resets: u64,
    pub(crate) command_lists: HashMap<u64, CommandListRecord>,
    pub(crate) free_command_list_objects: Vec<u64>,
    /// Guest-list objects are bump-allocated from 64 KiB arenas instead of one guest page per
    /// list. The title creates a large pool, and a page per 1 KiB object would exhaust the
    /// bounded 8 MiB guest heap before the pool is complete.
    pub(crate) command_list_arena_next: u64,
    pub(crate) command_list_arena_end: u64,
    pub(crate) command_list_creates: u64,
    pub(crate) command_list_release_calls: u64,
    pub(crate) command_list_releases: u64,
    pub(crate) command_list_closes: u64,
    pub(crate) command_list_resets: u64,
    pub(crate) command_list_calls: u64,
    pub(crate) unsupported_command_calls: u64,
    pub(crate) last_unsupported_command: Option<String>,
    pub(crate) last_allocator_error: Option<String>,
    pub(crate) last_command_list_error: Option<String>,
    pub(crate) virtual_memory_segments: Option<u32>,
    gpu_va_ranges: BTreeMap<u64, GpuRange>,
    gpu_va_bytes: u64,
    pub(crate) supported_command_calls: u64,
    pub(crate) barriers_recorded: u64,
    pub(crate) barriers_applied: u64,
    pub(crate) copy_commands_recorded: u64,
    pub(crate) copy_commands_executed: u64,
    pub(crate) copy_batches_submitted: u64,
    pub(crate) present_attempts: u64,
    pub(crate) presents: u64,
    pub(crate) present_planes: u64,
    pub(crate) first_present: Option<PresentTrace>,
    pub(crate) last_present: Option<PresentTrace>,
    pub(crate) last_present_error: Option<String>,
    pub(crate) frame_interval_us: Option<u32>,
    pub(crate) frame_periodicity: Option<u32>,
    pub(crate) frame_clock_active: bool,
    pub(crate) frame_clock_started: u64,
    pub(crate) frame_events_scheduled: u64,
    pub(crate) frame_events_unscheduled: u64,
    pub(crate) frame_waits: u64,
    pub(crate) frame_tokens_issued: u64,
    pub(crate) frame_statistics_calls: u64,
    pub(crate) frames_flipped: u64,
    pub(crate) last_frame_error: Option<String>,
    frame_events: [FrameEventState; FRAME_EVENT_TYPES],
    frame_sequence: u64,
    frame_records: Vec<FrameRecord>,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            object: None,
            refs: 0,
            metal: None,
            backend: None,
            info: None,
            create_calls: 0,
            created_any: false,
            last_create_hresult: None,
            last_method: None,
            last_method_hresult: None,
            unsupported_slots: Vec::new(),
            pending_device_unsupported_slot: None,
            pending_command_list_unsupported_slot: None,
            pending_queue_unsupported_slot: None,
            resources: HashMap::new(),
            resource_cache: Arc::new(Mutex::new(IdleCache::new())),
            memory_pressure_monitor: None,
            last_pressure_error: None,
            residency: ResidencyManager::new(ResidencyPolicy::disabled()),
            free_resource_objects: Vec::new(),
            resource_creates: 0,
            resource_failures: 0,
            resource_releases: 0,
            buffer_creates: 0,
            texture_creates: 0,
            last_resource_error: None,
            queues: HashMap::new(),
            free_queue_objects: Vec::new(),
            queue_creates: 0,
            queue_releases: 0,
            queue_submissions: 0,
            last_queue_type: None,
            last_queue_submission: None,
            last_queue_error: None,
            fences: HashMap::new(),
            free_fence_objects: Vec::new(),
            fence_creates: 0,
            shared_fence_creates: 0,
            fence_releases: 0,
            fence_signals: 0,
            fence_queue_signals: 0,
            fence_queue_waits: 0,
            fence_notifications: 0,
            last_fence_value: None,
            last_fence_error: None,
            fence_device_failure: None,
            allocators: HashMap::new(),
            free_allocator_objects: Vec::new(),
            allocator_creates: 0,
            allocator_release_calls: 0,
            allocator_releases: 0,
            allocator_resets: 0,
            command_lists: HashMap::new(),
            free_command_list_objects: Vec::new(),
            command_list_arena_next: 0,
            command_list_arena_end: 0,
            command_list_creates: 0,
            command_list_release_calls: 0,
            command_list_releases: 0,
            command_list_closes: 0,
            command_list_resets: 0,
            command_list_calls: 0,
            unsupported_command_calls: 0,
            last_unsupported_command: None,
            last_allocator_error: None,
            last_command_list_error: None,
            virtual_memory_segments: None,
            gpu_va_ranges: BTreeMap::new(),
            gpu_va_bytes: 0,
            supported_command_calls: 0,
            barriers_recorded: 0,
            barriers_applied: 0,
            copy_commands_recorded: 0,
            copy_commands_executed: 0,
            copy_batches_submitted: 0,
            present_attempts: 0,
            presents: 0,
            present_planes: 0,
            first_present: None,
            last_present: None,
            last_present_error: None,
            frame_interval_us: None,
            frame_periodicity: None,
            frame_clock_active: false,
            frame_clock_started: 0,
            frame_events_scheduled: 0,
            frame_events_unscheduled: 0,
            frame_waits: 0,
            frame_tokens_issued: 0,
            frame_statistics_calls: 0,
            frames_flipped: 0,
            last_frame_error: None,
            frame_events: [FrameEventState::default(); FRAME_EVENT_TYPES],
            frame_sequence: 0,
            frame_records: Vec::new(),
        }
    }

    /// Records the title's frame cadence. A non-zero interval must name a positive whole-frame
    /// period; zero stops the clock and clears every scheduled event.
    pub(crate) fn set_frame_interval(&mut self, interval_us: u32, periodicity: u32) -> u32 {
        if interval_us > 1_000_000 || (interval_us != 0 && !(1..=8).contains(&periodicity)) {
            self.last_frame_error = Some(format!(
                "SetFrameIntervalX rejected interval={interval_us} us periodicity={periodicity}"
            ));
            return FRAME_E_INVALIDARG;
        }
        let changed = self.frame_interval_us != Some(interval_us);
        self.frame_interval_us = Some(interval_us);
        self.frame_periodicity = Some(periodicity);
        if interval_us == 0 {
            self.frame_clock_active = false;
            self.frame_events = [FrameEventState::default(); FRAME_EVENT_TYPES];
        } else if changed {
            // A new interval invalidates the old schedule. The title sets its interval before
            // scheduling the origin, so this matches the observed call order.
            self.frame_clock_active = false;
            self.frame_events = [FrameEventState::default(); FRAME_EVENT_TYPES];
        }
        self.last_frame_error = None;
        FRAME_CLOCK_S_FALSE
    }

    /// Schedules or unschedules one frame event type. The first successful schedule starts the
    /// logical clock; a later schedule on the running clock reports `S_FALSE`.
    pub(crate) fn schedule_frame_event(
        &mut self,
        kind: u32,
        offset_us: u32,
        unschedule: bool,
    ) -> u32 {
        let kind_index = kind as usize;
        if kind_index >= FRAME_EVENT_TYPES {
            self.last_frame_error = Some(format!("ScheduleFrameEventX rejected event type {kind}"));
            return FRAME_E_INVALIDARG;
        }
        let interval = self.frame_interval_us.unwrap_or(0);
        if interval == 0 {
            self.last_frame_error =
                Some("ScheduleFrameEventX needs a non-zero frame interval".to_owned());
            return FRAME_E_INVALIDARG;
        }
        if unschedule {
            self.frame_events[kind_index].scheduled = false;
            self.frame_events_unscheduled = self.frame_events_unscheduled.saturating_add(1);
            self.last_frame_error = None;
            return FRAME_CLOCK_S_FALSE;
        }
        if !self.frame_clock_active && kind != 0 {
            self.last_frame_error =
                Some("ScheduleFrameEventX must schedule the origin before later events".to_owned());
            return FRAME_E_INVALIDARG;
        }
        let mut hresult = FRAME_CLOCK_S_FALSE;
        if !self.frame_clock_active {
            self.frame_clock_active = true;
            self.frame_clock_started = self.frame_clock_started.saturating_add(1);
            hresult = FRAME_CLOCK_STARTED;
        }
        self.frame_events[kind_index] = FrameEventState {
            offset_us: offset_us % interval.max(1),
            scheduled: true,
        };
        self.frame_events_scheduled = self.frame_events_scheduled.saturating_add(1);
        self.last_frame_error = None;
        hresult
    }

    /// Advances the logical clock once. The interpreter is single-threaded, so a wait never
    /// sleeps for the guest's timeout: when the scheduled event exists it completes immediately
    /// and an origin wait issues the next frame token. This is a diagnostic frame clock, not
    /// wall-clock pacing or a claim that a title frame was presented.
    pub(crate) fn wait_frame_event(
        &mut self,
        kind: u32,
        flags: u32,
        now_qpc: u64,
    ) -> (u32, Option<u64>) {
        let kind_index = kind as usize;
        self.frame_waits = self.frame_waits.saturating_add(1);
        if kind_index >= FRAME_EVENT_TYPES {
            self.last_frame_error = Some(format!("WaitFrameEventX rejected event type {kind}"));
            return (FRAME_E_INVALIDARG, None);
        }
        let ready = self.frame_clock_active && self.frame_events[kind_index].scheduled;
        if ready {
            self.last_frame_error = None;
            if kind == 0 {
                return (0, Some(self.issue_frame_token(now_qpc)));
            }
            return (0, None);
        }
        // Flag bit 1 asks for a frame token even when the wait reaches its timeout. The title's
        // observed waits pass no flags; keep the bounded timeout path explicit for callers that do.
        if kind == 0 && flags & 2 != 0 {
            self.last_frame_error = None;
            return (FRAME_CLOCK_S_FALSE, Some(self.issue_frame_token(now_qpc)));
        }
        self.last_frame_error = Some(format!(
            "WaitFrameEventX type {kind} is not scheduled on an active frame clock"
        ));
        (FRAME_CLOCK_S_FALSE, None)
    }

    fn issue_frame_token(&mut self, now_qpc: u64) -> u64 {
        self.frame_sequence = self.frame_sequence.wrapping_add(1) & FRAME_TOKEN_MASK;
        if self.frame_sequence == 0 {
            self.frame_sequence = 1;
        }
        let token = self.frame_sequence;
        self.frame_tokens_issued = self.frame_tokens_issued.saturating_add(1);
        if self.frame_records.len() >= MAX_FRAME_RECORDS {
            self.frame_records.remove(0);
        }
        self.frame_records.push(FrameRecord {
            token,
            origin_qpc: now_qpc,
            flip_qpc: None,
        });
        token
    }

    /// Answers one `GetFrameStatisticsX` query. An unknown token is an explicit failure; a
    /// known frame reports its origin and uses the origin until the matching `PresentX` flips it.
    pub(crate) fn frame_statistics(&mut self, token: u64) -> Result<FrameStatistics, String> {
        self.frame_statistics_calls = self.frame_statistics_calls.saturating_add(1);
        let Some(record) = self
            .frame_records
            .iter()
            .find(|record| record.token == token)
        else {
            let message = format!("GetFrameStatisticsX has no record for frame token 0x{token:x}");
            self.last_frame_error = Some(message.clone());
            return Err(message);
        };
        self.last_frame_error = None;
        Ok(FrameStatistics {
            kind: 0,
            origin_qpc: record.origin_qpc,
            flip_qpc: record.flip_qpc.unwrap_or(record.origin_qpc),
        })
    }

    /// Marks the frame named by a successful `PresentX` as flipped. The first flip for a token is
    /// counted; repeated presents of the same token keep the first flip time.
    pub(crate) fn mark_frame_flipped(&mut self, token: u64, now_qpc: u64) {
        if token == 0 {
            return;
        }
        if let Some(record) = self
            .frame_records
            .iter_mut()
            .find(|record| record.token == token)
        {
            if record.flip_qpc.is_none() {
                record.flip_qpc = Some(now_qpc.max(record.origin_qpc));
                self.frames_flipped = self.frames_flipped.saturating_add(1);
            }
        }
    }

    pub(crate) fn set_metal(&mut self, metal: Arc<MetalBackend>) {
        // Cached native objects belong to the backend that was installed before this call.
        self.clear_resource_cache();
        self.backend = Some(Arc::downgrade(&metal));
        lock_resource_cache(&self.resource_cache).shader_backend = Some(Arc::downgrade(&metal));
        self.metal = Some(metal);
        if self.memory_pressure_monitor.is_none() {
            let cache = Arc::clone(&self.resource_cache);
            match MemoryPressureMonitor::start(move |event| {
                if event.is_pressure() {
                    let backend = lock_resource_cache(&cache)
                        .shader_backend
                        .as_ref()
                        .and_then(Weak::upgrade);
                    if let Some(backend) = backend {
                        let _ = backend.trim_hot_shader_cache_for_pressure();
                    }
                }
                let _ = trim_cache_on_memory_pressure(&cache, event);
            }) {
                Ok(monitor) => {
                    self.memory_pressure_monitor = Some(monitor);
                    self.last_pressure_error = None;
                }
                Err(error) => self.last_pressure_error = Some(error),
            }
        }
    }

    /// Install the working-set policy and drop cached resources that no longer fit.
    pub(crate) fn set_residency_policy(&mut self, policy: ResidencyPolicy) {
        self.expire_idle_resources();
        self.residency.set_policy(policy);
        let goal = self.residency.cache_room();
        let evicted = lock_resource_cache(&self.resource_cache)
            .entries
            .trim_to(goal);
        self.record_evictions(evicted);
    }

    /// Drop cached entries left idle past [`IDLE_TIMEOUT`]. This runs on resource operations;
    /// on macOS the memory-pressure monitor clears the idle cache separately on WARN/CRITICAL.
    pub(crate) fn expire_idle_resources(&mut self) {
        let evicted = lock_resource_cache(&self.resource_cache)
            .entries
            .expire_idle(std::time::Instant::now(), IDLE_TIMEOUT);
        self.record_evictions(evicted);
    }

    /// Reuse an exact cached allocation. The caller must still add the resulting record through
    /// [`Self::add_resource`], so live-byte accounting and admission stay in one place.
    pub(crate) fn take_cached_resource(
        &mut self,
        key: &ResourceCacheKey,
    ) -> Option<(NativeResource, u64)> {
        self.expire_idle_resources();
        let (native, bytes) = lock_resource_cache(&self.resource_cache)
            .entries
            .take(key)?;
        self.residency.record_reuse();
        Some((native, bytes))
    }

    /// Trim idle cached resources before a fresh allocation of `incoming_bytes`.
    pub(crate) fn trim_resources_for(&mut self, incoming_bytes: u64) {
        self.expire_idle_resources();
        let goal = self.residency.trim_goal_before(incoming_bytes);
        let evicted = lock_resource_cache(&self.resource_cache)
            .entries
            .trim_to(goal);
        self.record_evictions(evicted);
    }

    /// Keep one drained, unmapped native allocation for exact-match reuse within the working-set
    /// room left by the current policy.
    pub(crate) fn keep_resource(&mut self, record: ResourceRecord) {
        self.expire_idle_resources();
        let ResourceRecord {
            key, native, bytes, ..
        } = record;
        let limit = self.residency.cache_room();
        let evicted = {
            let mut cache = lock_resource_cache(&self.resource_cache);
            if cache.pressure_active {
                // Under system memory pressure an idle native object is released immediately.
                // This is neither an LRU eviction nor a pressure trim of existing cache entries.
                drop(native);
                return;
            }
            cache.entries.insert(key, native, bytes, limit)
        };
        if let Some(evicted) = evicted {
            self.record_evictions(evicted);
        }
    }

    /// Drop every cached native object without counting the teardown as LRU eviction.
    pub(crate) fn clear_resource_cache(&mut self) {
        let removed = {
            let mut cache = lock_resource_cache(&self.resource_cache);
            cache.entries.clear()
        };
        drop(removed);
    }

    fn record_evictions(&mut self, evicted: Vec<Kept<ResourceCacheKey, NativeResource>>) {
        if evicted.is_empty() {
            return;
        }
        let (count, bytes) = removed_totals(&evicted);
        self.residency.record_evictions(count, bytes);
        drop(evicted);
    }

    /// Recreate the strong reference from the Part 1 process-owned backend after a final guest
    /// release. Returns false when `xbox-start` no longer holds the backend.
    pub(crate) fn restore_metal(&mut self) -> bool {
        let Some(metal) = self.backend.as_ref().and_then(Weak::upgrade) else {
            return false;
        };
        self.metal = Some(metal);
        self.info = self.metal.as_ref().map(|metal| metal.info());
        true
    }

    pub(crate) fn adopt(&mut self, object: u64) {
        self.object = Some(object);
        self.refs = 1;
        self.created_any = true;
        self.info = self.metal.as_ref().map(|metal| metal.info());
    }

    pub(crate) fn valid(&self, this: u64) -> bool {
        self.object == Some(this) && self.refs > 0 && self.metal.is_some()
    }

    pub(crate) fn add_ref(&mut self) -> u32 {
        self.refs = self.refs.saturating_add(1);
        self.refs
    }

    /// Returns the remaining count. Releasing the final reference drops the Metal backend; the
    /// guest vtable block remains process-owned and is reused by a later create call.
    pub(crate) fn release(&mut self) -> u32 {
        if self.refs == 0 {
            return 0;
        }
        self.refs -= 1;
        if self.refs == 0 {
            self.metal = None;
            self.info = None;
            self.clear_resource_cache();
        }
        self.refs
    }

    pub(crate) fn note(&mut self, method: &str, hresult: u32) {
        self.last_method = Some(method.to_owned());
        self.last_method_hresult = Some(hresult);
    }

    pub(crate) fn note_unsupported(&mut self, slot: usize, hresult: u32) {
        self.note(&format!("slot {slot} (unsupported)"), hresult);
        if !self.unsupported_slots.contains(&slot) && self.unsupported_slots.len() < 32 {
            self.unsupported_slots.push(slot);
        }
    }

    pub(crate) fn note_device_unsupported(&mut self, slot: usize) {
        self.pending_device_unsupported_slot = Some(slot);
        if !self.unsupported_slots.contains(&slot) && self.unsupported_slots.len() < 32 {
            self.unsupported_slots.push(slot);
        }
    }

    pub(crate) fn note_command_list_unsupported(&mut self, slot: usize) {
        self.pending_command_list_unsupported_slot = Some(slot);
    }

    pub(crate) fn note_queue_unsupported(&mut self, slot: usize) {
        self.pending_queue_unsupported_slot = Some(slot);
    }

    pub(crate) fn note_resource_error(&mut self, message: impl Into<String>) {
        self.resource_failures = self.resource_failures.saturating_add(1);
        self.last_resource_error = Some(message.into());
    }

    pub(crate) fn resource(&self, storage: u64) -> Option<&ResourceRecord> {
        self.resources.get(&storage)
    }

    pub(crate) fn resource_mut(&mut self, storage: u64) -> Option<&mut ResourceRecord> {
        self.resources.get_mut(&storage)
    }

    pub(crate) fn add_resource(&mut self, storage: u64, record: ResourceRecord) {
        self.resource_creates = self.resource_creates.saturating_add(1);
        match record.kind {
            ResourceKind::Buffer => self.buffer_creates = self.buffer_creates.saturating_add(1),
            ResourceKind::Texture => self.texture_creates = self.texture_creates.saturating_add(1),
        }
        self.residency.admit_live(record.bytes);
        self.resources.insert(storage, record);
    }

    pub(crate) fn take_resource(&mut self, storage: u64) -> Option<ResourceRecord> {
        let record = self.resources.remove(&storage)?;
        if record.kind == ResourceKind::Buffer {
            self.unregister_gpu_range(storage);
        }
        self.resource_releases = self.resource_releases.saturating_add(1);
        self.residency.release_live(record.bytes);
        self.free_resource_objects.push(storage);
        Some(record)
    }

    /// Records the guest `D3D12ConfigureVirtualMemoryX` segment policy in the D3D12 state.
    pub(crate) fn set_virtual_memory_segments(&mut self, count: u32) -> Result<(), &'static str> {
        match self.virtual_memory_segments {
            Some(existing) if existing != count => {
                Err("the virtual-memory segment count conflicts with the earlier policy")
            }
            Some(_) => Ok(()),
            None => {
                self.virtual_memory_segments = Some(count);
                Ok(())
            }
        }
    }

    /// Registers a live buffer's real Metal GPU address range. Overlapping or overflowing ranges
    /// are refused so a guest GPU VA lookup cannot silently resolve the wrong resource.
    pub(crate) fn register_gpu_range(
        &mut self,
        storage: u64,
        address: u64,
        length: u64,
    ) -> Result<(), String> {
        if address == 0 || length == 0 {
            return Err("GPU range must have a non-zero address and length".to_owned());
        }
        let end = address
            .checked_add(length)
            .ok_or_else(|| "GPU range overflows the address space".to_owned())?;
        if let Some((start, range)) = self.gpu_va_ranges.range(..=address).next_back() {
            if range.end > address {
                return Err(format!(
                    "GPU range 0x{address:x}..0x{end:x} overlaps range starting at 0x{start:x}"
                ));
            }
        }
        if let Some((start, _)) = self.gpu_va_ranges.range(address..).next() {
            if *start < end {
                return Err(format!(
                    "GPU range 0x{address:x}..0x{end:x} overlaps range starting at 0x{start:x}"
                ));
            }
        }
        self.gpu_va_ranges.insert(
            address,
            GpuRange {
                end,
                storage,
                bytes: length,
            },
        );
        self.gpu_va_bytes = self.gpu_va_bytes.saturating_add(length);
        Ok(())
    }

    pub(crate) fn unregister_gpu_range(&mut self, storage: u64) {
        let Some(address) = self
            .gpu_va_ranges
            .iter()
            .find_map(|(address, range)| (range.storage == storage).then_some(*address))
        else {
            return;
        };
        if let Some(range) = self.gpu_va_ranges.remove(&address) {
            self.gpu_va_bytes = self.gpu_va_bytes.saturating_sub(range.bytes);
        }
    }

    /// Resolves a complete GPU virtual-address range to its live guest buffer, if one covers it.
    pub(crate) fn gpu_resource_at(&self, address: u64, length: u64) -> Option<u64> {
        if length == 0 {
            return None;
        }
        let end = address.checked_add(length)?;
        let (_, range) = self.gpu_va_ranges.range(..=address).next_back()?;
        (range.end >= end).then_some(range.storage)
    }

    pub(crate) fn queue(&self, storage: u64) -> Option<&QueueRecord> {
        self.queues.get(&storage)
    }

    pub(crate) fn queue_mut(&mut self, storage: u64) -> Option<&mut QueueRecord> {
        self.queues.get_mut(&storage)
    }

    pub(crate) fn add_queue(&mut self, storage: u64, record: QueueRecord) {
        self.queue_creates = self.queue_creates.saturating_add(1);
        self.queues.insert(storage, record);
    }

    pub(crate) fn take_queue(&mut self, storage: u64) -> Option<QueueRecord> {
        let record = self.queues.remove(&storage)?;
        self.queue_releases = self.queue_releases.saturating_add(1);
        self.free_queue_objects.push(storage);
        Some(record)
    }

    pub(crate) fn fence(&self, storage: u64) -> Option<&FenceRecord> {
        self.fences.get(&storage)
    }

    pub(crate) fn fence_mut(&mut self, storage: u64) -> Option<&mut FenceRecord> {
        self.fences.get_mut(&storage)
    }

    pub(crate) fn add_fence(&mut self, storage: u64, record: FenceRecord) {
        self.fence_creates = self.fence_creates.saturating_add(1);
        if record.flags & FENCE_FLAG_SHARED != 0 {
            self.shared_fence_creates = self.shared_fence_creates.saturating_add(1);
        }
        self.last_fence_value = Some(record.native.initial_value());
        self.fences.insert(storage, record);
    }

    pub(crate) fn take_fence(&mut self, storage: u64) -> Option<FenceRecord> {
        let record = self.fences.remove(&storage)?;
        self.fence_releases = self.fence_releases.saturating_add(1);
        self.free_fence_objects.push(storage);
        Some(record)
    }

    pub(crate) fn note_fence_error(&mut self, message: impl Into<String>) {
        self.last_fence_error = Some(message.into());
    }

    pub(crate) fn allocator(&self, storage: u64) -> Option<&AllocatorRecord> {
        self.allocators.get(&storage)
    }

    pub(crate) fn allocator_mut(&mut self, storage: u64) -> Option<&mut AllocatorRecord> {
        self.allocators.get_mut(&storage)
    }

    pub(crate) fn add_allocator(&mut self, storage: u64, record: AllocatorRecord) {
        self.allocator_creates = self.allocator_creates.saturating_add(1);
        self.allocators.insert(storage, record);
    }

    pub(crate) fn take_allocator(&mut self, storage: u64) -> Option<AllocatorRecord> {
        let record = self.allocators.remove(&storage)?;
        self.allocator_releases = self.allocator_releases.saturating_add(1);
        self.free_allocator_objects.push(storage);
        Some(record)
    }

    pub(crate) fn command_list(&self, storage: u64) -> Option<&CommandListRecord> {
        self.command_lists.get(&storage)
    }

    pub(crate) fn command_list_mut(&mut self, storage: u64) -> Option<&mut CommandListRecord> {
        self.command_lists.get_mut(&storage)
    }

    pub(crate) fn add_command_list(&mut self, storage: u64, record: CommandListRecord) {
        self.command_list_creates = self.command_list_creates.saturating_add(1);
        self.command_lists.insert(storage, record);
    }

    pub(crate) fn take_command_list(&mut self, storage: u64) -> Option<CommandListRecord> {
        let record = self.command_lists.remove(&storage)?;
        self.command_list_releases = self.command_list_releases.saturating_add(1);
        self.free_command_list_objects.push(storage);
        Some(record)
    }

    pub(crate) fn note_command_list_error(&mut self, message: impl Into<String>) {
        self.last_command_list_error = Some(message.into());
    }

    pub(crate) fn note_allocator_error(&mut self, message: impl Into<String>) {
        self.last_allocator_error = Some(message.into());
    }

    pub(crate) fn status(&self) -> Status {
        let (cached_resources, cached_bytes, pressure_trims, pressure_trimmed_bytes) = {
            let cache = lock_resource_cache(&self.resource_cache);
            (
                cache.entries.len() as u64,
                cache.entries.bytes(),
                cache.pressure_trims,
                cache.pressure_trimmed_bytes,
            )
        };
        let residency = self.residency.stats(
            cached_resources,
            cached_bytes,
            pressure_trims,
            pressure_trimmed_bytes,
        );
        Status {
            create_calls: self.create_calls,
            created: self.refs > 0 && self.metal.is_some(),
            created_any: self.created_any,
            last_create_hresult: self.last_create_hresult,
            object: self.object,
            device: self.info.as_ref().map(|info| info.name.clone()),
            last_method: self.last_method.clone(),
            last_method_hresult: self.last_method_hresult,
            unsupported_slots: self.unsupported_slots.clone(),
            resources_created: self.resource_creates,
            resource_failures: self.resource_failures,
            resource_releases: self.resource_releases,
            buffers_live: self
                .resources
                .values()
                .filter(|record| record.kind == ResourceKind::Buffer)
                .count() as u64,
            textures_live: self
                .resources
                .values()
                .filter(|record| record.kind == ResourceKind::Texture)
                .count() as u64,
            live_native_bytes: self.residency.live_bytes(),
            last_resource_error: self.last_resource_error.clone(),
            residency,
            last_pressure_error: self.last_pressure_error.clone(),
            queues_created: self.queue_creates,
            queues_live: self.queues.len() as u64,
            queue_releases: self.queue_releases,
            queue_submissions: self.queue_submissions,
            last_queue_type: self.last_queue_type,
            last_queue_submission: self.last_queue_submission.clone(),
            last_queue_error: self.last_queue_error.clone(),
            fences_created: self.fence_creates,
            shared_fences_created: self.shared_fence_creates,
            fences_live: self.fences.len() as u64,
            shared_fences_live: self
                .fences
                .values()
                .filter(|record| record.flags & FENCE_FLAG_SHARED != 0)
                .count() as u64,
            fence_releases: self.fence_releases,
            fence_signals: self.fence_signals,
            fence_queue_signals: self.fence_queue_signals,
            fence_queue_waits: self.fence_queue_waits,
            fence_notifications: self.fence_notifications,
            last_fence_value: self.last_fence_value,
            last_fence_error: self.last_fence_error.clone(),
            allocators_created: self.allocator_creates,
            allocators_live: self.allocators.len() as u64,
            allocator_release_calls: self.allocator_release_calls,
            allocator_releases: self.allocator_releases,
            allocator_resets: self.allocator_resets,
            command_lists_created: self.command_list_creates,
            command_lists_live: self.command_lists.len() as u64,
            command_list_release_calls: self.command_list_release_calls,
            command_list_releases: self.command_list_releases,
            command_list_closes: self.command_list_closes,
            command_list_resets: self.command_list_resets,
            open_command_lists: self
                .command_lists
                .values()
                .filter(|record| !record.closed)
                .count() as u64,
            command_list_calls: self.command_list_calls,
            unsupported_command_records: self
                .command_lists
                .values()
                .flat_map(|record| record.commands.iter())
                .count() as u64,
            dropped_commands: self
                .command_lists
                .values()
                .map(|record| record.dropped_commands)
                .sum(),
            unsupported_command_calls: self.unsupported_command_calls,
            last_unsupported_command: self.last_unsupported_command.clone(),
            last_allocator_error: self.last_allocator_error.clone(),
            last_command_list_error: self.last_command_list_error.clone(),
            virtual_memory_segments: self.virtual_memory_segments,
            supported_command_calls: self.supported_command_calls,
            barriers_recorded: self.barriers_recorded,
            barriers_applied: self.barriers_applied,
            copy_commands_recorded: self.copy_commands_recorded,
            copy_commands_executed: self.copy_commands_executed,
            copy_batches_submitted: self.copy_batches_submitted,
            gpu_va_ranges: self.gpu_va_ranges.len() as u64,
            gpu_va_bytes: self.gpu_va_bytes,
            present_attempts: self.present_attempts,
            presents: self.presents,
            present_planes: self.present_planes,
            first_present: self.first_present.clone(),
            last_present: self.last_present.clone(),
            last_present_error: self.last_present_error.clone(),
            frame_interval_us: self.frame_interval_us,
            frame_periodicity: self.frame_periodicity,
            frame_clock_active: self.frame_clock_active,
            frame_clock_started: self.frame_clock_started,
            frame_events_scheduled: self.frame_events_scheduled,
            frame_events_unscheduled: self.frame_events_unscheduled,
            frame_waits: self.frame_waits,
            frame_tokens_issued: self.frame_tokens_issued,
            frame_statistics_calls: self.frame_statistics_calls,
            frames_flipped: self.frames_flipped,
            last_frame_error: self.last_frame_error.clone(),
        }
    }
}

/// Size of `D3D12XBOX_PRESENT_PLANE_PARAMETERS` on x64. It describes one displayed resource:
/// token, resource array, optional source rects/placement, colour space, filter, extended
/// descriptors and flags.
pub(crate) const XBOX_PRESENT_PLANE_BYTES: usize = 0x48;

/// Parsed plane parameters. Optional pointers that are null mean full-resource presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct XboxPresentPlane {
    pub token: u64,
    pub resource_count: u32,
    pub resources: u64,
    pub src_view_rects: u64,
    pub dest_placement: u64,
    pub color_space: u32,
    pub scale_filter: u32,
    pub extended_desc_count: u32,
    pub extended_descs: u64,
    pub flags: u32,
}

impl XboxPresentPlane {
    pub(crate) fn parse(bytes: &[u8; XBOX_PRESENT_PLANE_BYTES]) -> Self {
        Self {
            token: u64::from_le_bytes(bytes[0..8].try_into().expect("token")),
            resource_count: u32::from_le_bytes(bytes[8..12].try_into().expect("count")),
            resources: u64::from_le_bytes(bytes[16..24].try_into().expect("resources")),
            src_view_rects: u64::from_le_bytes(bytes[24..32].try_into().expect("rects")),
            dest_placement: u64::from_le_bytes(bytes[32..40].try_into().expect("placement")),
            color_space: u32::from_le_bytes(bytes[40..44].try_into().expect("color space")),
            scale_filter: u32::from_le_bytes(bytes[44..48].try_into().expect("filter")),
            extended_desc_count: u32::from_le_bytes(bytes[48..52].try_into().expect("ext count")),
            extended_descs: u64::from_le_bytes(bytes[56..64].try_into().expect("ext ptr")),
            flags: u32::from_le_bytes(bytes[64..68].try_into().expect("flags")),
        }
    }

    /// Validate the fields the first-frame path implements. Plane 0 with default
    /// sRGB/P709 colour space and no scaling filter is the supported shape. Optional source
    /// rect and destination placement pointers are read and checked against the resource.
    pub(crate) fn validate_supported(&self) -> Result<(), &'static str> {
        if self.resource_count == 0 {
            return Err("PresentX plane has no resource");
        }
        if self.resource_count != 1 {
            return Err("PresentX planes with multiple resources are not supported");
        }
        if self.resources == 0 {
            return Err("PresentX plane resource array pointer is null");
        }
        if self.color_space != 0 {
            return Err("PresentX colour space other than RGB_FULL_G22_NONE_P709 is not supported");
        }
        if self.scale_filter != 0 {
            return Err("PresentX scale filters are not supported");
        }
        if self.extended_desc_count != 0 || self.extended_descs != 0 {
            return Err("PresentX extended plane descriptors are not supported");
        }
        if self.flags != 0 {
            return Err("PresentX plane flags are not supported");
        }
        Ok(())
    }
}

pub(crate) const XBOX_PRESENT_RECT_BYTES: usize = 16;
pub(crate) const XBOX_PRESENT_PLACEMENT_BYTES: usize = 16;
pub(crate) const XBOX_PRESENT_PARAMETERS_BYTES: usize = 0x20;

/// One source view rectangle in texture pixels: left, top, right, bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct XboxPresentRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl XboxPresentRect {
    pub(crate) fn parse(bytes: &[u8; XBOX_PRESENT_RECT_BYTES]) -> Self {
        Self {
            left: i32::from_le_bytes(bytes[0..4].try_into().expect("left")),
            top: i32::from_le_bytes(bytes[4..8].try_into().expect("top")),
            right: i32::from_le_bytes(bytes[8..12].try_into().expect("right")),
            bottom: i32::from_le_bytes(bytes[12..16].try_into().expect("bottom")),
        }
    }

    pub(crate) fn is_well_formed(&self, width: u32, height: u32) -> bool {
        self.left >= 0
            && self.top >= 0
            && self.right > self.left
            && self.bottom > self.top
            && u64::try_from(self.right).is_ok_and(|right| right <= u64::from(width))
            && u64::try_from(self.bottom).is_ok_and(|bottom| bottom <= u64::from(height))
    }

    pub(crate) fn is_full_frame(&self, width: u32, height: u32) -> bool {
        self.left == 0
            && self.top == 0
            && self.right == i32::try_from(width).unwrap_or(i32::MAX)
            && self.bottom == i32::try_from(height).unwrap_or(i32::MAX)
    }
}

/// Destination placement as fractions of the output: left, top, right, bottom in 0..=1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct XboxPresentPlacement {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl XboxPresentPlacement {
    pub(crate) fn parse(bytes: &[u8; XBOX_PRESENT_PLACEMENT_BYTES]) -> Self {
        Self {
            left: f32::from_le_bytes(bytes[0..4].try_into().expect("left")),
            top: f32::from_le_bytes(bytes[4..8].try_into().expect("top")),
            right: f32::from_le_bytes(bytes[8..12].try_into().expect("right")),
            bottom: f32::from_le_bytes(bytes[12..16].try_into().expect("bottom")),
        }
    }

    pub(crate) fn is_well_formed(&self) -> bool {
        let valid = |value: f32| value.is_finite() && (0.0..=1.0).contains(&value);
        valid(self.left)
            && valid(self.top)
            && valid(self.right)
            && valid(self.bottom)
            && self.left < self.right
            && self.top < self.bottom
    }

    pub(crate) fn is_full_output(&self) -> bool {
        self.left == 0.0 && self.top == 0.0 && self.right == 1.0 && self.bottom == 1.0
    }
}

/// Parsed `D3D12XBOX_PRESENT_PARAMETERS` (32 bytes on x64).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct XboxPresentParameters {
    pub immediate_threshold_percent: f32,
    pub view_count: u32,
    pub extended_desc_count: u32,
    pub extended_descs: u64,
    pub flags: u32,
}

impl XboxPresentParameters {
    pub(crate) fn parse(bytes: &[u8; XBOX_PRESENT_PARAMETERS_BYTES]) -> Self {
        Self {
            immediate_threshold_percent: f32::from_le_bytes(
                bytes[0..4].try_into().expect("threshold"),
            ),
            view_count: u32::from_le_bytes(bytes[4..8].try_into().expect("views")),
            extended_desc_count: u32::from_le_bytes(bytes[8..12].try_into().expect("ext count")),
            extended_descs: u64::from_le_bytes(bytes[16..24].try_into().expect("ext ptr")),
            flags: u32::from_le_bytes(bytes[24..28].try_into().expect("flags")),
        }
    }

    pub(crate) fn threshold_is_valid(&self) -> bool {
        self.immediate_threshold_percent.is_finite()
            && (0.0..=100.0).contains(&self.immediate_threshold_percent)
    }

    pub(crate) fn validate_supported(&self) -> Result<(), &'static str> {
        if !self.threshold_is_valid() {
            return Err("PresentX immediate threshold percent is outside 0..=100");
        }
        if self.view_count != 0 {
            return Err("PresentX ViewCount other than 0 is not supported");
        }
        if self.extended_desc_count != 0 || self.extended_descs != 0 {
            return Err("PresentX extended present descriptors are not supported");
        }
        if self.flags != 0 {
            return Err("PresentX present flags are not supported");
        }
        Ok(())
    }
}

/// Trace record for one successful `PresentX` frame. It names the guest queue/resource, the
/// source format and geometry, and the checksum of the real pixels drawn by the Metal present pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentTrace {
    pub sequence: u64,
    pub frame_token: u64,
    pub queue: u64,
    pub resource: u64,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub format_name: &'static str,
    pub color_space: u32,
    pub checksum: u64,
    pub first_pixel: [u8; 4],
}

impl PresentTrace {
    pub fn summary(&self) -> String {
        format!(
            "PresentX frame={} token=0x{:x} queue=0x{:x} resource=0x{:x} {}x{} {} checksum=0x{:016x} first_pixel=({},{},{},{})",
            self.sequence,
            self.frame_token,
            self.queue,
            self.resource,
            self.width,
            self.height,
            self.format_name,
            self.checksum,
            self.first_pixel[0],
            self.first_pixel[1],
            self.first_pixel[2],
            self.first_pixel[3]
        )
    }
}

/// Observable result for `xbox-start`'s H GFX line. It reports only what happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub create_calls: u64,
    pub created: bool,
    pub created_any: bool,
    pub last_create_hresult: Option<u32>,
    pub object: Option<u64>,
    pub device: Option<String>,
    pub last_method: Option<String>,
    pub last_method_hresult: Option<u32>,
    pub unsupported_slots: Vec<usize>,
    pub resources_created: u64,
    pub resource_failures: u64,
    pub resource_releases: u64,
    pub buffers_live: u64,
    pub textures_live: u64,
    pub live_native_bytes: u64,
    pub last_resource_error: Option<String>,
    pub residency: ResidencyStats,
    pub last_pressure_error: Option<String>,
    pub queues_created: u64,
    pub queues_live: u64,
    pub queue_releases: u64,
    pub queue_submissions: u64,
    pub last_queue_type: Option<u32>,
    pub last_queue_submission: Option<String>,
    pub last_queue_error: Option<String>,
    pub fences_created: u64,
    pub shared_fences_created: u64,
    pub fences_live: u64,
    pub shared_fences_live: u64,
    pub fence_releases: u64,
    pub fence_signals: u64,
    pub fence_queue_signals: u64,
    pub fence_queue_waits: u64,
    pub fence_notifications: u64,
    pub last_fence_value: Option<u64>,
    pub last_fence_error: Option<String>,
    pub allocators_created: u64,
    pub allocators_live: u64,
    pub allocator_release_calls: u64,
    pub allocator_releases: u64,
    pub allocator_resets: u64,
    pub command_lists_created: u64,
    pub command_lists_live: u64,
    pub command_list_release_calls: u64,
    pub command_list_releases: u64,
    pub command_list_closes: u64,
    pub command_list_resets: u64,
    pub open_command_lists: u64,
    pub command_list_calls: u64,
    pub unsupported_command_records: u64,
    pub dropped_commands: u64,
    pub unsupported_command_calls: u64,
    pub last_unsupported_command: Option<String>,
    pub last_allocator_error: Option<String>,
    pub last_command_list_error: Option<String>,
    pub virtual_memory_segments: Option<u32>,
    pub supported_command_calls: u64,
    pub barriers_recorded: u64,
    pub barriers_applied: u64,
    pub copy_commands_recorded: u64,
    pub copy_commands_executed: u64,
    pub copy_batches_submitted: u64,
    pub gpu_va_ranges: u64,
    pub gpu_va_bytes: u64,
    pub present_attempts: u64,
    pub presents: u64,
    pub present_planes: u64,
    pub first_present: Option<PresentTrace>,
    pub last_present: Option<PresentTrace>,
    pub last_present_error: Option<String>,
    pub frame_interval_us: Option<u32>,
    pub frame_periodicity: Option<u32>,
    pub frame_clock_active: bool,
    pub frame_clock_started: u64,
    pub frame_events_scheduled: u64,
    pub frame_events_unscheduled: u64,
    pub frame_waits: u64,
    pub frame_tokens_issued: u64,
    pub frame_statistics_calls: u64,
    pub frames_flipped: u64,
    pub last_frame_error: Option<String>,
}

impl Status {
    /// Formats the frame-clock suffix that `xbox-start` appends to its H GFX line. Returns an
    /// empty string when the guest never touched the frame clock.
    pub fn frame_clock_h_gfx_text(&self) -> String {
        if !(self.frame_clock_active
            || self.frame_interval_us.is_some()
            || self.frame_clock_started != 0
            || self.frame_waits != 0
            || self.frame_statistics_calls != 0
            || self.last_frame_error.is_some())
        {
            return String::new();
        }
        format!(
            "; frame clock interval_us={} periodicity={} active={} starts={} scheduled={} unscheduled={} waits={} tokens={} statistics={} flipped={} error={}",
            self.frame_interval_us
                .map_or_else(|| "none".to_owned(), |value| value.to_string()),
            self.frame_periodicity
                .map_or_else(|| "none".to_owned(), |value| value.to_string()),
            self.frame_clock_active,
            self.frame_clock_started,
            self.frame_events_scheduled,
            self.frame_events_unscheduled,
            self.frame_waits,
            self.frame_tokens_issued,
            self.frame_statistics_calls,
            self.frames_flipped,
            self.last_frame_error.as_deref().unwrap_or("none")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deliver_pressure(state: &State, event: MemoryPressureEvent) {
        state
            .memory_pressure_monitor
            .as_ref()
            .expect("memory-pressure monitor")
            .deliver_for_test(event);
    }

    #[test]
    fn the_real_backend_is_send_and_sync_for_the_gdk_mutex() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<MetalBackend>();
    }

    #[test]
    fn replacing_the_metal_backend_updates_the_pressure_shader_slot() {
        let Ok(first) = MetalBackend::initialize_in_memory() else {
            eprintln!("skipping backend-replacement test: this Mac has no Metal device");
            return;
        };
        let Ok(second) = MetalBackend::initialize_in_memory() else {
            eprintln!("skipping backend-replacement test: this Mac has no Metal device");
            return;
        };
        let first = Arc::new(first);
        let second = Arc::new(second);
        let mut state = State::new();
        state.set_metal(Arc::clone(&first));
        state.set_metal(Arc::clone(&second));
        let installed = lock_resource_cache(&state.resource_cache)
            .shader_backend
            .as_ref()
            .and_then(Weak::upgrade)
            .expect("installed backend");
        assert!(Arc::ptr_eq(&installed, &second));
        assert!(!Arc::ptr_eq(&installed, &first));
    }

    #[test]
    fn memory_pressure_drops_only_cached_idle_resources() {
        let Ok(metal) = MetalBackend::initialize_in_memory() else {
            eprintln!("skipping memory-pressure trim test: this Mac has no Metal device");
            return;
        };
        const U: u64 = 64 << 10;
        let buffer_desc = |bytes: u64| {
            let mut raw = [0_u8; RESOURCE_DESC_BYTES];
            raw[0..4].copy_from_slice(&1_u32.to_le_bytes());
            raw[16..24].copy_from_slice(&bytes.to_le_bytes());
            raw[24..28].copy_from_slice(&1_u32.to_le_bytes());
            raw[28..30].copy_from_slice(&1_u16.to_le_bytes());
            raw[30..32].copy_from_slice(&1_u16.to_le_bytes());
            raw[36..40].copy_from_slice(&1_u32.to_le_bytes());
            ResourceDesc::parse(&raw)
        };
        let metal = Arc::new(metal);
        let heap = HeapProperties {
            kind: 1,
            cpu_pages: 0,
            pool: 0,
            creation_nodes: 1,
            visible_nodes: 1,
        };
        let mut state = State::new();
        state.set_metal(Arc::clone(&metal));
        state.set_residency_policy(ResidencyPolicy::new(8 * U, U, 4 * U));

        let live_desc = buffer_desc(U);
        let live_key = ResourceCacheKey::new(live_desc, heap, MetalResourceStorage::Private);
        let live_buffer = metal
            .allocate_buffer(U, MetalResourceStorage::Private)
            .expect("live Metal buffer");
        state.add_resource(
            0x1000,
            ResourceRecord {
                refs: 1,
                kind: ResourceKind::Buffer,
                key: live_key,
                desc: live_desc,
                heap,
                mapped: None,
                native: NativeResource::Buffer(live_buffer),
                bytes: U,
                state: RESOURCE_STATE_COMMON,
            },
        );

        let idle_bytes = 2 * U;
        let idle_desc = buffer_desc(idle_bytes);
        let idle_key = ResourceCacheKey::new(idle_desc, heap, MetalResourceStorage::Private);
        let idle_buffer = metal
            .allocate_buffer(idle_bytes, MetalResourceStorage::Private)
            .expect("idle Metal buffer");
        state.keep_resource(ResourceRecord {
            refs: 1,
            kind: ResourceKind::Buffer,
            key: idle_key,
            desc: idle_desc,
            heap,
            mapped: None,
            native: NativeResource::Buffer(idle_buffer),
            bytes: idle_bytes,
            state: RESOURCE_STATE_COMMON,
        });

        let before = state.status();
        assert!(state.memory_pressure_monitor.as_ref().is_some());
        assert!(before.last_pressure_error.is_none());
        assert_eq!(before.buffers_live, 1);
        assert_eq!(before.live_native_bytes, U);
        assert_eq!(before.residency.cached_resources, 1);
        assert_eq!(before.residency.cached_bytes, idle_bytes);
        assert_eq!(before.residency.evictions, 0);
        assert_eq!(before.residency.pressure_trims, 0);
        assert_eq!(before.residency.pressure_trimmed_bytes, 0);

        deliver_pressure(&state, MemoryPressureEvent::NORMAL);
        assert_eq!(state.status().residency.cached_resources, 1);

        deliver_pressure(&state, MemoryPressureEvent::WARN);
        let after = state.status();
        assert!(after.last_pressure_error.is_none());
        assert_eq!(after.residency.cached_resources, 0);
        assert_eq!(after.residency.cached_bytes, 0);
        assert_eq!(after.buffers_live, 1);
        assert_eq!(after.live_native_bytes, U);
        assert_eq!(after.residency.live_bytes, U);
        assert_eq!(after.residency.evictions, before.residency.evictions);
        assert_eq!(
            after.residency.evicted_bytes,
            before.residency.evicted_bytes
        );
        assert_eq!(after.residency.reuse_hits, before.residency.reuse_hits);
        assert_eq!(after.residency.pressure_trims, 1);
        assert_eq!(after.residency.pressure_trimmed_bytes, idle_bytes);
        assert_eq!(state.resources.len(), 1);

        deliver_pressure(&state, MemoryPressureEvent::CRITICAL);
        let after_empty = state.status();
        assert_eq!(after_empty.residency.pressure_trims, 1);
        assert_eq!(after_empty.residency.pressure_trimmed_bytes, idle_bytes);

        // While warning/critical pressure is active, a newly released idle resource must not
        // re-enter the cache and must not be counted as another trim or LRU eviction.
        let paused_desc = buffer_desc(U);
        let paused_key = ResourceCacheKey::new(paused_desc, heap, MetalResourceStorage::Private);
        let paused_buffer = metal
            .allocate_buffer(U, MetalResourceStorage::Private)
            .expect("paused idle Metal buffer");
        state.keep_resource(ResourceRecord {
            refs: 1,
            kind: ResourceKind::Buffer,
            key: paused_key,
            desc: paused_desc,
            heap,
            mapped: None,
            native: NativeResource::Buffer(paused_buffer),
            bytes: U,
            state: RESOURCE_STATE_COMMON,
        });
        let paused = state.status();
        assert_eq!(paused.residency.cached_resources, 0);
        assert_eq!(paused.residency.cached_bytes, 0);
        assert_eq!(paused.residency.evictions, before.residency.evictions);
        assert_eq!(paused.residency.pressure_trims, 1);
        assert_eq!(paused.buffers_live, 1);
        assert_eq!(paused.live_native_bytes, U);

        // Returning to normal pressure re-enables caching for later idle resources.
        deliver_pressure(&state, MemoryPressureEvent::NORMAL);
        assert_eq!(state.status().residency.cached_resources, 0);

        let later_desc = buffer_desc(U);
        let later_key = ResourceCacheKey::new(later_desc, heap, MetalResourceStorage::Private);
        let later_buffer = metal
            .allocate_buffer(U, MetalResourceStorage::Private)
            .expect("later idle Metal buffer");
        state.keep_resource(ResourceRecord {
            refs: 1,
            kind: ResourceKind::Buffer,
            key: later_key,
            desc: later_desc,
            heap,
            mapped: None,
            native: NativeResource::Buffer(later_buffer),
            bytes: U,
            state: RESOURCE_STATE_COMMON,
        });
        let after_cache = state.status();
        assert_eq!(after_cache.residency.cached_resources, 1);
        assert_eq!(after_cache.residency.cached_bytes, U);
        assert_eq!(after_cache.residency.evictions, before.residency.evictions);
    }

    #[test]
    fn texture_estimate_counts_samples_and_cache_key_covers_heap_and_storage() {
        let mut desc = ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 64,
            height: 64,
            depth_or_array: 1,
            mip_levels: 1,
            format: 28,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0,
        };
        let single_sample = desc.estimated_bytes();
        assert_eq!(single_sample, 64 * 64 * 4);
        desc.sample_count = 4;
        assert_eq!(desc.estimated_bytes(), single_sample * 4);

        let heap = HeapProperties {
            kind: 1,
            cpu_pages: 0,
            pool: 0,
            creation_nodes: 1,
            visible_nodes: 1,
        };
        let key = ResourceCacheKey::new(desc, heap, MetalResourceStorage::Private);
        let mut other_nodes = heap;
        other_nodes.creation_nodes = 2;
        assert_ne!(
            key,
            ResourceCacheKey::new(desc, other_nodes, MetalResourceStorage::Private)
        );
        assert_ne!(
            key,
            ResourceCacheKey::new(desc, heap, MetalResourceStorage::Shared)
        );
    }

    #[test]
    fn the_device_iids_are_the_observed_little_endian_values() {
        assert_eq!(
            ID3D12_DEVICE11,
            [
                0x44, 0xc3, 0x05, 0x54, 0x57, 0xd4, 0x4e, 0x44, 0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a,
                0xee, 0x39,
            ]
        );
        assert_eq!(ID3D12_DEVICE[0..4], [0xf1, 0x19, 0x98, 0x18]);
        assert_eq!(
            ID3D12_COMMAND_QUEUE,
            [
                0xa6, 0x70, 0xc8, 0x0e, 0x7e, 0x5d, 0x22, 0x4c, 0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76,
                0x16, 0xed,
            ]
        );
        assert_eq!(
            ID3D12_FENCE,
            [
                0xcf, 0x3d, 0x75, 0x0a, 0xd8, 0xc4, 0x91, 0x4b, 0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9,
                0x5a, 0x76,
            ]
        );
        assert_eq!(IID_IUNKNOWN[8..], [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
    }

    #[test]
    fn allocator_and_command_list_interfaces_match_the_observed_guids() {
        assert_eq!(
            ID3D12_COMMAND_ALLOCATOR,
            [
                0xe4, 0xde, 0x02, 0x61, 0x59, 0xaf, 0x09, 0x4b, 0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0,
                0x9b, 0x24,
            ]
        );
        assert_eq!(
            ID3D12_COMMAND_LIST_X,
            [
                0x90, 0x78, 0x82, 0xc3, 0x24, 0x40, 0x4c, 0x47, 0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc,
                0x48, 0x74,
            ]
        );
        assert_eq!(
            ID3D12_GRAPHICS_COMMAND_LIST,
            [
                0x0f, 0x0d, 0x16, 0x5b, 0x1b, 0xac, 0x85, 0x41, 0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5,
                0xa4, 0x55,
            ]
        );
        assert_eq!(
            ID3D12_DMA_COMMAND_LIST,
            [
                0xb9, 0x77, 0xbc, 0x30, 0x79, 0x83, 0x25, 0x4b, 0x95, 0xde, 0xb8, 0x58, 0x8c, 0x42,
                0x27, 0x5d,
            ]
        );
        assert_eq!(XBOX_COMMAND_LIST_TYPE_DMA, 0x10);
        assert_eq!(normalize_command_list_type(0x10), 3);
        assert_eq!(normalize_command_list_type(1), 1);
    }

    #[test]
    fn allocator_and_list_vtables_keep_the_observed_lifecycle_slots() {
        assert_eq!(ALLOCATOR_SLOT_COUNT, 9);
        assert_eq!(ALLOCATOR_METHODS[0], "D3D12CommandAllocatorQueryInterface");
        assert_eq!(ALLOCATOR_METHODS[8], "D3D12CommandAllocatorReset");
        assert_eq!(COMMAND_LIST_SLOT_COUNT, 133);
        assert_eq!(COMMAND_LIST_METHODS[0], "D3D12CommandListQueryInterface");
        assert_eq!(COMMAND_LIST_METHODS[9], "D3D12CommandListClose");
        assert_eq!(COMMAND_LIST_METHODS[10], "D3D12CommandListReset");
        assert_eq!(COMMAND_LIST_METHODS[131], "D3D12CommandListSlot131");
        assert_eq!(COMMAND_LIST_METHODS[132], "D3D12CommandListSlot132");
        assert_eq!(
            allocator_argument_count("D3D12CommandAllocatorReset"),
            Some(1)
        );
        assert_eq!(
            command_list_argument_count("D3D12CommandListClose"),
            Some(1)
        );
        assert_eq!(
            command_list_argument_count("D3D12CommandListReset"),
            Some(3)
        );
        assert_eq!(QUEUE_SLOT_COUNT, 38);
        assert_eq!(QUEUE_METHODS[3], "D3D12CommandQueueGetPrivateData");
        assert_eq!(QUEUE_METHODS[4], "D3D12CommandQueueSetPrivateData");
        assert_eq!(QUEUE_METHODS[5], "D3D12CommandQueueSetPrivateDataInterface");
        assert_eq!(QUEUE_METHODS[14], "D3D12CommandQueueUnsupported");
        assert_eq!(QUEUE_METHODS[16], "D3D12CommandQueueSignal");
        assert_eq!(QUEUE_METHODS[17], "D3D12CommandQueueWait");
        assert_eq!(QUEUE_METHODS[18], "D3D12CommandQueueGetTimestampFrequency");
        assert_eq!(QUEUE_METHODS[19], "D3D12CommandQueueGetClockCalibration");
        assert_eq!(QUEUE_METHODS[20], "D3D12CommandQueueGetDesc");
        assert_eq!(QUEUE_METHODS[23], "D3D12CommandQueueSuspendX");
        assert_eq!(QUEUE_METHODS[24], "D3D12CommandQueueResumeX");
        assert_eq!(QUEUE_METHODS[25], "D3D12CommandQueueSignalX");
        assert_eq!(QUEUE_METHODS[31], "D3D12CommandQueueCopyPageMappingsBatchX");
        assert_eq!(QUEUE_METHODS[32], "D3D12CommandQueuePresentX");
        assert_eq!(QUEUE_METHODS[35], "D3D12CommandQueueExecuteCommandListsX");
        assert_eq!(QUEUE_METHODS[37], "D3D12CommandQueueUnsupported");
        assert_eq!(queue_argument_count("D3D12CommandQueueSuX"), None);
        assert_eq!(queue_argument_count("D3D12CommandQueueSuspendX"), Some(2));
        assert_eq!(queue_argument_count("D3D12CommandQueueResumeX"), Some(1));
        assert_eq!(queue_argument_count("D3D12CommandQueueSignalX"), Some(4));
        assert_eq!(queue_argument_count("D3D12CommandQueuePresentX"), Some(4));
        assert_eq!(
            queue_argument_count("D3D12CommandQueueExecuteCommandListsX"),
            Some(5)
        );
        assert_eq!(
            queue_argument_count("D3D12CommandQueueUnsupported"),
            Some(8)
        );
    }

    #[test]
    fn console_command_list_descriptor_validates_type_and_node_without_guessing_fields() {
        let mut bytes = [0_u8; CONSOLE_COMMAND_LIST_DESC_BYTES];
        bytes[0..4].copy_from_slice(&0_u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&1_u32.to_le_bytes());
        let desc = ConsoleCommandListDesc::parse(&bytes);
        assert_eq!(desc.list_type, 0);
        assert_eq!(desc.node_mask, 1);
        assert!(desc.validate().is_ok());
        assert_eq!(desc.type_name(), "DIRECT");

        bytes[0..4].copy_from_slice(&1_u32.to_le_bytes());
        let bundle = ConsoleCommandListDesc::parse(&bytes);
        assert!(bundle.validate().is_ok());
        assert_eq!(bundle.type_name(), "BUNDLE");
        bytes[0..4].copy_from_slice(&4_u32.to_le_bytes());
        let video = ConsoleCommandListDesc::parse(&bytes);
        assert!(video.validate().is_ok());
        assert!(video.is_video());
        assert_eq!(video.type_name(), "VIDEO_DECODE");
        bytes[0..4].copy_from_slice(&6_u32.to_le_bytes());
        assert_eq!(
            ConsoleCommandListDesc::parse(&bytes).type_name(),
            "VIDEO_ENCODE"
        );
        bytes[0..4].copy_from_slice(&7_u32.to_le_bytes());
        assert!(ConsoleCommandListDesc::parse(&bytes).validate().is_err());
        bytes[0..4].copy_from_slice(&XBOX_COMMAND_LIST_TYPE_DMA.to_le_bytes());
        bytes[8..12].copy_from_slice(&1_u32.to_le_bytes());
        let dma = ConsoleCommandListDesc::parse(&bytes);
        assert_eq!(dma.list_type, 3);
        assert_eq!(dma.type_name(), "COPY");
        assert!(dma.is_copy());
        assert!(dma.validate().is_ok());
        bytes[0..4].copy_from_slice(&2_u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&2_u32.to_le_bytes());
        assert!(ConsoleCommandListDesc::parse(&bytes).validate().is_err());
    }

    #[test]
    fn the_observed_slot_nine_is_named_and_unsupported() {
        assert_eq!(DEVICE_METHODS[9], "D3D12CreateCommandAllocator");
        assert!(is_device_method("D3D12CreateCommandAllocator"));
        assert_eq!(argument_count("D3D12CreateCommandAllocator"), Some(4));
    }

    #[test]
    fn observed_version_is_read_from_its_real_offset() {
        let mut bytes = [0_u8; CREATE_PARAMETERS_BYTES as usize];
        bytes[0..4].copy_from_slice(&SDK_VERSION.to_le_bytes());
        assert_eq!(
            CreateParameters::parse(&bytes),
            CreateParameters {
                version: SDK_VERSION
            }
        );
    }

    #[test]
    fn queue_flags_use_the_canonical_timeout_bit_and_console_types_normalize() {
        let mut desktop = [0_u8; QUEUE_DESC_BYTES];
        desktop[8..12].copy_from_slice(&COMMAND_QUEUE_FLAG_DISABLE_GPU_TIMEOUT.to_le_bytes());
        let desc = QueueDesc::parse(&desktop);
        assert_eq!(desc.flags, COMMAND_QUEUE_FLAG_DISABLE_GPU_TIMEOUT);
        assert!(desc.validate().is_ok());

        desktop[8..12].copy_from_slice(&2_u32.to_le_bytes());
        assert!(QueueDesc::parse(&desktop).validate().is_err());

        desktop[8..12].copy_from_slice(&0_u32.to_le_bytes());
        desktop[4..8].copy_from_slice(&100_i32.to_le_bytes());
        assert!(QueueDesc::parse(&desktop).validate().is_ok());
        desktop[4..8].copy_from_slice(&1_i32.to_le_bytes());
        assert!(QueueDesc::parse(&desktop).validate().is_err());

        let mut console = [0_u8; 32];
        console[0..4].copy_from_slice(&0x10_u32.to_le_bytes());
        console[8..12].copy_from_slice(&1_u32.to_le_bytes());
        console[12..16].copy_from_slice(&7_u32.to_le_bytes());
        let desc = QueueDesc::parse_console(&console);
        assert_eq!(desc.list_type, 3);
        assert_eq!(desc.flags, COMMAND_QUEUE_FLAG_DISABLE_GPU_TIMEOUT);
        assert_eq!(desc.node_mask, 0);

        console[0..4].copy_from_slice(&2_u32.to_le_bytes());
        assert_eq!(QueueDesc::parse_console(&console).list_type, 2);
    }

    #[test]
    fn resource_states_and_barrier_records_validate_published_values() {
        assert!(resource_state_is_valid(RESOURCE_STATE_COMMON));
        assert!(resource_state_is_valid(
            RESOURCE_STATE_COMMON | RESOURCE_STATE_COPY_DEST
        ));
        assert!(!resource_state_is_valid(0x4000_0000));
        assert!(buffer_state_is_valid(
            RESOURCE_STATE_COMMON | RESOURCE_STATE_COPY_SOURCE
        ));
        assert!(!buffer_state_is_valid(RESOURCE_STATE_RENDER_TARGET));
        assert!(!buffer_state_is_valid(RESOURCE_STATE_DEPTH_WRITE));
        assert!(!buffer_state_is_valid(RESOURCE_STATE_RESOLVE_DEST));

        let mut bytes = [0_u8; RESOURCE_BARRIER_BYTES];
        bytes[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
        bytes[16..20].copy_from_slice(&0_u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&RESOURCE_STATE_COMMON.to_le_bytes());
        bytes[24..28].copy_from_slice(&RESOURCE_STATE_COPY_DEST.to_le_bytes());
        assert_eq!(
            ResourceBarrier::parse(&bytes),
            Ok(ResourceBarrier::Transition {
                resource: 0x1000,
                subresource: 0,
                before: RESOURCE_STATE_COMMON,
                after: RESOURCE_STATE_COPY_DEST,
                flags: 0,
            })
        );
        bytes[4..8].copy_from_slice(&RESOURCE_BARRIER_FLAG_BEGIN_ONLY.to_le_bytes());
        assert_eq!(
            ResourceBarrier::parse(&bytes),
            Ok(ResourceBarrier::Transition {
                resource: 0x1000,
                subresource: 0,
                before: RESOURCE_STATE_COMMON,
                after: RESOURCE_STATE_COPY_DEST,
                flags: RESOURCE_BARRIER_FLAG_BEGIN_ONLY,
            })
        );
        bytes[4..8].copy_from_slice(
            &(RESOURCE_BARRIER_FLAG_BEGIN_ONLY | RESOURCE_BARRIER_FLAG_END_ONLY).to_le_bytes(),
        );
        assert!(ResourceBarrier::parse(&bytes).is_err());
        bytes[4..8].copy_from_slice(&0x4_u32.to_le_bytes());
        assert!(ResourceBarrier::parse(&bytes).is_err());
        bytes[4..8].copy_from_slice(&0_u32.to_le_bytes());
        bytes[0..4].copy_from_slice(&9_u32.to_le_bytes());
        assert!(ResourceBarrier::parse(&bytes).is_err());
        bytes[0..4].copy_from_slice(&RESOURCE_BARRIER_TYPE_TRANSITION.to_le_bytes());
        bytes[8..16].copy_from_slice(&0_u64.to_le_bytes());
        assert!(ResourceBarrier::parse(&bytes).is_err());
        bytes[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
        bytes[24..28].copy_from_slice(&0x4000_0000_u32.to_le_bytes());
        assert!(ResourceBarrier::parse(&bytes).is_err());

        let mut aliasing = [0_u8; RESOURCE_BARRIER_BYTES];
        aliasing[0..4].copy_from_slice(&RESOURCE_BARRIER_TYPE_ALIASING.to_le_bytes());
        assert!(ResourceBarrier::parse(&aliasing).is_err());
        aliasing[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
        assert!(ResourceBarrier::parse(&aliasing).is_ok());
        aliasing[4..8].copy_from_slice(&RESOURCE_BARRIER_FLAG_BEGIN_ONLY.to_le_bytes());
        assert!(ResourceBarrier::parse(&aliasing).is_err());

        let mut uav = [0_u8; RESOURCE_BARRIER_BYTES];
        uav[0..4].copy_from_slice(&RESOURCE_BARRIER_TYPE_UAV.to_le_bytes());
        assert_eq!(
            ResourceBarrier::parse(&uav),
            Ok(ResourceBarrier::Uav { resource: 0 })
        );
        uav[4..8].copy_from_slice(&XBOX_RESOURCE_BARRIER_FLAG_PREVENT_PIPELINE_FLUSH.to_le_bytes());
        assert_eq!(
            ResourceBarrier::parse(&uav),
            Ok(ResourceBarrier::Uav { resource: 0 })
        );
    }

    #[test]
    fn gpu_va_ranges_register_lookup_and_unregister_without_overlap() {
        let mut state = State::new();
        assert!(state.set_virtual_memory_segments(3).is_ok());
        assert!(state.set_virtual_memory_segments(3).is_ok());
        assert!(state.set_virtual_memory_segments(4).is_err());
        assert_eq!(state.status().virtual_memory_segments, Some(3));
        assert!(state.register_gpu_range(0x1000, 0x10000, 0x1000).is_ok());
        assert!(state.register_gpu_range(0x2000, 0x11000, 0x800).is_ok());
        assert_eq!(state.gpu_resource_at(0x10000, 0x1000), Some(0x1000));
        assert_eq!(state.gpu_resource_at(0x10800, 0x800), Some(0x1000));
        assert_eq!(state.gpu_resource_at(0x10c00, 0x800), None);
        assert_eq!(state.gpu_resource_at(0x11800, 0x1), None);
        assert!(state.register_gpu_range(0x3000, 0x10f00, 0x400).is_err());
        assert!(state.register_gpu_range(0x3000, 0x11500, 0x100).is_err());
        assert!(state.register_gpu_range(0x3000, 0, 0x100).is_err());
        assert!(state
            .register_gpu_range(0x3000, u64::MAX - 8, 0x100)
            .is_err());
        let status = state.status();
        assert_eq!(status.gpu_va_ranges, 2);
        assert_eq!(status.gpu_va_bytes, 0x1800);
        state.unregister_gpu_range(0x1000);
        assert_eq!(state.gpu_resource_at(0x10000, 0x1000), None);
        assert_eq!(state.gpu_resource_at(0x11000, 0x800), Some(0x2000));
        let status = state.status();
        assert_eq!(status.gpu_va_ranges, 1);
        assert_eq!(status.gpu_va_bytes, 0x800);
    }

    fn texture_desc(format: u32, flags: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 64,
            height: 64,
            depth_or_array: 1,
            mip_levels: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags,
        }
    }

    #[test]
    fn render_target_and_present_format_validation_rejects_bad_combinations() {
        assert!(texture_desc(28, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            .validate_usage()
            .is_ok());
        assert!(texture_desc(87, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            .validate_present_target()
            .is_ok());
        assert!(texture_desc(10, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            .validate_present_target()
            .is_ok());
        assert!(texture_desc(24, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            .validate_present_target()
            .is_ok());
        for srgb in [29, 91] {
            assert!(render_target_format_supported(srgb));
            assert!(!present_format_supported(srgb));
            assert!(texture_desc(srgb, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
                .validate_present_target()
                .is_err());
        }
        assert!(texture_desc(87, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            .validate_usage()
            .is_ok());
        assert!(texture_desc(
            28,
            RESOURCE_FLAG_ALLOW_RENDER_TARGET | RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
        )
        .validate_usage()
        .is_err());
        assert!(texture_desc(87, RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
            .validate_usage()
            .is_err());
        assert!(texture_desc(40, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            .validate_usage()
            .is_err());
        assert!(texture_desc(40, RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            .validate_usage()
            .is_err());
        assert!(texture_desc(71, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            .validate_usage()
            .is_err());
        assert!(texture_desc(71, 0).validate_usage().is_ok());
        assert!(texture_desc(28, 0).validate_present_target().is_err());
        assert!(texture_desc(71, RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            .validate_present_target()
            .is_err());
        let mut array = texture_desc(28, RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        array.depth_or_array = 2;
        assert!(array.validate_present_target().is_err());
        let mut mips = texture_desc(28, RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        mips.mip_levels = 2;
        assert!(mips.validate_present_target().is_err());
        let mut msaa = texture_desc(28, RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        msaa.sample_count = 4;
        assert!(msaa.validate_present_target().is_err());
        let mut buffer = texture_desc(28, RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        buffer.dimension = 1;
        assert!(buffer.validate_usage().is_err());
        assert!(buffer.validate_present_target().is_err());
    }

    #[test]
    fn present_plane_parser_reads_the_x64_layout_and_validates_supported_fields() {
        let mut raw = [0_u8; XBOX_PRESENT_PLANE_BYTES];
        raw[0..8].copy_from_slice(&0x1122_3344_5566_7788_u64.to_le_bytes());
        raw[8..12].copy_from_slice(&1_u32.to_le_bytes());
        raw[16..24].copy_from_slice(&0x2000_u64.to_le_bytes());
        raw[32..40].copy_from_slice(&0x3000_u64.to_le_bytes());
        raw[40..44].copy_from_slice(&12_u32.to_le_bytes());
        raw[44..48].copy_from_slice(&2_u32.to_le_bytes());
        raw[48..52].copy_from_slice(&3_u32.to_le_bytes());
        raw[56..64].copy_from_slice(&0x4000_u64.to_le_bytes());
        raw[64..68].copy_from_slice(&7_u32.to_le_bytes());
        let plane = XboxPresentPlane::parse(&raw);
        assert_eq!(plane.token, 0x1122_3344_5566_7788);
        assert_eq!(plane.resource_count, 1);
        assert_eq!(plane.resources, 0x2000);
        assert_eq!(plane.dest_placement, 0x3000);
        assert_eq!(plane.color_space, 12);
        assert_eq!(plane.scale_filter, 2);
        assert_eq!(plane.extended_desc_count, 3);
        assert_eq!(plane.extended_descs, 0x4000);
        assert_eq!(plane.flags, 7);
        assert!(plane.validate_supported().is_err());

        let mut ok = [0_u8; XBOX_PRESENT_PLANE_BYTES];
        ok[8..12].copy_from_slice(&1_u32.to_le_bytes());
        ok[16..24].copy_from_slice(&0x2000_u64.to_le_bytes());
        let plane = XboxPresentPlane::parse(&ok);
        assert!(plane.validate_supported().is_ok());
        let mut no_resource = ok;
        no_resource[8..12].copy_from_slice(&0_u32.to_le_bytes());
        assert_eq!(
            XboxPresentPlane::parse(&no_resource).validate_supported(),
            Err("PresentX plane has no resource")
        );
        let mut null_array = ok;
        null_array[16..24].copy_from_slice(&0_u64.to_le_bytes());
        assert_eq!(
            XboxPresentPlane::parse(&null_array).validate_supported(),
            Err("PresentX plane resource array pointer is null")
        );
    }

    #[test]
    fn present_trace_summary_reports_every_frame_field() {
        let trace = PresentTrace {
            sequence: 1,
            frame_token: 0xabc,
            queue: 0x100,
            resource: 0x200,
            width: 16,
            height: 8,
            format: 28,
            format_name: format_name(28),
            color_space: 0,
            checksum: 0x1234,
            first_pixel: [255, 0, 0, 255],
        };
        let summary = trace.summary();
        assert!(summary.contains("PresentX frame=1"));
        assert!(summary.contains("token=0xabc"));
        assert!(summary.contains("queue=0x100"));
        assert!(summary.contains("resource=0x200"));
        assert!(summary.contains("16x8 RGBA8Unorm"));
        assert!(summary.contains("checksum=0x0000000000001234"));
        assert!(summary.contains("first_pixel=(255,0,0,255)"));
    }

    #[test]
    fn present_rect_placement_and_parameters_validate_title_shape() {
        let mut raw_rect = [0_u8; XBOX_PRESENT_RECT_BYTES];
        raw_rect[8..12].copy_from_slice(&16_i32.to_le_bytes());
        raw_rect[12..16].copy_from_slice(&16_i32.to_le_bytes());
        let full = XboxPresentRect::parse(&raw_rect);
        assert!(full.is_well_formed(16, 16));
        assert!(full.is_full_frame(16, 16));
        assert!(!full.is_full_frame(32, 32));
        let mut cropped = raw_rect;
        cropped[8..12].copy_from_slice(&8_i32.to_le_bytes());
        let cropped = XboxPresentRect::parse(&cropped);
        assert!(cropped.is_well_formed(16, 16));
        assert!(!cropped.is_full_frame(16, 16));
        let mut outside = raw_rect;
        outside[8..12].copy_from_slice(&17_i32.to_le_bytes());
        assert!(!XboxPresentRect::parse(&outside).is_well_formed(16, 16));
        let mut negative = raw_rect;
        negative[0..4].copy_from_slice(&(-1_i32).to_le_bytes());
        assert!(!XboxPresentRect::parse(&negative).is_well_formed(16, 16));

        let mut raw_placement = [0_u8; XBOX_PRESENT_PLACEMENT_BYTES];
        raw_placement[8..12].copy_from_slice(&1.0_f32.to_le_bytes());
        raw_placement[12..16].copy_from_slice(&1.0_f32.to_le_bytes());
        let identity = XboxPresentPlacement::parse(&raw_placement);
        assert!(identity.is_well_formed());
        assert!(identity.is_full_output());
        let mut scaled = raw_placement;
        scaled[8..12].copy_from_slice(&0.5_f32.to_le_bytes());
        let scaled = XboxPresentPlacement::parse(&scaled);
        assert!(scaled.is_well_formed());
        assert!(!scaled.is_full_output());
        let mut nan = raw_placement;
        nan[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(!XboxPresentPlacement::parse(&nan).is_well_formed());

        let params = XboxPresentParameters::parse(&[0_u8; XBOX_PRESENT_PARAMETERS_BYTES]);
        assert!(params.threshold_is_valid());
        assert!(params.validate_supported().is_ok());
        let mut raw_flags = [0_u8; XBOX_PRESENT_PARAMETERS_BYTES];
        raw_flags[24..28].copy_from_slice(&1_u32.to_le_bytes());
        assert!(XboxPresentParameters::parse(&raw_flags)
            .validate_supported()
            .is_err());
        let mut raw_threshold = [0_u8; XBOX_PRESENT_PARAMETERS_BYTES];
        raw_threshold[0..4].copy_from_slice(&101.0_f32.to_le_bytes());
        let params = XboxPresentParameters::parse(&raw_threshold);
        assert!(!params.threshold_is_valid());
        assert!(params.validate_supported().is_err());
        let mut raw_views = [0_u8; XBOX_PRESENT_PARAMETERS_BYTES];
        raw_views[4..8].copy_from_slice(&2_u32.to_le_bytes());
        assert!(XboxPresentParameters::parse(&raw_views)
            .validate_supported()
            .is_err());
    }

    #[test]
    fn frame_clock_slots_are_named_and_record_the_title_cadence() {
        assert_eq!(
            &DEVICE_METHODS[78..=81],
            [
                "D3D12SetFrameIntervalX",
                "D3D12ScheduleFrameEventX",
                "D3D12WaitFrameEventX",
                "D3D12GetFrameStatisticsX",
            ]
        );
        assert_eq!(argument_count("D3D12SetFrameIntervalX"), Some(5));
        assert_eq!(argument_count("D3D12ScheduleFrameEventX"), Some(5));
        assert_eq!(argument_count("D3D12WaitFrameEventX"), Some(6));
        assert_eq!(argument_count("D3D12GetFrameStatisticsX"), Some(5));

        let mut state = State::new();
        assert_eq!(state.set_frame_interval(33_333, 3), FRAME_CLOCK_S_FALSE);
        assert_eq!(state.frame_interval_us, Some(33_333));
        assert_eq!(state.frame_periodicity, Some(3));
        assert!(!state.frame_clock_active);
        assert_eq!(state.schedule_frame_event(2, 0, false), FRAME_E_INVALIDARG);
        assert_eq!(state.schedule_frame_event(0, 0, false), FRAME_CLOCK_STARTED);
        assert!(state.frame_clock_active);
        assert_eq!(state.frame_clock_started, 1);
        assert_eq!(state.schedule_frame_event(2, 0, false), FRAME_CLOCK_S_FALSE);
        assert_eq!(state.frame_events_scheduled, 2);
        assert_eq!(state.schedule_frame_event(9, 0, false), FRAME_E_INVALIDARG);
        assert_eq!(state.schedule_frame_event(0, 0, true), FRAME_CLOCK_S_FALSE);
        assert_eq!(state.frame_events_unscheduled, 1);
        assert!(!state.frame_events[0].scheduled);

        assert_eq!(state.set_frame_interval(1_000_001, 1), FRAME_E_INVALIDARG);
        assert_eq!(state.set_frame_interval(33_333, 0), FRAME_E_INVALIDARG);
        assert_eq!(state.set_frame_interval(0, 0), FRAME_CLOCK_S_FALSE);
        assert!(!state.frame_clock_active);
        assert!(!state.frame_events[2].scheduled);
        assert_eq!(state.schedule_frame_event(0, 0, false), FRAME_E_INVALIDARG);
    }

    #[test]
    fn frame_clock_issues_tokens_and_reports_origin_and_flip_statistics() {
        let mut state = State::new();
        assert_eq!(state.set_frame_interval(33_333, 3), FRAME_CLOCK_S_FALSE);
        assert_eq!(state.schedule_frame_event(0, 0, false), FRAME_CLOCK_STARTED);
        assert_eq!(state.schedule_frame_event(2, 0, false), FRAME_CLOCK_S_FALSE);
        assert_eq!(state.wait_frame_event(2, 0, 900), (0, None));
        let (hresult, first) = state.wait_frame_event(0, 0, 1_000);
        assert_eq!(hresult, 0);
        let first = first.expect("origin token");
        let (_, second) = state.wait_frame_event(0, 0, 5_000);
        let second = second.expect("second origin token");
        assert!(second > first);
        assert_eq!(state.frame_tokens_issued, 2);
        assert_eq!(state.frame_waits, 3);

        let stats = state.frame_statistics(first).expect("known token");
        assert_eq!(stats.kind, 0);
        assert_eq!(stats.origin_qpc, 1_000);
        assert_eq!(
            stats.flip_qpc, 1_000,
            "an unflipped frame reports its origin"
        );
        state.mark_frame_flipped(first, 1_200);
        state.mark_frame_flipped(first, 1_300);
        assert_eq!(state.frames_flipped, 1);
        let stats = state.frame_statistics(first).expect("flipped token");
        assert_eq!(stats.flip_qpc, 1_200, "the first flip time is kept");
        assert!(state.frame_statistics(0xdead_beef).is_err());
        assert_eq!(state.frame_statistics_calls, 3);
        assert!(state.last_frame_error.is_some());
    }

    #[test]
    fn h_gfx_frame_clock_text_reports_only_observed_clock_state() {
        let mut untouched = State::new();
        assert_eq!(untouched.status().frame_clock_h_gfx_text(), "");
        assert_eq!(
            untouched.set_frame_interval(1_000_001, 1),
            FRAME_E_INVALIDARG
        );
        assert!(untouched
            .status()
            .frame_clock_h_gfx_text()
            .contains("error=SetFrameIntervalX rejected interval=1000001 us periodicity=1"));
        let mut statistics_only = State::new();
        assert!(statistics_only.frame_statistics(0xdead_beef).is_err());
        let text = statistics_only.status().frame_clock_h_gfx_text();
        assert!(text.contains("statistics=1"), "{text}");
        assert!(
            text.contains("error=GetFrameStatisticsX has no record"),
            "{text}"
        );

        let mut state = State::new();
        assert_eq!(state.set_frame_interval(33_333, 3), FRAME_CLOCK_S_FALSE);
        assert_eq!(state.schedule_frame_event(0, 0, false), FRAME_CLOCK_STARTED);
        let (hresult, token) = state.wait_frame_event(0, 0, 1_000);
        assert_eq!(hresult, 0);
        assert!(token.is_some());
        let text = state.status().frame_clock_h_gfx_text();
        assert_eq!(
            text,
            "; frame clock interval_us=33333 periodicity=3 active=true starts=1 scheduled=1 unscheduled=0 waits=1 tokens=1 statistics=0 flipped=0 error=none"
        );
        state.mark_frame_flipped(token.expect("token"), 1_200);
        let _ = state.frame_statistics(token.expect("token"));
        assert_eq!(
            state.status().frame_clock_h_gfx_text(),
            "; frame clock interval_us=33333 periodicity=3 active=true starts=1 scheduled=1 unscheduled=0 waits=1 tokens=1 statistics=1 flipped=1 error=none"
        );
        assert!(state.frame_statistics(0xdead_beef).is_err());
        assert!(state
            .status()
            .frame_clock_h_gfx_text()
            .contains("error=GetFrameStatisticsX has no record for frame token 0xdeadbeef"));
    }

    #[test]
    fn frame_clock_timeout_and_unschedule_are_explicit() {
        let mut state = State::new();
        assert_eq!(state.set_frame_interval(33_333, 3), FRAME_CLOCK_S_FALSE);
        let (hresult, token) = state.wait_frame_event(0, 0, 100);
        assert_eq!(hresult, FRAME_CLOCK_S_FALSE);
        assert!(token.is_none());
        assert!(state
            .last_frame_error
            .as_deref()
            .unwrap()
            .contains("not scheduled"));
        let (hresult, token) = state.wait_frame_event(0, 2, 200);
        assert_eq!(hresult, FRAME_CLOCK_S_FALSE);
        assert!(token.is_some(), "flag bit 1 issues a token on timeout");
        assert_eq!(state.wait_frame_event(7, 0, 0).0, FRAME_E_INVALIDARG);
        assert_eq!(state.schedule_frame_event(0, 0, false), FRAME_CLOCK_STARTED);
        assert_eq!(state.schedule_frame_event(0, 0, true), FRAME_CLOCK_S_FALSE);
        assert_eq!(state.wait_frame_event(0, 0, 300).0, FRAME_CLOCK_S_FALSE);
    }
}
