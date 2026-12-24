# GTA VI Xbox runtime status — 2026-12-05

> **Naming note (2026-12-07):** the Xbox layer formerly called **VX** is now **VORTEX**
> (Virtualized Orchestration Runtime for Translated EXecution). This report keeps the name used at
> the time; code identifiers, environment variables and cache paths are unchanged.

This is an evidence report for the read-only package at
`/Volumes/T7 Shield/PS5/GTA6`. It records what the runtime actually did and where it stopped. It
does not claim that GTA VI is playable or that Xbox services are emulated. A genuine Metal-backed
D3D12.X device, real buffer/texture resources, real DIRECT/COMPUTE/COPY command queues, real
`MTLSharedEvent`-backed fences, real command allocators and command-list lifecycle objects, and
one real GTA VI RDNA image-copy shader compiled and dispatched through Metal now exist on the
native ARCANE path; resource-barrier and buffer-copy command-list operations now execute, and a
single-plane `PresentX` can sample a committed render target into a shared Metal drawable (the
console swap-chain equivalent), and `xbox-start --window` can show that frame in a Metal window.
A two-plane `PresentX` can also composite a full-output base plane with a sub-rect,
premultiplied-alpha overlay plane into an offscreen Metal target, and the GTA VI title itself now
produces two-plane `PresentX` frames offscreen (checksum only; `xbox-start --window` can show the
latest presented frame in a Metal window). Command-list state recording, render-target clears,
value writes, pipeline-state creation with native GFX10 stage decoding, and DirectStorage queue
requests now run; guest draw lowering, GFX10→MSL shader translation and execution, and a title
boot-screen or complete game frame still do not exist. Earlier dated sections below are
historical; the newest section above states the current boundary.

## Two-plane `PresentX` frame, high-byte register fix and R8_UINT format (2026-12-22)

The title completed its first real two-plane `PresentX` frame. `D3D12CommandQueuePresentX`
(slot 118) now accepts one or two planes in any resource state, because the console runtime owns
the display transition; previously it accepted only one plane and required state `COMMON`, while
the title's first frame arrived with plane 0 in state `0xc0` and plane 1 in state `0x8` (both
rejected with `E_INVALIDARG`). Plane 0 must cover the full output; plane 1 may carry a sub-rect
placement. The Metal backend gained `present_two_planes_offscreen`, which draws the base plane to
the whole target and then draws the overlay with premultiplied-alpha blending (source `One`,
destination `OneMinusSourceAlpha`) through a scaled viewport. Cropped source rects and non-zero
colour spaces still return `E_NOTIMPL`. New focused tests cover the two-plane offscreen blend
(`present_two_planes_offscreen_blends_the_overlay_with_optional_placement`) and the D3D12
probe path (`d3d12_two_plane_present_probe_blends_the_overlay_plane`).

The first full run to use this handler (iter45) reported
`PresentX frame=1 token=0x1 queue=0x14b1d0000 resource=0x14b490000 planes=2 1920x1080 RGBA8Unorm
checksum=0x943d4ba54321c325 first_pixel=(255,0,255,255)`: plane 0 was a 1920x1080 `RGBA8_UNORM`
render target in state `0xc0`, and plane 1 was a 3840x2160 `RGBA8_UNORM` target with flags `0x5`
in state `0x8`. `D3D12CommandQueuePresentX` returned `S_OK` and the title continued. The same
run created a placed `A8_UNORM` (DXGI format 65) texture; that format is now accepted as a
console render-target format in metadata (`render_target_format_supported`,
`format_pixel_format` = `A8Unorm`, `format_name` = `A8Unorm`) while its native Metal texture is
created without the Metal render-target usage bit, because Metal `A8Unorm` is filter-only on
Apple GPUs.

The allocator stall of iter42/43 was an interpreter defect, not a title bug: `read_register` and
`write_register` in `arcane-cpu` mapped `AH`, `CH`, `DH` and `BH` to `registers[4..7]` instead of
the low bytes of `RAX`..`RBX`. A `movzx eax, ah` in the free-list bitmap lookup therefore read
`AH` from `RSP` (`0x78`), selected free-list bucket 16, and returned a null slot. High-byte
registers now read and write their parent registers; focused tests cover the register mapping
(`high_byte_registers_read_and_write_their_parent_registers`) and the free-list bucket lookup
(`pool_bucket_lookup_sequence_finds_the_lowest_set_bit`).

After the frame, iter45 stopped at `0x14538eedf` on unsupported opcode `0x02` with bytes
`c4 e2 79 02 c0`, which is `vphaddd xmm0, xmm0, xmm0` executed twice to sum four weighted hash
lanes. The VEX path now implements `VPHADDD` (`66 0F 38 02`, 128-bit and 256-bit): adjacent
dwords are added with wrapping per 128-bit lane, the first two results coming from `vvvv` and the
next two from `r/m`. Focused tests cover distinct lanes, the guest's double self-add
(`vex_horizontal_add_dwords_sums_adjacent_lanes`) and the per-256-bit-lane split
(`vex_horizontal_add_dwords_operates_per_256_bit_lane`).

Iter47 (about 805 seconds, 386,890,898 instructions) passed the hash site and created placed
640x360 `R32_UINT` (format 42) and 640x360 `R11G11B10_FLOAT` (format 26, five mips) UAV textures,
raising the totals to 22 resources and 13 live textures, then stopped at `0x140cc2834` (guest
`int3`) after rejecting a 320x180 `R8_UINT` (format 62) texture requested with render-target and
UAV flags (`0x5`) at `0x9b5390000`. Format 62 is now accepted as a console render-target format
(`format_pixel_format` = `R8Uint`, `format_name` = `R8Uint`, in `render_target_format_supported`)
with a test extension. Iter48 passed that request and created a 1280x720 depth texture at GPU
address `0xc3a000000` (format 19, typeless `R32G8X24`, mapped to `Depth32Float_Stencil8`) with
flags `0x4000002`; the `0x04000000` bit is one of the console compression/texture-compatibility
hints (DCC/HTILE class), which this runtime has no state to preserve, so console hint bits above
the PC usage bits are now dropped before the PC flags are validated, both for placed textures
and for the committed-resource3 path (mask `0x84f0_0000`). The run stopped at `0x145707b8c`
(guest `int3`) on that rejection.

Iter49 (386,586,085 instructions, 796,883 ms execute, exit 0) passed the depth texture and
created 26 resources in total (10 live buffers, 16 live textures). After the same two-plane
`PresentX` frame it stopped at `0x140cc2834` (guest `int3`, caller `0x140cc2614`) because a
256x256 `R11G11B10_FLOAT` render target at `0x9b5450000` (format 26, flags `0x1`) was rejected:
format 26 was mapped to Metal (`RG11B10Float`) but was missing from
`render_target_format_supported`. Format 26 and its name `R11G11B10Float` were added with a test
extension. Iter50 (386,522,183 instructions, 796,792 ms) passed two format-26 targets and stopped
at the same `int3` and caller after rejecting the next 256x256 render target, `R16G16_FLOAT`
(format 34, flags `0x1`) at `0x9b5490000`. `render_target_format_supported` now accepts every
uncompressed colour format that `format_pixel_format` maps to Metal (`2..=4`, `10..=11`,
`16..=17`, `24`, `26`, `28..=30`, `34..=35`, `41..=43`, `49`, `54`, `56`, `61..=62`, `65`, `87`,
`91`), `format_name` names all of them, and the validation test checks each one plus
compressed-format rejection.

Iter51 (412,072,493 instructions, 1,113,263 ms execute, exit 0) passed all of those render
targets and reached 36 resources (11 live buffers, 25 live textures, no resource failures). It
ran the same two-plane `PresentX` frame, then the frame loop kept retrying the unsupported
device slots (slot 86 `CreatePipelineState` grew to 49,811 calls, slot 57 stayed 10,241, slot 67
42) until worker 21 stopped at `0x144fb0b03` with a guest memory fault: `guest memory at
0x80004001 cannot supply 8 bytes`. The trace shows worker 21 called fence vtable slot 12
(`D3D12FenceSlot12`, arguments `[fence=0x14b1e0000, target=2, context, flags=1]`); the runtime
returned `E_NOTIMPL` (`0x80004001`) as an unverified slot, and the guest kept that return value
as a pointer and read `[0x80004001]` (`movq (%rdi), %rdx` at `0x144fb0b03`). The guest's wait
path (`0x144fb0ad0`, called from `0x144fb0a90`/`0x144fb0a50` through the wait-table dispatcher
`0x1423cf363` -> `0x145eb2a00`) polls `[slot12(fence, target, context, flags)]` with a 56-bit
wrap comparison and treats `UINT64_MAX` as a removed device.

Console fence slot 12 is now implemented as `D3D12FenceCompletedValueAddress` (4 arguments).
Each fence allocates an 8-byte completed-value cell after its vtable, initialized to the fence's
initial value and refreshed from the native `MTLSharedEvent` value whenever slot 12 is called.
The call returns the guest address of that cell. When the guest memory adapter exposes a shared
space, the call also registers a native fence waiter for the requested target; the waiter writes
the fence's latest completed value into the cell so a polling guest thread sees the update
without calling slot 12 again. The focused queue/fence test now checks the slot-12 cell address,
its initial completed value, the same-cell reuse for a pending target, and the cell value after
a queue signal completes.

Full run iter52 (3,384,990 trace lines, exit 0) passed the fence wait: worker 21 called
`D3D12FenceCompletedValueAddress` three times for fences `0x14b240000`, `0x14b250000` and
`0x14b260000` (all with target 0), and received the value cells `0x14b2400d0`, `0x14b2500d0`
and `0x14b2600d0` (each at fence + 0xd0). Slot 86 `CreatePipelineState` grew to 50,450 calls.
The run then stopped on worker 21 at `0x1456c0178` with unsupported opcode `0x3b` and bytes
`c4 e2 71 3b e3`, which is `vpminud xmm4, xmm1, xmm3`; the stop registers had `rsp=0xa1f207c10`
and `rdi=0x100`, and the first return address on the CPU stack was `0x140433409` (`rsi=0xa02c7fc70`).
The VEX path now implements `VPMINUD` and `VPMAXUD` (`66 0F 38 3B` and `66 0F 38 3F`, 128-bit
and 256-bit) with unsigned 32-bit comparisons; `VPMINSD`/`VPMAXSD` keep their signed comparisons.
A focused test (`vex_unsigned_min_and_max_dwords_use_unsigned_comparison`) covers lanes where the
unsigned and signed results differ and checks both 128-bit and 256-bit forms.

Iter53 (exit 0, 417,633,828 instructions, 1,127,064 ms execute) passed the VPMINUD site and
created 38 resources (11 live buffers, 27 live textures, no failures), 95 compute pipeline
states, 5 fences and 625 command lists (626 closes), and completed DStorage. Worker 21 called
`D3D12FenceCompletedValueAddress` 6 times (18 trace lines), and the frame loop retried the unsupported device
slots (slot 86 `CreatePipelineState` 50,450 times with `guest_return=0x142479a8d`, slot 57
10,241, slot 67 42); command-list recording used unverified vtable slots 32 (4 calls), 71 (4),
52 (4), 72 (3), 74 (2) and the named console handlers `D3D12CommandListSlot131` (6),
`D3D12CommandListSlot132` (5) and `D3D12CommandListSlot146` (5), and `ExecuteCommandListsX`
returned `E_NOTIMPL`
for its 3 calls. The run then stopped on worker 21 at `0x140032596` with a guest memory fault
(`guest memory at 0xe1fd000000090010 cannot supply 4 bytes`), not an unsupported instruction.
The faulting instruction is `movl $0xc000b600, (%rax)` inside the engine encoder `0x140032520`,
which emits an 8-byte command packet (opcode `0xc000b600` plus a state byte) at the write cursor
`[r14+0x18]` of the buffer object `r14=[ctx+0x127c8]`. Here `ctx=0x95f274580` is the engine
delta-command context (constructor `0x145861bc0`), `r14=0x14b281950`, and `[r14+0x18]` is
`0xe1fd000000090010`, the runtime's second command-list token: the engine wrapper field holds
the runtime D3D12 command-list object (arena object from `D3D12CreateCommandListX`) instead of
an engine command-buffer object, so the encoder writes into the runtime token table. The same
field is loaded by `0x1450a6233`, which calls the list's slot 146 with
`[list, 1, wrapper+0xa0, resource, ctx]`, so the field normally holds a D3D12 command list. A
static scan found only one writer of the field (`0x14018854d`, inside the lazy-init helper
`0x140188430`), which stores the value returned by a per-context lookup keyed by an XMem shard;
that lookup calls the entry's vtable slot `+0x458` (`ResetX`, slot 139, for a runtime list).
Just before the fault the trace shows two placed `A8_UNORM` textures (2048x2048 at
`0x9b94d0000`, 1024x1024 at `0x9b98d0000`, layout `0x100`), a texture computer for each, and
`D3D12ResourceMap` on each returning `E_INVALIDARG` (the only two `D3D12ResourceMap` calls in
the run; the handler maps shared buffer resources only), then GPU reservations
`0xc3aef0000`/`0xc3afe0000`, a slot 146/52 pair, `D3D12CreateConstantBufferView`, and GPU
reservation `0xc3b010000` (size `0x9c0000`). For the next run the unverified command-list and
queue slot trace lines now print `guest_return=0x...` like the device slot line, and the CPU
fault stack dump is 1 KiB instead of 512 bytes so the return address of the failing encoder's
caller (`rsp+0x358`) is printed.

Iter54 (exit 0, 411,928,910 instructions, 1,075,872 ms execute) repeated the same stop with the
new diagnostics: 38 resources (11 live buffers, 27 live textures, no failures), 95 compute
pipeline states, 5 fences, 625 command lists (626 closes, 2 resets), 33 command-list calls (all
unsupported), 3 `ExecuteCommandListsX` calls (all `E_NOTIMPL`), the same device-slot counts
(86: 50,450; 57: 10,241; 67: 42) and the same two-plane `PresentX` frame (checksum
`0x943d4ba54321c325`). The 1 KiB stack dump captured the guest return address at `rsp+0x358`:
`0x1400bfd93`, the instruction after `call 0x140032520` at `0x1400bfd8e` in the engine
state-emit function `0x1400bfa70` (reached through thunk `0x144f54050`). The next return address
in the chain is `0x1402aad29`, after `call 0x144f54050` at `0x1402aad24` in the engine
state-apply routine `0x1402aacf0`, which indexes three static dword tables (`0x149ab3bb0`,
`0x149ab3b80`, `0x149ab3be0`) with `[ctx+0x12190]` and uses `[ctx+0x127c8]` as an engine
command-buffer object (write cursor `+0x18`, limits `+0x28`/`+0x30`, grow methods at vtable
`+0x68`/`+0xa0`/`+0x178`/`+0x3f0`); `0x1400bfa80` loads that field into `rdi` and only calls
`0x140188430` when it is zero, and `0x140032520` loads it into `r14` as the command buffer to
write. `0x140188430` binds a per-thread shard to the wrapper (`[wrapper+8]`), registers callback
`0x14555df10` with the shard allocator, looks the shard up in the global table `0x1475e7360`,
and stores the returned slot pointer at `[wrapper+0x50]` and the slot value at `[wrapper+0x48]`
(allocating a slot from the wrapper's own pool at `wrapper+0x20` when the shard is absent).
The unverified command-list slot trace lines now report the engine return addresses: slot 32
`0x144e4cac9`, slot 71 `0x144ed46aa`, slot 72 `0x142482b37`, slot 74 `0x142484b12`, slot 52
`0x1450a62de` and slot 146 `0x1450a624f`.

Iter55 (exit 0, 521,512,794 instructions, 1,127,465 ms execute) passed the encoder fault and
ran the frame loop: 226 two-plane `PresentX` frames (same checksum `0x943d4ba54321c325`), 678
queue submissions (3 per frame), 452 fence signals (last value 451), 450 frame-clock waits, 450
allocators, 625 command lists (1,076 closes, 452 resets), 38 resources, 95 compute pipeline
states and 5 shared fences, with no CPU fault. The iter53/iter54 fault was the guest
command-list object layout. The clean-room reference `pixelrush-mac`
(https://github.com/rajaryan2204/pixelrush-mac), a launcher for the WinMac-16GB engine
(https://github.com/Dhwaj1108/WinMac-16GB), documents in `crates/winmac-gpu/src/list.rs` that
the title's inlined command encoder reads the console list object directly: object header at
+0x00..+0x10, list kind at +0x10, put pointer at +0x18, write limits at +0x20..+0x40 and an
inline scratch area at +0x544/+0x548, and it keeps put and limits zero so every command takes a
vtable call. Arcane's command-list object had the token table at +0x10, so the title read the
slot-0 token as the list kind and wrote inline command bytes into the token table. The
command-list object now has a zeroed 0x960-byte console header (vtable pointer at +0x00, bits
and reference count at +0x08/+0x0c, list kind at +0x10) followed by the token table at +0x960
(object size 0xe60), with test assertions for that header. With the fix, command-list calls
arrived through the vtable: 5,633 unverified slot calls across 18 slots (72: 894, 32: 679; 71
and 52: 454 each; 74: 227; 75, 70, 50, 48, 47, 36, 34, 24, 23, 22, 21, 20 and 126: 225 each)
plus named `D3D12CommandListSlot146` calls; `ExecuteCommandListsX` still returned `E_NOTIMPL`.
The run then stopped on an unresolved import:
`api-ms-win-core-synch-l1-2-0.dll!InitializeConditionVariable` (probe token `0x14b075120`,
guest return `0xd5b363779`, args=[`962ac09f8`]) called from the shipped support DLL
`Bink2Scarlett.dll`, which is mapped at guest base `0xd5b340000`. That static import stayed
unresolved because the condition-variable exports were only wired for the dynamic
`GetProcAddress` table. `InitializeConditionVariable`, `WakeConditionVariable`,
`WakeAllConditionVariable` and `SleepConditionVariableCS` are now in the Windows bind table, so
imports of `api-ms-win-core-synch-*` bind to the existing condition-variable handler; a focused
test (`api_set_condition_variable_imports_bind_with_their_microsoft_argument_counts`) covers
the names and argument counts. The device and queue objects now also carry their console-visible
headers (device: null constant-buffer address +0x10 = 0, out-of-line flag +0x18 = 1, token
table at +0x60; queue: kind at +0x10 and description words at +0x14..+0x24, token table at
+0x40) as documented by the same reference engine (`device.rs`, `queue.rs`); iter55 ran before
those two changes.

Iter56 (exit 0, 516,600,603 instructions, 1,098,979 ms execute) passed the
`InitializeConditionVariable` import and stopped on the next unresolved import from the same
support DLL: `api-ms-win-core-processthreads-l1-1-1.dll!SetThreadIdealProcessorEx` (probe token
`0x14b0752e0`, guest return `0xd5b363aa8`, `rcx=0x1f`, `rdx=0x15b08fc38`, `r8=0`, `r15=0xd5b340000`).
It produced 214 two-plane `PresentX` frames (checksum `0x943d4ba54321c325`), 642 queue
submissions, 428 fence signals (last value 428), 427 frame-clock waits, 450 allocators, 625
command lists (1,052 closes, 428 resets), 6,425 unsupported command-list calls across 58
unsupported slots, 38 resources, 95 compute pipeline states and 5 shared fences, with no CPU
fault and the same three unsupported device slots (86, 67, 57). `SetThreadIdealProcessorEx`
(3 arguments) and `SetThreadAffinityMask` (2 arguments, also imported by `Bink2Scarlett.dll`)
are now thread exports: each guest thread records its ideal `PROCESSOR_NUMBER` group/number and
its affinity mask (copied to `OpenThread` aliases), both calls validate group 0 and the
processor count `GetLogicalProcessorInformation` reports (new shared helper
`logical_processor_count`), fail with `ERROR_INVALID_PARAMETER` or `ERROR_INVALID_HANDLE`, and
return the previous processor or previous mask. Focused tests
(`set_thread_ideal_processor_ex_records_and_reports_the_previous_processor`,
`set_thread_affinity_mask_returns_the_previous_mask_and_rejects_invalid_bits`) cover both.

Iter57 (exit 0, 515,874,921 instructions, 1,077,833 ms execute) passed both thread calls and
reached 235 two-plane `PresentX` frames (checksum `0x943d4ba54321c325`), 705 queue submissions,
470 fence signals (last value 469), 468 frame-clock waits, 450 allocators, 625 command lists
(0 open, 1,094 closes, 469 resets), 7,033 unsupported command-list calls, 38 resources, 95
compute pipeline states and 5 shared fences, with no CPU fault. The run then stopped on a
fatal error from a worker thread: the title created a `Bink2Scarlett.dll` thread (start
`0xd5b363e10`, parameter `0x962ac0e20`, handle `0x1f`, guest thread 30) and its start routine
called the unresolved import `api-ms-win-core-errorhandling-l1-1-1.dll!AddVectoredExceptionHandler`
(probe token `0x14b0751f0`, guest return `0xd5b363e97`). The Bink wrapper registers a filter at
mapped `0xd5b3423a0` (returns -1 only when `ExceptionRecord->ExceptionCode` is the MSVC
thread-name exception `0x406D1388`), calls `RaiseException(0x406D1388, 0, 6, args)` and then
`RemoveVectoredExceptionHandler`. `AddVectoredExceptionHandler`, `RemoveVectoredExceptionHandler`
and `RaiseException` now bind (Windows bind table, argument counts 2/1/4) and run in the
dispatch layer: the thread runtime keeps a per-process vectored-handler list (`First` handlers
at the front), and `RaiseException` builds `EXCEPTION_POINTERS`/`EXCEPTION_RECORD`/`CONTEXT` in
a temporary guest page (15-parameter limit), calls each handler in order through a nested
interpreter (100,000,000-instruction bound), resumes from the context on
`EXCEPTION_CONTINUE_EXECUTION` (-1) or tries the next handler on `EXCEPTION_CONTINUE_SEARCH`
(0), and stops the run with `unhandled guest exception 0x… raised at 0x…` when no handler
continues. The captured `CONTEXT` now uses the documented x64 register offsets (0x78 + 8·n,
RIP at 0xf8) instead of 16-byte slots. Focused tests
(`vectored_handlers_dispatch_raised_exceptions_and_the_context_controls_resume`,
`api_set_exception_imports_bind_with_their_microsoft_argument_counts`) cover the registry, the
thread-name exception filter, an unhandled exception stop and a context edit that resumes with
the changed `RAX`.

Iter58 (exit 0, 516,954,290 instructions, 1,106,142 ms execute) passed the Bink thread start
(`AddVectoredExceptionHandler`, `RaiseException` and `RemoveVectoredExceptionHandler` were all
called) and reached 236 two-plane `PresentX` frames (checksum `0x943d4ba54321c325`), 708 queue
submissions, 472 fence signals (last value 471), 471 frame-clock waits, 450 allocators, 625
command lists (1 open, 1,097 closes, 473 resets), 7,089 unsupported command-list calls, 44
resources (11 live buffers, 33 live textures, no failures), 95 compute pipeline states and 5
shared fences, with no CPU fault; the last method was `D3D12CommandListResetX` (`S_OK`). The
run then stopped on a fatal error from worker 9: the unresolved import
`api-ms-win-crt-convert-l1-1-0.dll!strtod` (probe token `0x14b077480`, guest return
`0x145270e4d`). The caller is the engine number parser `0x145270e30`: it calls
`strtod(str, &endptr)`, checks `*endptr` for a `#` integer suffix (then `_strtoui64` at IAT slot
`0x146794730` or `strtol` at `0x146794760`) and returns the value in XMM0. `strtod`, `strtof`
and `atof` now run in the dispatch layer (`crt_number`), writing the double or float bits into
XMM0 and the end pointer after the number; the C-locale scanner takes the longest valid prefix
(decimal with optional fraction and exponent, hex float with `p` exponent, `inf`/`infinity`,
`nan(...)`, 1 MiB input cap). The integer family `strtol`, `strtoll`, `strtoul`, `strtoull`,
`_strtoi64`, `_strtoui64`, `atol` and `atoll` now bind and run in `windows.rs` with leading C
white space, sign, `0x`/leading-zero bases for base 0 and 16, bases 2..36, 32/64-bit signed and
unsigned saturation (unsigned negation wraps), and the end pointer left at the original string
when no conversion happens. Focused tests (`strtod_parses_decimal_hex_and_special_values_with_endptr`,
`strto_integer_family_handles_bases_signs_and_saturation`,
`crt_number_hook_returns_the_double_in_xmm0_and_writes_endptr`) cover the family.

Iter59 (exit 0, 517,473,300 instructions, 1,110,413 ms execute) passed the CRT number-conversion
family (1,189 `atoi` calls) and reached 234 two-plane `PresentX` frames (same checksum
`0x943d4ba54321c325`), 702 queue submissions, 468 fence signals and 7,029 unsupported
command-list calls. The console list slot map was confirmed against the reference slot table
(slots below 59 keep desktop order, slots 59 and up shift by two, newer slots 142 and 146
included): 12/13/14 draws and dispatch, 20-26 graphics state, 32 heaps, 34/36 graphics root
signature and table, 47/48 input views, 50 render targets, 52 clear, 70 depth bounds, 71/72
bottom-of-pipe writes, 74 wait, 75 depth order, 126 shading rate, 131/132 sync, 139 ResetX, 142
sample mask and 146 barrier groups. The run then stopped on worker thread `0x1458bc3b6`
executing `vpermpd $0x39, 0x40(%rdx), %ymm0` (`c4 e3 fd 01 42 40 39`, caller `0x1453ec0f0`
loading pipeline configuration); `arcane-cpu` now executes VPERMPD (`0xc4` map 3 opcode `0x01`
with the second immediate byte) through the same qword permute as VPERMQ, register and memory
operands both accepted. Focused test `vex_permute_doubles_selects_qword_lanes_from_register_and_memory`
covers it.

Iter61 (exit 0, 516,289,494 instructions, 1,124,613 ms execute, 458,937 instructions/s) is
the first run that decodes the console native GFX10 shader containers carried in the `DXIL` part
of each pipeline-state stage blob. The `pixelrush-mac` repository and the earlier WinMac-16GB
reference were used as layout facts only; no code was copied. New module
`arcane-xbox/src/native_shader.rs` walks the DXBC container (`DXIL` part -> `XDAT` index ->
`XBCH` entry -> zlib -> `FSSM` program), reads the slot table (LS/HS/ES/GS/VS/PS at +0x08..+0x30,
MS at +0x48, CS at +0x60, `0xdeadbeefdeadbeef` = absent), and for each 0x54-byte stage record keeps
the GFX10 code words, the first `s_endpgm` marker index (`s_endpgm`, `s_endpgm_saved`,
`s_endpgm_ordered_ps_done`), wave32 flag, VGPR/SGPR counts, LDS bytes, 20-byte root layout
entries, 20-byte used-resource entries, and the stage data (VS/MS input/output semantics, PS
input semantics and 8+1 MRT export patch offsets, CS thread dimensions). Missing `s_endpgm` is
recorded (`endpgm_word = None`) without rejecting the program; malformed containers return an
explicit reason and never fail the pipeline-state create. `D3D12CreatePipelineState` (slot 86)
now decodes each stage blob after validation, stores counts
(`native_shader_decodes`, `native_shader_stages`, `native_shader_decode_failures`,
`last_native_shader_error`), and attaches a fingerprint-deduplicated
`Arc<NativeProgram>` to the `PipelineStateRecord` (`native_programs` cache, content equality
checked on fingerprint match). The title run decoded all 50,467 slot-86 graphics pipeline
states with 0 failures and 0 rejections (the 95 slot-62 compute pipelines carry `native = None`):
every program has one VS and one PS stage, every stage has an `s_endpgm` marker, all stages are
wave64 (`wave32=false`), stage code sizes span 64..1104 words in 16 distinct sizes, and the
50,467 programs collapse to 476 distinct stage-pair signatures. The first six pipeline states
(the static `VS_Clear` / `PS_Clear` containers) decode to VS 96 words (`endpgm=58`, 8 VGPRs, 12
SGPRs, 1 root entry, 1 used resource, 1 output) and PS 64 words (`endpgm=18`, 6 VGPRs, 13
SGPRs, 1 root entry, 1 input, 1 export patch). The 119 pipeline states using root signature
0x14bb20000 (the stream class of the refused draw's bound pipeline 0x14c7375d0; 102 of them use
VS 912-byte / PS 884-byte containers) decode to 10 distinct signatures; 102 of them share VS 64
words
(`endpgm=27`, 6 VGPRs, 12 SGPRs, 2 root entries, 1 used resource, 1 input) and PS 64 words
(`endpgm=24`, 6 VGPRs, 12 SGPRs, 2 root entries, 1 used resource, 1 export patch). The run presents 256 frames (iter60: 270) with
the same checksum `0x97d30483e5dd6325` and first pixel (0,0,0,0), 50,562 live pipeline states
(`metal_lowered=0`), 8,173 command calls, 254 unsupported calls (iter60: 8,619 and 268, with the
refused `D3D12CommandListSlot12` `DrawInstanced`), and the same worker-thread `int3` stop at
0x14374f361. Decoding and retaining the stage code is a prerequisite for shader lowering; no
GFX10 instruction is translated or executed yet, so `metal_lowered` stays 0 and the draw stays
refused.

Iter60 (exit 0, 516,494,370 instructions, 1,146,402 ms execute, 450,403 instructions/s) is
the first run with the smallest real command-list and pipeline lowering. Device slot 86
`D3D12CreatePipelineState(this, {size, stream}, iid, out)` now parses the console subobject
stream (kind 0 root signature, kinds 1..=6/23/24 shader bytecode with a null-pointer/zero-size
stage skipped, other kinds sized from the reference table) and created 50,467 reference-counted
graphics pipeline states beside the 95 slot-62 compute pipelines (50,562 live, `metal_lowered=0`).
Pipeline-state object storage moved from one 64 KiB guest-heap allocation per object to 208-byte
objects packed in 64 KiB pages: a first iter60 run created 3,816 pipeline states and then hit
`E_OUTOFMEMORY` 2,591 times because the old per-object granularity exhausted the 256 MiB guest
heap (`guest_heap_peak` 268,435,456); the packed run ends with `guest_heap_peak` 26,542,080 and
no failed pipeline-state create. Command-list setters now validate and record console list state
(topology, viewports, scissors, blend factor, stencil ref, sample mask, pipeline state,
descriptor heaps, graphics root signature and table, index and vertex buffer views, render
targets, depth order, shading rate, barrier groups as one global UAV barrier, value writes and
waits) and `ClearRenderTargetView` lowers to a real Metal render pass (clear colour, store) in a
batched `MetalClearBatch` submission; a rectangle-scoped clear remains a recorded `E_NOTIMPL`.
`ExecuteCommandListsX` now executes closed lists: 540 calls, 272 returned `S_OK` (540
`ClearRenderTargetView` calls accepted and executed, 1,068 `Write64` and 540 `Write32`
bottom-of-pipe writes accepted, applied when the list executes, 270 `Wait64` calls accepted and
evaluated after the writes), 268 returned `E_NOTIMPL` because a recorded
`D3D12CommandListSlot12` (draw) has no Metal lowering; the run counted 8,619 command-list calls,
8,351 of them accepted and 268 refused as recorded draws. Frames presented rose to 270 two-plane `PresentX` frames (tokens 1..0x10e, ping-pong
plane-0 resources 0x14b600000 and 0x14b610000), all with checksum `0x97d30483e5dd6325` and
first pixel `(0,0,0,0)`, a different frame content from iter59. The run then stopped on a
worker-thread guest breakpoint at `0x14374f361` (`stop: kind=host`, `guest thread failed`),
reached when the check called at `0x14374f340` returned zero right after
`XMemMapPhysicalPagesScatter count=4136 mapped=4136 unmapped=1` and
`D3D12CommandQueueSignal(fence 0x14b1e0000, value 0x21c)` returned `S_OK`; 5 fences, 540 queue
signals, 6 live queues and 812 queue submissions were recorded.

## View descriptors, allocator slot 9 and full console vtable update (2026-12-22)

Slot 62 `D3D12CreateComputePipelineStateX` and `RtlPcToFileHeader` are no longer stops: the
next full run created 53 compute pipeline states and 19 root signatures, and passed through
585 command-list create/close pairs and the 4K/1080p texture setup. That run reported
unsupported device slots 17, 19, 20, 21, 24, 61, 70 and 86; slots 57 and 67 were also refused
(the title falls back from slot 67 to slot 62, where compute PSO creation succeeds).

Device slots 17 (CBV), 18 non-null SRV, 19 (UAV), 20 (RTV), 21 (DSV), 24
(`CopyDescriptorsSimple`), 61 (`CreateSamplerX`), 70 (placed SRV) and 71 (placed UAV) now
validate the destination against the matching descriptor heap and validate live resource
handles before writing a tagged descriptor record into guest descriptor memory. The RTV/DSV
records follow the heap's 112/128-byte stride; sampler copying between CPU and GPU handle
ranges is supported. These records are a runtime-owned descriptor representation only: they
are not lowered to Metal views, so no texture sampling or render target is claimed. Slot 86
(`CreatePipelineState` stream) stays `E_NOTIMPL` because it requires the full shader pipeline
lowering path.

The run then stopped after about 704 seconds in worker 21 with `RIP=0` and `rax=0x14b2702b0`,
`rcx=0x14b2702a0`. Those addresses are the vtable and storage of the third guest command
allocator (`16 + 9*8` bytes aligned to 0x60 from the allocator arena at `0x14b2701e0`), so the
title called allocator slot 9, which the 9-entry table left as zero. Console allocator slot 9
is the memory-callback registration (three arguments, void result). The allocator table is
now 16 entries: slot 9 accepts and ignores the callback pointers, and slots 10-15 are explicit
`E_NOTIMPL` methods. The other console object tables are also filled to their full sizes
(command list 160 entries; fence, pipeline state, descriptor heap and root signature 24;
resource 32) with explicit refusal names instead of null entries, so an unobserved method
returns `E_NOTIMPL` rather than jumping through a null vtable slot. The interpreter prints a
`[CPU-STACK]` line on a guest CPU error under `ARCANE_TRACE=1` for diagnosis. The next full run (iter36, 716 seconds) confirmed the allocator fix: the title called
`D3D12CommandAllocatorMemoryCallback` on the third allocator, received `S_OK`, and continued.
No view slot was listed as unsupported; only slots 86, 67 and 57 remained refused. The run then
stopped in worker 21 with a guest `int3` at `0x142474ce1`. The caller called command-list vtable
slot 139 through a wrapper at `0x142474cc0` and executed `int3` when the HRESULT was negative.
Slot 139 is console `ResetX(this, allocator, initial pipeline state, flags)`; it arrived with a
closed list, a valid allocator, a null initial pipeline state and zero flags. The earlier
generic slot handler refused it because the list was closed. Slot 139 now uses the existing
`D3D12CommandListReset` path (closed list, matching allocator type, idle allocator, null initial
pipeline state, ignored flags) and returns `S_OK`. A focused test covers the `ResetX` vtable
entry, reset, close and empty submission.

The next full run (iter37, 723 seconds) passed `ResetX` and reached 95 compute pipeline states.
After `ResetX` the title called command-list slots 32 (descriptor heaps), 71/72 (write32/write64),
52 (clear RTV) and 74 (wait64); all returned `E_NOTIMPL` and the title continued. It also called
slot 146 (barrier groups) and `D3D12CommandQueueExecuteCommandListsX`, then stopped in worker 21
on an unsupported AVX instruction at `0x142240905`: bytes `c4 e2 79 0e c0`, which is
`vtestps xmm0, xmm0`. The decoder now implements `VTESTPS` (32-bit lane sign bits) and `VTESTPD`
(64-bit lane sign bits), each for 128-bit and 256-bit operands, setting ZF/CF from sign-bit
intersection and sign-bit exclusion without modifying the operands. Three focused tests cover
the sign-only mask, the qword mask and the high YMM half.

The next full run (iter38, about 12 minutes) passed the VTESTPS site and reached the title's
message pump in worker 21. The pump calls `PeekMessageA(&msg, NULL, 0, 0, PM_REMOVE)` in a loop
and dispatches each returned message; the import was unresolved, so it trapped. The virtual
window layer has no message queue, so `PeekMessageA` and `PeekMessageW` now return `FALSE`
(no message) and leave the MSG buffer untouched, with a five-argument signature and a focused
test. The title's other imports from the message modules are `TranslateMessage` and
`DispatchMessageA`; they stay unresolved and are only called if a message is actually queued.

The next full run (iter39, 707 seconds) passed the message pump and stopped in worker 21 on an
unsupported instruction at `0x1455ac43e`: bytes `f0 48 0f c7 0f`, which is
`lock cmpxchg16b [rdi]`. The interpreter now implements `CMPXCHG16B` (16-byte compare and swap
of `RDX:RAX` with memory, replacing it with `RCX:RBX` on equality and loading the accumulator
pair on mismatch) and legacy `CMPXCHG8B` (the 64-bit `EDX:EAX`/`ECX:EBX` form), both under the
existing guest atomic lock, updating only ZF. Two focused tests cover the matching and
mismatching paths.

The next full run (iter40, 704 seconds) passed both compare-exchange forms and stopped in worker
21 at `0x1419bdf1b` on an unsupported VEX instruction: bytes `c5 fe 5b db`, which is
`vcvttps2dq ymm3, ymm3` inside a float-to-integer packing sequence. The VEX 256-bit path now
implements `VCVTTPS2DQ` for eight single-precision lanes, truncating toward zero and producing
the integer indefinite `0x80000000` for NaN, infinities and out-of-range values; the existing
128-bit form uses the same helper. A focused test covers all eight lanes, including the
boundary and indefinite cases.

The next full run (iter41, 711 seconds) passed the 256-bit conversion and stopped at
`0x1419bd678` on another VEX instruction: bytes `c4 43 7d 08 c9 09`, which is
`vroundps ymm9, ymm9, 9` (floor mode). The VEX rounding path now handles both 128-bit and
256-bit `VROUNDPS` using the immediate's two rounding-mode bits (nearest-even, floor, ceiling
truncate) for all four or eight lanes. A focused test covers floor with the reserved bit set
(`imm8 = 9`) across all eight lanes, including infinities. The next full run is in progress;
the title has not yet presented a boot-screen frame.

## Query-heap job objects and DirectStorage token-collision update (2026-12-22)

After the `vextractf128` fix, the title's four 4x MSAA placed textures (1x1 RGBA8 colour at
`0x9b2070000` and 1x1 depth format 19 at `0x9b2080000`) succeeded. The next stop was a guest
null-pointer read at `0x1424840c5` (`movq 0x48(%rax), %rcx` with `rax=0`), which the worker
reported as `guest memory at 0x48 cannot supply 8 bytes`. A temporary guest-memory dump showed
the title's four-slot job table at `0x14a943a0c`: all four primary job pointers were non-null,
but all four secondary pointers (`+0x2c..+0x44` in dwords) were null. The initialiser at
`0x14247af60` builds those secondary objects through `0x1419f48e0` with `cl=1`; its type-1 path
created a 0x70-byte object, then called `0x142481aa0` to initialise it, and returned null when
that call reported failure.

Tracing `0x142481aa0` showed the real cause: it called device slot 39 (vtable offset `0x138`)
with `(this, {kind, count, nodes}, IID_ID3D12QueryHeap, out)`, which was unmapped and fell
through to `D3D12DeviceUnsupported` (`E_NOTIMPL`). The title therefore discarded all four job
objects. Slot 39 is now `D3D12CreateQueryHeap` with a real tokenised COM object (IUnknown,
`GetDevice`, `SetName` and explicit refusals for the rest). The next call in the same helper,
slot 27 `D3D12CreateCommittedResource` for a 352-byte readback buffer with initial state
`COPY_DEST` (`0x400`), then failed as a "buffer descriptor is invalid" because the title sets
the console descriptor's layout field to `1`; buffers now accept both layout values 0 and 1.
`D3D12CreateQueryHeap` created four `kind=0 count=2460` query heaps and one `kind=2 count=4`
query heap, and both committed-buffer calls succeeded in the next run.

That unblocked the job workers, which immediately exposed a token-range collision: the new
query-heap token base had been placed at `XG_TEXTURE_COMPUTER_TOKEN_BASE + 0x10_000`, the same
range the DirectStorage queue objects already use. As a result a queue's
`EnqueueRequest`/`EnqueueStatus` call sites dispatched as `D3D12QueryHeapGetPrivateData`/
`SetPrivateData` and returned `E_INVALIDARG`, so the status slot never completed and the title
spun on `DStorageStatusIsComplete(0x14bc80000, 0)`. The query-heap range now sits above
`DSTORAGE_STATUS_TOKEN_BASE`, with a unit test asserting its tokens do not overlap the
DirectStorage queue/status, device, resource or root-signature ranges. A rerun after that fix
dispatched `DStorageQueueEnqueueStatus` correctly and marked the status slot complete, then
reached a new interpreter stop after the job workers' long compute phase: unsupported opcode
`0x01` at `0x144e8aa70`, which is AMD `clzero` (`0f 01 fc`). The instruction now zeros the
64-byte cache line containing RAX (low six address bits ignored; RAX and RFLAGS unchanged), with
a focused interpreter test. The next full run is in progress; the boot screen is still not
reached.

## Allocation-info2, placed textures and `vextractf128` update (2026-12-22)

Device slot 108 is now `D3D12GetResourceAllocationInfo2` with the console hidden-return order
`(out, this, visibleMask, count, descs, each)`. It writes the 16-byte aggregate
`{SizeInBytes, Alignment}` and, when `each` is non-zero, one 24-byte
`D3D12_RESOURCE_ALLOCATION_INFO1 {Offset, Alignment, SizeInBytes}`. Allocation queries over a
valid description whose format has no Metal mapping now return a conservative four-bytes-per-texel
footprint instead of `E_INVALIDARG`, and the DXGI format table covers the 96-bit, 16-bit float,
16-bit integer, typeless depth and BC2/BC3/BC5 families used by console descriptions. Focused
tests cover slot 108's aggregate and per-resource records and the fallback footprint.

Re-running the title after the slot-108 change showed the real next stop. The first slot-108 call
succeeded and the title called `D3D12CreatePlacedResourceX` (slot 133) for a **texture** at GPU
address `0x9b2070000`; the runtime refused placed textures with `E_NOTIMPL`. On the error path the
title repeated the allocation queries, which then returned `E_INVALIDARG`; its own check of the
unwritten allocation size trapped at `int3` `0x140abfe1b` (return site `0x140abfe0d`). The
earlier slot-108 trap at 11:41 in the previous run was this placed-texture error path, not a
wrong slot-108 field layout: the title had not exited at the 10-minute snapshot, and it crashed
at 11:41.

`D3D12CreatePlacedResourceX` now creates real Metal textures as well as buffers. It accepts 1D,
2D, 3D and array/list textures with console layout values `0x100..=0x105`, masks the Xbox
creation-only flag bits, validates format/dimension/sample/mip/flag rules, maps a barrier initial
layout (the title passes layout 6, shader-resource) into tracked resource state, allocates the
Metal texture, and registers the guest GPU virtual-address range. Release unregisters that range
and never caches a placed resource. Formats 19–22 map to `Depth32Float_Stencil8` and format 44 to
`Depth24Unorm_Stencil8`; depth targets now use the same 64 KiB tiled footprint path as render
targets for allocation queries. A focused test creates a 128x128 placed RGBA8 render target at a
guest GPU address, checks its state, footprint and range, and releases it.

With those changes the next run created two placed textures successfully: a 1x1 RGBA8 render
target at `0x9b2070000` and a 1x1 depth texture (format 19) at `0x9b2080000`. The title then
called device slot 20 `CreateRenderTargetView` and slot 21 `CreateDepthStencilView` (both still
return `E_NOTIMPL`), made 10,312 calls to device slot 70 (placed shader-resource views, still
`E_NOTIMPL`), and stopped in the CPU interpreter at `0x145c87293` with unsupported opcode `0x19`
for `c4 c3 7d 19 c2 01` (`vextractf128 xmm10, ymm0, 1`). The VEX map-3 opcode `0x19` is now
implemented and unit-tested for both 128-bit lanes. This is real loading/initialisation progress;
the title still has no draw/PSO/root-signature lowering, no computed view descriptors and has not
reached its own `PresentX`, so it does not reach a boot screen yet.

## DirectStorage, texture-computer and scatter-map update (2026-12-22)

The next stops on the real-title path are now handled:

- `XGCreateTextureComputer` returns a reference-counted guest COM object with guest vtable
  tokens. Its linear layout uses the `D3D12_RESOURCE_DESC` dimensions and format block size;
  `GetResourceSizeBytes`, `GetResourceBaseAlignmentBytes`, `GetMipLevelOffsetBytes`,
  `GetTexelElementOffsetBytes`, `CopyIntoSubresource` and `CopyFromSubresource` work. Copy row
  pitches are masked to 32 bits because the title leaves stale high dword bits on its stack.
  The observed texture computer is `0x14b9d0000`: 3D 256x128x1, one mip, format 61, size 32768,
  alignment 4096.
- `XMemMapPhysicalPagesScatter` validates parallel 64 KiB target-VA and PFN arrays, groups
  contiguous mappings and unmaps, skips target address 0, and returns BOOL. The observed call
  mapped `6720` of `6720` pages and unmapped `0`.
- DirectStorage factory slots 5 `CreateStatusArray` and 10 `CreateQueue` return guest COM
  objects. Queue methods now match the Xbox ABI: slot 3 `EnqueueRequest`, slot 4 `EnqueueStatus`,
  slot 5 `EnqueueSignal`, slot 6 `Submit`, slot 7 `CancelRequestsWithTag`, slot 8 `Close`; status
  slots 3 and 4 are `IsComplete` and `GetHResult`. Requests read the 0x48-byte console layout,
  copy from a game file handle or guest memory, inflate zlib when option bit 0 is set, and write
  to guest memory or physical-page lists. Requests complete synchronously, so status entries are
  complete by the time the title polls them. A unit test covers a compressed file request, a
  plain memory request, status completion and `GetHResult`.

A rebuilt headless check (`ARCANE_TRACE=1 ARCANE_TRACE_D3D12=1 ARCANE_TRACE_RIP=1 arcane
xbox-start "/Volumes/T7 Shield/PS5/GTA6" --execute 1200000000`) ran for more than 10 minutes
without a crash. It created the D3D12.X device, the texture computer, the scatter mapping and
DirectStorage queue/status objects, then completed 4199 compressed file requests in five
queue batches with no request failures (each observed destination was 64 KiB). The main thread
then polled `WaitForSingleObject(handle 0x11ae, 0)` at `0x145441bec` and `Sleep(10 ms)` at
`0x1423cef51` while worker `guest-21` executed its FNV/AVX2 asset-processing loop (over 21.7
billion instructions by the 10-minute check, with rip samples in `0x14248e...`, `0x144efd...`
and `0x145a91...`). The process was still alive at 10 minutes 18 seconds; it had not reached a
title `PresentX` or exited. The `--execute` budget limits the main entry; worker threads use no
finite budget, so this run shows a crash-free resident window, not completed loading.

## Descriptor increment and `vpblendw` update (2026-12-21)

The next two stops from the 320M-instruction check are now handled. Device vtable slot 15 is
`D3D12GetDescriptorHandleIncrementSize`. The trace now records the guest return address, and
showed slot 15 entered through `call *0x78(%rax)` at `0x145c5ff2f` inside function
`0x145c5ff00` (return address `0x145c5ff32`), called from `0x142478e22` inside `0x142478440`.
The handler validates the heap type and returns the console strides established by public
sibling evidence ([`d3d12x.md`](https://raw.githubusercontent.com/sammwyy/xvalkyrie/main/docs/research/d3d12x.md),
[`device.cpp`](https://raw.githubusercontent.com/sammwyy/xvalkyrie/main/src/runtime/modules/d3d12x/device.cpp)):
32 bytes for CBV/SRV/UAV, 16 for sampler, 112 for RTV and 128 for DSV; an unknown type returns 0
with an `E_INVALIDARG` note. The following stop at `0x145c5ff9d` was
`c4 e3 79 0e f1 11`, decoded as `vpblendw xmm6, xmm0, xmm1, 0x11`. The interpreter now
implements VEX `0F3A 0E` (`vpblendw`) for 128- and 256-bit operands using the imm8 word mask.

A rebuilt release bounded check (`ARCANE_TRACE_D3D12=1 arcane xbox-start
"/Volumes/T7 Shield/PS5/GTA6" --execute 320000000`) executes about 289.6 million instructions
(guest-thread interleaving varies the exact count). The GDK heap is now lazily reserved at
256 MiB and can serve a plain 185 MiB heap allocation. The title's observed 185 MiB
`XMemVirtualAlloc` request is a `MEM_RESERVE | MEM_RESERVE_PLACEHOLDER` reservation that the
runtime reserves lazily, splits and replaces in the guest space; it no longer returns 0. `D3D12CreatePlacedResourceX` now compares
the 32-bit `InitialLayout` enum, so the title's `0xffffffff` undefined layout is accepted and
five resources are created (265,396,224 native bytes estimated). H GFX reports `last method
"slot 62 (unsupported)" hr=0x80004001; unsupported slots [19, 17, 70, 20, 62]`, and the run
still makes no `PresentX` attempt. The next stop is an unresolved import,
`api-ms-win-core-rtlsupport-l1-1-0.dll!RtlPcToFileHeader`, at guest return `0xd5b12643a` (the
return address shifts with the support-DLL window, which moved with the larger heap), with no
frame presented. Earlier references in the frame clock update below to slot 15 and opcode `0x0e`
are historical.

## Frame clock update (2026-12-20)

Device slots 78–81 are now named and handled as the console frame clock: `SetFrameIntervalX`
(78), `ScheduleFrameEventX` (79), `WaitFrameEventX` (80) and `GetFrameStatisticsX` (81).
`SetFrameIntervalX` records the title's 33,333 µs interval and period 3 and returns `S_FALSE`;
zero stops the clock. `ScheduleFrameEventX` schedules event types 0–2, returns `0x10000000` when
it starts the clock and `S_FALSE` afterwards, and supports the unschedule flag. `WaitFrameEventX`
uses a bounded logical non-blocking clock that issues increasing frame tokens at the origin;
it does not sleep for the guest's timeout. `GetFrameStatisticsX` writes the 0x40-byte record
with origin and flip 10 MHz host-clock values; a matching single-plane `PresentX` marks the
frame flipped. H GFX now reports the frame interval, periodicity, active state and counters.
This is a logical diagnostic clock, not wall-clock pacing. Ancillary frame-event handle blocks
with non-zero handles are refused, and no frame is presented by the title.

A bounded real-title check on 2026-12-21 (`arcane xbox-start "/Volumes/T7 Shield/PS5/GTA6"
--execute 320000000`) executed about 289.6 million instructions before stopping (289,619,197 in
one run; guest-thread interleaving varies the exact count). It created the genuine
Metal-backed device and called `D3D12SetFrameIntervalX` with 33,333 µs / period 3 (returned
`S_FALSE`) and `D3D12ScheduleFrameEventX` twice (the origin returned `0x10000000` and started the
clock; event type 2 returned `S_FALSE`). The H GFX line reported
`frame clock interval_us=33333 periodicity=3 active=true starts=1 scheduled=2 unscheduled=0
waits=0 tokens=0 statistics=0 flipped=0 error=none`. The next stop was unverified device vtable
slot 15 returning `E_NOTIMPL`, followed by unsupported opcode `0x0e` at `0x145c5ff9d` in guest
worker thread 21. A fatal guest-thread failure now stops the whole run and wakes guest waits:
the main thread stopped at `WaitForSingleObject` instead of waiting forever for that worker.
`WaitFrameEventX` and `GetFrameStatisticsX` were not reached on this path. The H GFX suffix has
a unit test, and an integration test presents a token issued by `WaitFrameEventX` through
`PresentX` and verifies that `GetFrameStatisticsX` reports a later flip time. References below to slots 78/79 always
returning `E_NOTIMPL` are historical.

## Xbox window presentation update (2026-12-21)

`arcane xbox-start <title> ... --window` now opens a real 1280x720 AppKit window with a
`CAMetalLayer`; Play passes `--window` automatically, while the bounded check without `--window`
stays headless. A successful `PresentX` publishes its real RGBA8 presentation-pass pixels to a
bounded latest-frame slot shared with the main thread; older unconsumed frames are dropped and
counted. The main thread pumps window events and presents the newest
frame through `MetalPresenter::present_frame`, which reallocates the two source textures when the
frame dimensions change. Guest worker threads never call AppKit. H GFX reports the window in its
`presenter=` field, and J RENDER reports the number of frames shown in the window.

A bounded probe run
(`ELVORA_ARCANE_PRESENT_PROBE=1 arcane xbox-start "/Volumes/T7 Shield/PS5/GTA6" --execute 2000000 --window`)
opened the window and presented the probe's 16x16 four-colour `PresentX` frame:
`window: presented 1 frame(s), dropped 0` and `J RENDER: PARTIAL — presented 1 frame(s) in the
Metal window`. The 320M-instruction run accepted the frame clock and stopped at worker thread 21's
unsupported opcode with the probe frame shown. The real title has still not reached its own
`PresentX`, so this is window presentation of a real guest render-target frame, not a claim that
the title renders or is playable.

## Command infrastructure update (2026-12-20)

The D3D12.X command objects now follow the newer 38-slot Xbox console queue layout: `Signal`
slot 16, `Wait` 17, `GetTimestampFrequency` 18, `GetClockCalibration` 19, `GetDesc` 20,
`SuspendX` 23, `ResumeX` 24, `SignalX` 25, `CopyPageMappingsBatchX` 31, `PresentX` 32 and
`ExecuteCommandListsX` 35 (count, list array, frame token, flags). `GetDesc` accepts the console
hidden-return ABI `(out, this)` (returning the output pointer in RAX) as well as the desktop host
order. The timestamp frequency and clock calibration share the host monotonic 10 MHz clock used
by guest `QueryPerformanceCounter`; calibration returns the same instant for CPU and GPU without
claiming queue progress. `PresentX(0, null, null)` is accepted as a blank shutdown present and
records `PresentX(blank)`; at that point a plane-bearing `PresentX` returned `E_NOTIMPL` because
no presentation path existed (the presentation update below implements single-plane `PresentX`). `CopyPageMappingsBatchX` and unobserved queue slots return `E_NOTIMPL` with
their slot named in the queue error. `SuspendX` refuses later `ExecuteCommandLists`/`Signal`/
`Wait` calls with `E_FAIL` until `ResumeX`; Metal work already committed is not paused.
`ExecuteCommandListsX` records its frame token and flags on the queue as metadata because this
runtime has no swap chain. The older console queue layout is not modeled.

Console command allocators and lists map the DMA type `0x10` to COPY (`3`). The DMA command-list
IID (`30bc77b9-8379-4b25-95de-b8588c42275d`) is accepted for COPY lists and refused for other
types. Each allocator records a generation; `Reset` increments it, so submitting a closed list
recorded against the previous generation returns `E_FAIL` with an `allocator was reset` error.
A list `Reset` pins the target allocator's current generation and clears the recording.

Queue `Signal`/`SignalX`/`Wait` count only real committed Metal command buffers in the queue's
submission totals. A final queue `Release` is refused with `E_FAIL` while asynchronous Metal
fence command buffers are still outstanding, so the queue and its resource-release guard stay
alive until Metal completes the work. This update has not been re-measured on the title; typed
guest render lowering and the presentation update below were still pending.

## GPU execution update (2026-12-20)

Guest command-list slots 11 `ClearState`, 15 `CopyBufferRegion`, 17 `CopyResource` and 26
`ResourceBarrier` are now named and implemented. `D3D12CreateCommittedResource` validates its
initial resource state and tracks the mask on each live resource. A barrier array is parsed from
32-byte x64 records: transitions, aliasing and UAV barriers are checked for known states, live
resources, split-flag consistency and the current tracked state; transitions update that state.
`CopyBufferRegion` validates two live buffers, non-zero bytes, checked ranges and `COPY_DEST` /
`COPY_SOURCE` (or `COMMON`) states. `CopyResource` does the same for whole buffers; it keeps
texture calls as bounded unsupported diagnostics and returns `E_NOTIMPL`. Commands must be
recorded on an open list and a list is bounded to 1024 operations.

`ExecuteCommandLists` validates all lists and simulates state changes in order before mutating
state or submitting native work. A failed validation returns an error and leaves guest state and
Metal unchanged. Buffer copies execute as one Metal blit command buffer through
`MetalCommandQueue::submit_buffer_copies` and are counted with the queue completion guard;
barrier-only lists update tracked state without creating an empty Metal submission and report
`BarriersOnly`, while empty lists still report `NoWork`.

Each live buffer registers its real Metal GPU address range in the D3D12 state; overlapping
ranges are refused and release removes the range. `D3D12ConfigureVirtualMemoryX` segment policy
is recorded with the D3D12 state and status exposes GPU-range count/bytes and barrier/copy
counters. In the offscreen render path, `prepare_render_commands` now writes positions and
colours directly into shared vertex and colour buffers without temporary per-submit vectors.
This update has not been re-measured on the title; it does not lower texture copies, draws,
pipeline states, root signatures or descriptors.

## First-frame presentation update (2026-12-20)

Investigation found that console titles do not call `IDXGISwapChain` creation APIs. They render
into committed 2D textures and present those textures as planes through
`D3D12CommandQueuePresentX(queue, PlaneCount, pPlanes, pParams)`. A plane is described by the
72-byte x64 `D3D12XBOX_PRESENT_PLANE_PARAMETERS` block: token, resource count and array, optional
source rects/placement, colour space, scale filter, extended descriptors and flags. `PresentX`
with one plane is now implemented; blank `PresentX(0, null, null)` remains accepted.

`D3D12CreateCommittedResource` now validates resource flags against formats: render-target
flags need a colour render-target format, depth-stencil flags need a depth format, a resource
cannot be both, depth formats cannot be unordered-access, and buffers cannot be targets.
`PresentX` additionally requires a 2D texture with one slice, one mip, one sample,
`ALLOW_RENDER_TARGET`, a linear display format (`RGBA8Unorm`, `BGRA8Unorm`, `RGB10A2Unorm` or
`RGBA16Float`) and tracked state `COMMON`/PRESENT. sRGB formats are refused until the pass has
matching encode/decode. A full-frame source rect and identity destination placement
(`{0,0,1,1}`), as used by the title, are accepted; zeroed present parameters are accepted.
Unsupported plane shapes (second plane, multiple resources, cropped source rect, scaled or
positioned destination, non-default colour space/filter, extended descriptors/flags,
present flags or extended present descriptors) are refused explicitly.

The successful path runs a real full-screen Metal render pass that samples the guest resource
into a shared RGBA8 offscreen drawable, waits for completion and returns a checksum plus first
pixel (`MetalBackend::present_texture_offscreen`). `MetalPresenter::present_texture` provides the
same sampled draw for a window drawable. Each success increments `present_attempts`, `presents`
and `present_planes`, records the queue submission, stores `first_present` and `last_present`
traces (frame token, queue, resource, dimensions, format, checksum, first pixel), and prints the
trace when `ARCANE_TRACE` is enabled. The app-level `d3d12_present_probe` creates a 16x16 guest
RGBA8 render target, seeds a four-colour frame, calls `PresentX` through the queue vtable, and
checks `PresentX frame=1 ... 16x16 RGBA8Unorm ... first_pixel=(255,0,0,255)`. This is a real
presented frame from a guest render-target resource; the 2026-12-21 window update above shows it
in a Metal window, but the real title has not reached `PresentX` and no on-screen title frame is
claimed.

## Part 7 command allocators and lists (2026-12-05)

The title now passes `D3D12CreateCommandAllocator` at device slot 9 and creates command lists at
device slot 73. It creates 7 allocators and **581** lists (console IID plus desktop
`ID3D12GraphicsCommandList`) and closes all 581 before the 290,000,000-instruction budget ends.
Command-list objects are allocated from bounded 64 KiB guest arenas, so the title can finish its
pool; the earlier page-per-object allocation returned `E_OUTOFMEMORY` at 91 lists. It makes 10
calls to the unverified extension slots 131/132, all refused with `E_NOTIMPL` and retained only as
unsupported records; it makes no `ExecuteCommandLists` call and records no supported command. The
next real title boundary is the console frame-pacing slots, not command submission:

```text
H GFX: PARTIAL — ... allocators created=7 live=7 resets=0 release_calls=2 destroyed=0 error=none; command lists created=581 live=581 open=0 closes=581 resets=0 command_calls=10 unsupported_calls=10 unsupported_records=10 dropped_commands=0 release_calls=0 destroyed=0 last_unsupported=D3D12CommandListSlot131 ...; a swap chain and presented frame are not implemented
J RENDER: BLOCKED — depends on H and a presented frame; 0 frame(s)
K START: STOPPED — instruction budget 290000000 reached ...; 0 frame(s)
```

The implementation enforces the observed lifecycle contract: one recording list per allocator,
`E_INVALIDARG` for a second create or a busy `Reset` target, `E_FAIL` for a second `Close` or an
allocator over-release, and valid `BUNDLE` allocator/list creation without a bundle execution
path. External COM references and list-held references are counted separately, so an invalid
over-release cannot destroy an allocator a closed list still holds. Two allocator `Release` calls
decrement external COM references and report the remaining total including list-held references
(512 and 64) and destroy nothing before the budget ends. Published video allocator and
command-list types return `E_NOTIMPL`; video queue types remain outside this path.

The next calls observed at that time were device vtable slots **78** and **79**, then refused
with `E_NOTIMPL`. Public sibling evidence identifies them as the console frame-pacing
`SetFrameIntervalX` and `ScheduleFrameEventX`; that naming is external and not a measured local
ABI. The frame clock update above now handles slots 78–81 with a logical clock.

See [0.6.7 Part 7 release notes](releases/0.6.7-part-07-command-allocator-command-list.md).

## Part 6 real RDNA2 image copy (2026-12-04)

ARCANE now reads the actual GTA VI shader page `shaders.rpf` stream 477 at archive offset
`0x10892FC0`, bounds-checks the page and extracts the 64-byte RDNA code body at inflated `0x35C`
(`0x338` record plus the known `0x24` byte prefix), and translates the exact 16-word image-copy
operation group to Metal Shading Language. Apple's Metal compiler compiles the emitted kernel, ARCANE creates a real
`MTLComputePipelineState`, dispatches it on a shared RGBA8Unorm source/destination pair and reads
back the grayscale replication:

```text
S SHADER: READY — source=shaders.rpf shader=gta6-shaders-stream477-0x338 hash=0x542262d9f1424282 stage=compute record=0x338 code=0x35C words=16 msl=Compiled pipeline=Created queue=Created dispatch=Completed pixel=[1, 1, 1, 1] second=[36, 36, 36, 36] offset=Completed offset_pixel=[137, 137, 137, 137]
S FENCE: READY — real Metal fence initial=0 value=1 event=Notified queue_wait=Completed value=2 resource_guard=refused_then_released fences_created=1 signals=2 waits=2 live=0; guest_event=Signaled; guest_wait=WAIT_OBJECT_0
```

The app-level negative run prints
`S SHADER: REJECTED — index=7 word=0xdeadbeef msl=NotCompiled pipeline=NotCreated` for the same
real shader with one mutated image-load word. At Part 6 time the title still stopped at device slot
9 (`CreateCommandAllocator`); Part 7 now passes that call and the observed list creation. The
shader is still an actual GTA VI **asset** shader exercised through Elvora, not a title-requested
shader. Only this exact image-copy operation group is translated; other
RDNA words are refused with index and value. The probes are opt-in with
`ELVORA_ARCANE_SHADER_PROBE=1` and `ELVORA_ARCANE_SHADER_PROBE_UNSUPPORTED=1`. See
[0.6.6 Part 6 release notes](releases/0.6.6-part-06-rdna2-shader.md).

## Part 5 Metal fences (2026-12-04)

The native D3D12.X path now creates genuine `ID3D12Fence` objects over `MTLSharedEvent`. GTA VI
creates **five shared fences** successfully after its five queues. CPU and queue signals, completed
values, non-blocking guest event notification, queue `Signal`/`Wait` ordering and a conservative
resource-release guard are implemented. The title's next unsupported device call is slot **9**
(`CreateCommandAllocator`), not a fence method:

```text
D3D12CreateFence initial=0 flags=0x1 iid=[cf, 3d, 75, a, d8, c4, 91, 4b, ad, f6, be, 5a, 60, d9, 5a, 76]
D3D12CreateFence args=[14b1c0000, 0, 1, 1461e0618, a0f9f7920] -> value=0x0 status=success
... four more D3D12CreateFence calls -> value=0x0 status=success
D3D12DeviceUnsupported args=[14b1c0000, 0, 1461e0658, a0f9f7a08, 42404, 80000000, 780, 900000438] -> value=0x80004001 status=success
```

No title-level guest `D3D12CommandQueueSignal`, `Wait` or `ExecuteCommandLists` call is observed
because the title stops before creating a command allocator. The application-level `S FENCE` probe
(`ELVORA_ARCANE_FENCE_PROBE=1`) drives the same guest vtable and event table and reports:

```text
S FENCE: READY — real Metal fence initial=0 value=1 event=Notified queue_wait=Completed value=2 resource_guard=refused_then_released fences_created=1 signals=2 waits=2 live=0; guest_event=Signaled; guest_wait=WAIT_OBJECT_0
```

That probe creates a real shared fence and queue through the guest ABI, registers a guest event for
value 1, submits a real Metal queue signal, observes completion at value 1, waits on the guest event
with `WAIT_OBJECT_0`, then submits a queue wait and a second signal and observes value 2. The
same probe holds an asynchronous queue wait outstanding, receives `E_FAIL` from a premature
resource release, verifies the resource remains live, signals the wait, and then releases the
resource successfully. See [0.6.5 Part 5 release notes](releases/0.6.5-part-05-metal-sync.md).

## Part 4 command queues (historical, 2026-12-04)

The native D3D12.X device now creates real command queues backed by one `MTLCommandQueue` per
guest queue. Both the desktop device slot 8 and the console slot 48 are implemented. The console
slot uses its 32-byte descriptor: the first 16 bytes are the desktop queue fields and the last
four words are retained for diagnostics. The console type `0x10` maps to COPY (`3`), while raw
type `2` is COMPUTE; flags retain only `DISABLE_GPU_TIMEOUT` (`0x1`), an unknown priority
becomes NORMAL and the first node is used.

The GTA VI release trace now records **five successful queue creations**: one DIRECT queue at
slot 8 and four console COMPUTE queues at slot 48. The title then calls device slot 36
(`CreateFence`), which is deliberately still `E_NOTIMPL` and writes no fence object. No guest
`ExecuteCommandLists` call is observed, so title-level command submission is not claimed.

```text
D3D12CreateCommandQueue desc=[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, ...] type=DIRECT priority=0 flags=0x0 node=1
D3D12CreateCommandQueue args=[14b1c0000, a0fa07a60, 1461e0648, 148759ff8] -> value=0x0 status=success
D3D12CreateCommandQueueX desc=[2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, ...] type=COMPUTE priority=0 flags=0x1 node=0
D3D12CreateCommandQueueX args=[14b1c0000, a0fa07a60, 1461e0648, 1475e7038] -> value=0x0 status=success
... three more slot-48 COMPUTE queues -> value=0x0 status=success
D3D12CreateFence args=[14b1c0000, 0, 1, 1461e0618, a0fa07920] -> value=0x80004001 status=success
```

The app-level `Q QUEUE` diagnostic creates a DIRECT queue through the same guest ABI, submits an
empty Metal command buffer through `ExecuteCommandLists(0, null)`, then submits a real Metal blit
fill and verifies all 64 bytes. It is an Elvora integration diagnostic, not a GTA guest
submission. The actual built app printed:

```text
R RESOURCE: READY — real Metal buffer 4096 bytes gpu=0x10000018000; upload Map/Unmap verified; real Metal texture 64x64 RGBA8 (RGBA8Unorm); resources_created=3 failures=0 live=0
Q QUEUE: READY — real Metal queue type=DIRECT submissions=2 empty=Completed fill=Completed filled=64/64 queues_created=1 live=0
H GFX: PARTIAL — genuine Metal-backed D3D12.X device created (3 call(s), object 0x14b0b0000, device "Apple M3"); last method "D3D12CreateFence" hr=0x80004001; unsupported slots none; resources created=4 live_buffers=0 live_textures=0 native_bytes_est=0 failures=0; queues created=6 live=5 submissions=2 last_type=DIRECT last_submission=Completed; fences and a presented frame are not implemented
```

The title-only run reports `queues created=5 live=5 submissions=0`; the five live queues keep
their device references, and the final `D3D12CreateFence` refusal is the current boundary. Queue
lifetime, invalid descriptors/IIDs/outputs, release handling and empty/non-empty submission
behavior are covered by focused tests. A non-empty guest list is refused with `E_NOTIMPL` because
command allocators and command lists are outside this part.

## Part 3 resource backend (2026-12-04)

The D3D12.X device now implements slot 27, `CreateCommittedResource`. A buffer or texture
request is parsed from guest memory, validated, and allocated through the same
`Arc<MetalBackend>` that owns the single system `MTLDevice`. The returned guest object is an
`ID3D12Resource` with a 15-slot host-token vtable; it is not a placeholder.

- `UPLOAD`/`READBACK` buffers use shared Metal storage and a guest mirror; `DEFAULT` and GPU-only
  custom heaps use private Metal storage. Descriptor alignment (0 or 64 KiB) is enforced, while
  Metal owns the native placement.
- Textures support the common RGBA/BGRA, R16/R32, depth/stencil and BC families, with dimension,
  mip, array/depth and sample validation. Unsupported requests return `E_INVALIDARG` without a
  fabricated resource.
- `Map`/`Unmap` copy through the guest mirror, `GetDesc` returns the validated descriptor,
  `GetGPUVirtualAddress` returns the real Metal buffer address, and final `Release` frees the
  native allocation and balances the device reference. Invalid and released handles are refused.

### App run evidence

The built `Elvora.app` was launched with its diagnostic Play path and
`ELVORA_ARCANE_RESOURCE_PROBE=1`. That opt-in diagnostic drives the D3D12.X resource routes
through the Elvora/ARCANE call path; it is separate from GTA's guest execution. It printed:

```text
R RESOURCE: READY — real Metal buffer 4096 bytes gpu=0x10000018000; upload Map/Unmap verified; real Metal texture 64x64 RGBA8 (RGBA8Unorm); resources_created=3 failures=0 live=0
H GFX: PARTIAL — genuine Metal-backed D3D12.X device was created and released after 2 call(s); last method "slot 8 (unsupported)" hr=0x80004001; unsupported slots [8]; resources created=3 live_buffers=0 live_textures=0 native_bytes_est=0 failures=0; no frame is presented
J RENDER: BLOCKED — depends on H and a presented frame; 0 frame(s)
K START: STOPPED — instruction budget 290000000 reached after 290000000 instruction(s); no sustained startup; 0 frame(s)
```

At Part 3 time, the same app without the probe still created and released the genuine device
after 290,000,000 instructions, with `D3D12CreateCommandQueue` refused by `E_NOTIMPL`
(`0x80004001`). Part 4 now creates that queue; the historical statement is retained as history.

## Native ARCANE start — current boundary (2026-12-04)

### Historical boundary: command queue creation (2026-12-04, Part 2/3)

The native run now creates a genuine `ID3D12Device11` backed by the one Metal device from Part 1.
A release `arcane xbox-start` run with a **290,000,000**-instruction diagnostic budget bound
**364** imports, left **8** partial, had **493** unresolved imports (**378** host handlers), and
recorded this exact device sequence:

```text
D3D12XboxCreateDevice args=[0, a0fa07b40, 1461e0638, 1475df048] -> hr=0x00000000 status=success object=0x14b1c0000
D3D12GetCustomHeapProperties args=[a0fa07a60, 14b1c0000, 1, 1] -> value=0xa0fa07a60 status=success
D3D12GetCustomHeapProperties args=[a0fa07a60, 14b1c0000, 1, 2] -> value=0xa0fa07a60 status=success
D3D12GetCustomHeapProperties args=[a0fa07a60, 14b1c0000, 1, 3] -> value=0xa0fa07a60 status=success
D3D12CreateCommandQueue args=[14b1c0000, a0fa07a60, 1461e0648, 148759ff8] -> value=0x80004001 status=success
D3D12Release args=[14b1c0000] -> value=0x0 status=success
```

The object at `0x14b1c0000` is a guest COM object whose 160-slot vtable contains host-call tokens;
it is not a dummy pointer. Its creation call consumed the observed `ID3D12Device11` IID
`5405c344-d457-444e-b4dd-2366e45aee39` and the observed creation parameters. The three custom-heap
calls returned real 20-byte `D3D12_HEAP_PROPERTIES` values through the hidden return argument.
`CreateCommandQueue` is the Part 3 boundary and correctly returns `E_NOTIMPL` (no queue object is
written). GTA VI then releases the device; the final `Release` drops ARCANE's strong Metal
reference while retaining the reusable guest object block.

Implemented and covered by focused tests in Part 2:

- `D3D12XboxCreateDevice` is resolved and bound with its verified four-argument Microsoft x64
  signature. Null, malformed, wrong-IID and unsupported-host calls publish a null output and
  return `E_POINTER`, `E_INVALIDARG`, `E_NOINTERFACE` or `DXGI_ERROR_UNSUPPORTED` as appropriate.
- The guest vtable implements slots 0–2 (`QueryInterface`, `AddRef`, `Release`), 7
  (`GetNodeCount`), 13 (`CheckFeatureSupport`), 26 (`GetCustomHeapProperties`) and 37
  (`GetDeviceRemovedReason`). Architecture queries report Apple Silicon's unified memory; all
  other feature queries and unimplemented slots return `E_NOTIMPL`/`E_INVALIDARG` without writing
  a fabricated object.
- The Metal backend is the single `Arc<MetalBackend>` created by `xbox-start`; device creation
  never initializes a second `MTLDevice` and never introduces a second GPU manager.
- Reference counting is real: `AddRef`/`Release` are balanced and the final release drops the
  Metal reference and invalidates the guest object. The fixed guest vtable block is reused by a
  later success while the process-owned backend is alive.

No `CheckFeatureSupport` call was observed in this GTA VI run before the queue boundary; the
architecture, custom-heap and invalid-argument paths are unit-tested. No queue, swap chain,
frame, menu or gameplay exists on the native path; the status is **H GFX: PARTIAL** and
**J RENDER: BLOCKED**. The external VIctory/D3DMetal path described below is unchanged and
remains separate.

### Historical qsort stop — superseded (2026-12-04)

`arcane xbox-start "/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe" --execute 500000000`
maps the title, runs both TLS callbacks and reaches the first real unresolved-import trap after
**263,206,811 completed instructions** (22.1 s on this Mac; the count varies slightly with thread
interleaving):

```text
K START: BLOCKED — unresolved import trap: host call failed: unresolved import api-ms-win-crt-utility-l1-1-0.dll!qsort (probe token 0x14b077720, guest return 0x14227b245) args=[94cf083e0, 30, 10, 14258e150]; 0 frame(s)
stop: kind=unresolved-import symbol=api-ms-win-crt-utility-l1-1-0.dll!qsort detail=unresolved import api-ms-win-crt-utility-l1-1-0.dll!qsort (probe token 0x14b077720, guest return 0x14227b245) args=[94cf083e0, 30, 10, 14258e150]
guest: post-return rip=0x14227b245 rsp=0x14b88fce0 rbp=0x0 rflags=0x6 rax=0x94ced0540 rbx=0x0 rcx=0x94cf083e0 rdx=0x30 rsi=0x14b88fe50 rdi=0x94cdca9a0 r8=0x10 r9=0x14258e150 r10=0x14edd4 r11=0x94cf083e0 r12=0x0 r13=0x0 r14=0x1453ec0f0 r15=0x0
guest note: RIP is the guest return address; RSP is after the host return-address pop; this is general-purpose state, not XMM/YMM or segment bases
frame: none — this start created no graphics device and presented no frame
```

At that historical stop the call was `qsort(base=0x94cf083e0, count=48, width=16,
compare=0x14258e150)` and qsort had no implementation. That stop selected qsort as the next
provider milestone at the time; it was subsequently implemented, and later passes advanced
through the window path to `d3d12_xs.dll!D3D12XboxCreateDevice` (the current boundary above).
That earlier run had not reached a D3D12.X call; the current run has, and still has no device,
swap chain or frame. `H GFX` and `J RENDER` remain blocked.

## Verified VIctory + Game Porting Toolkit frame (2026-12-04, historical)

VIctory is a separate Wine/D3DMetal runtime, not ARCANE, and it is no longer the launcher's Xbox
Play path. The frame below is historical external evidence; it does not change the native engine
status. The toolkit was verified before installation:

- DMG: `~/Downloads/Game_Porting_Toolkit_4.0_beta_3.dmg`, 104,666,842 bytes,
  SHA-256 `32ce206597e392267574a6c423ef80b9eab8b3c710d8957f011d2b106393b87b`.
- Installed D3DMetal: `target/wine-cx/lib/external/D3DMetal.framework/Versions/A/D3DMetal`,
  `CFBundleShortVersionString = 4.0b3`, with `libdxcompiler.dylib` present.
- VIctory `setup.sh` completed with exit 0. `victory.exe` is 100 MB at
  `target/x86_64-pc-windows-gnullvm/release/victory.exe`; the Wine prefix is
  `target/wineprefix-play`. Wine remains the setup-produced CrossOver build (`wine-11.0`).

The exFAT dump at `/Volumes/T7 Shield/PS5/GTA6` has its executable at the root and its packages
under `Game/`. It was never copied or changed. An APFS cache stage at
`~/Library/Caches/Elvora/Victory/GTA6-stage` exposes the nested files with 44 absolute symlinks
(including `appdata0.rpf` and the `data/` and `pack/` directories), so VIctory sees the flat
layout it requires without duplicating the 161 GB package set. That legacy path was recognized
only after its symlinks were verified to point at this dump. New stages used a stable
source-path hash (`<folder>-<hash>-stage`) so same-named dumps could not share one. The former
VIctory path created and reused a verified stage automatically for a nested dump, and its panel
offered an explicit **Stage game files** row plus **Recheck**. The current ARCANE Play gate does
not stage files. The stage is a symlink view, not a copy; it
does not itself enforce read-only access, so the no-write guarantee is a property of the run
observed here, not of the filesystem links.

The launch used:

```sh
VICTORY_GAME_DIR="$HOME/Library/Caches/Elvora/Victory/GTA6-stage" \
WINEPREFIX="$HOME/Documents/VIctory-macOS/target/wineprefix-play" \
VICTORY_SET=16gb ./tools/macos/victory.sh run \
  'Z:\\Users\\kanishk\\Library\\Caches\\Elvora\\Victory\\GTA6-stage\\game_scarlett_master.exe' \
  --console series-s --execute
```

The runtime log reached **30.0 fps / 33.3 ms per frame / 19 draws per frame** and reported
`frame presented ... frame=1024`. A screen capture at that point shows the title's **Account
Picker** frame with the VIctory overlay (`Americas | Victory 30 fps 33.3 ms/frame 19
draws/frame`). Evidence:

- `~/Library/Caches/Elvora/Victory/evidence/gta6-account-picker.png`, 2.5 MB,
  SHA-256 `89f08a11541a0ed73759944599509711b11834b622e1efcddfbeff92668baef6`.
- Monitor peak: swap **3,696.88 MB** used, minimum **72 MB** free pages, GPU **21–62%**,
  `victory.exe` RSS around **538 MB** peak. The watchdog would have stopped the run above
  **6,144 MB** swap or below **64 MB** free; neither threshold was reached.
- The run was stopped through `VICTORY_QUIT_FILE`; it exited **0**, with no `wineserver -k`
  fallback and no process left behind.

This is evidence of a rendered title **frame at the Account Picker**, not gameplay: no click,
key or controller input was injected, and the world/entry path was not reached. The native
ARCANE path now has a genuine device but no frame; its measured instruction progress below is
unchanged.

> **Runtime bridge + locked-ALU pass (2026-12-04).** `arcane xbox-load --victory`
> consults the separate VIctory bridge, verifies all three known-build watchdog
> patches against mapped guest memory, applies them (3/3), and checks the
> startup archive (found under `Game/appdata0.rpf`). No game file is modified.
> With those patches and the newly implemented locked byte ALU forms (`f0 20`),
> a **250,000,000**-instruction run reaches the limit with no fault
> (`instructions=250000000`, 214.6 s, 1.16M instructions/s, guest-heap peak
> 1,245,184 bytes). Before that CPU fix, a 500M attempt stopped at 193,044,714
> instructions on `lock and byte ptr [r10+r9], r9b`. With the fix, a 500M-budget
> run reaches **263,231,341** instructions and stops on the diagnostic probe for
> `api-ms-win-crt-utility-l1-1-0.dll!qsort`, the next unresolved CRT import; the
> probe is diagnostic, and the unresolved-import gate still refuses a normal
> run. This is execution progress, not a playability claim: no graphics device,
> frame or gameplay exists **on the ARCANE path**.
>
> **ARCANE launcher gate (2026-12-04).** The launcher's Xbox action now invokes
> the bundled ARCANE native runtime, not VIctory: it runs `arcane xbox-stages
> <title>`. The command is read-only. It loads and inspects
> the image without executing guest code, writes no game file, and creates no
> APFS stage. The launcher parses `F ENTRY`, `H GFX` and `J RENDER`, then shows
> the exact blocker. It starts no game process and never falls back to VIctory.
> On the real dump, `H GFX` and `J RENDER` are `BLOCKED`, and `F ENTRY` is also
> `BLOCKED` by unresolved imports; there is no ARCANE frame or gameplay. VIctory
> remains only the prior external runtime whose verified Account Picker frame is
> recorded above, not the launcher's play path.
>
> **Support-DLL pass (2026-12-03) — supersedes the import counts below.** The loader now maps the
> package's own DLLs into the guest space and binds imports to their real export addresses. Live
> `xbox-stages`: **354 bound (209 to shipped-DLL exports), 4 partial, 229 unresolved** across 68
> modules — down from 155/428. Seven images load (`msvcp140`, `vcruntime140`, `vcruntime140_1`,
> `XboxBvhBuilder`, `amd_fidelityfx_loader_xbox`, `libHttpClient.GDK`, `Bink2Scarlett`); none is
> skipped and no import is missing from a shipped module's export table. Their own import closure
> is **319 bound / 278 unresolved**, so `F ENTRY` is still `BLOCKED` (`unresolved=507` across the
> title and its images). Real `vcruntime140` code now executes, which required eight SSE2 forms in
> the interpreter plus the `rand_s` CRT import that `msvcp140` calls during static initialisation;
> the 150M-instruction trace then completes: `instruction limit of 150000000 reached`,
> 15,367–16,320 ms and 9.06–9.61M instructions/s across repeated runs. Details:
> `docs/xbox-support-dlls.md`. Entry, TLS for the new images, `DllMain`, run-time file loading and
> the 229 host implementations remain open; nothing here is a playability claim.
>
> **Previous verified real-title run (2026-12-03, RPF mount pass — supersedes the header-only run
> below).** The trace now advances past the RPF header/TOC read. After reading `appdata0.rpf` at explicit
> offsets `0`, `0x1000` and `0x22b0`, it opens every top-level archive through
> `IDStorageFileX`/`CreateFileW`: `anim.rpf`, `appdata0.rpf`, `audio.rpf`, `common.rpf`,
> `data.rpf`, `levels.rpf`, `movies.rpf`, `navmeshes.rpf`, `packs.rpf`, `script.rpf`,
> `shaders.rpf` and `textures.rpf`. It then reads large explicit offsets (the trace reaches
> `0x222588000`) and stops only on the `--execute 150000000` instruction budget, not on an
> unsupported instruction, unresolved import, memory fault or contended lock. A read-only guest
> dump at the same stop (`--dump 0x94ce30000:0x10000`) contains the decoded directory strings
> `common.rpf`, `data.rpf`, `levels.rpf`, `navmeshes.rpf`, `audio.rpf`, `packs.rpf`,
> `textures.rpf`, `anim.rpf`, `movies.rpf`, `script.rpf`, `shaders.rpf` and the mount namespaces
> `platform:/`, `common:/`, `story000:/` beside the `9FPR` header. This is direct guest-memory
> evidence that the title decoded and enumerated directory names, not a host-side guess; entry
> offsets/sizes were not separately dumped. This proves the
> header/TOC read completes and every top-level archive opens; the trace does **not** independently
> dump decoded TOC names/extents, and does **not** prove complete TOC extraction, a graphics device,
> a frame or gameplay **on the ARCANE path**. The exact instruction count is measured:
> `instruction limit of 150000000 reached (instructions=150000000)`.
>
> At this commit the live `xbox-stages` result is **155 bound, 4 partial, 428 unresolved** across
> 68 modules: four `xmem` default-heap exports (`XMemAlloc`, `XMemAllocDefault`, `XMemFree`,
> `XMemFreeDefault`) are installed as **partial** handlers for the zero-attribute path, while
> physical-page and tools-memory exports remain unresolved. Real 150M-instruction runs with the new
> ASTRIX line report 14,538–14,996 ms total across four runs, 150,000,000 instructions,
> 10,002,167–10,317,671 instructions/s, and a 1,245,184-byte guest-heap peak. These are repeated
> runs, not a before/after speedup claim. The 139/448 and 129/458 figures below are historical runs.
>
> The pass also fixed the real blockers observed on the way here: VEX byte unpack, byte SAD and
> word multiply-add (`VPUNPCKLBW/HBW`, `VPSADBW`, `VPMADDWD`), 32-bit `BEXTR`/`BZHI`
> zero-extension, `VPERMILPS/PD` immediate forms, VEX.B in `VPEXTRD`, a CRT `malloc`/`calloc`/
> `realloc`/`free` arena, `strcpy`/`strrchr`/`strstr`/ASCII `ctype`/`vsscanf` (`%s`), and
> wait-without-the-GDK-mutex retry for contended critical sections and SRW locks. Tests:
> `arcane-cpu` **93 passed**, `arcane-xbox` **191 passed**, full workspace **469 passed**, Clippy
> clean for the workspace.
>
> **Superseded header-only run (2026-12-03, after explicit-offset file reads; retained only as
> history, not the current result).**
> The superseded read-only title run reported **139 bound / 448 unresolved imports across 68 modules**.
> It invokes the real legacy v0 `GameInputCreate`, receives `S_OK`, calls `AddRef`/`Release`, and
> registers an eight-argument `RegisterDeviceCallback` (`S_OK`, token `1`) against a genuinely
> empty device set. It then obtains the DirectStorage factory for
> `62959d11-d45f-4884-a0a3-f7862ea243ae`, configures a real **32 MiB** host staging buffer
> (`SetStagingBufferSize`), opens `G:\\appdata0.rpf` through both `OpenFile` and a real
> read-only Win32 `CreateFileW` handle, obtains its real size and timestamps, and continues
> through `strcspn`. The title supplies a local `OVERLAPPED` with offset 0 on its second 4 KiB
> read while the host file position is 0x1000; the provider now honours that explicit offset
> instead of inheriting the position. The assembled 0x360-byte RPF9 header therefore begins with
> `39 46 50 52` and its plaintext header fields (including `header_length = 0x360`) are correct.
> This is a real data-correctness fix, not a successful archive mount: the codec-compressed table
> of contents at header `+0x1f0` is still not decoded, the exact codec/format is not established,
> and the guest object
> passed to `0x142237320` remains null.
> The console `IDStorageFileX` interface is implemented as documented: `Close` at slot 3 and
> `GetHandle` at slot 4, with no `GetFileInformation` slot; `GetHandle` returns a real read-only
> duplicate handle that reaches the Win32 file provider. In that superseded trace the stop was a
> **null file-object result** at `0x142237320`. The constructor at `0x140fc21c0` succeeds and returns a real 0x60-byte
> guest object (vtable `0x1462fd890`) with a device pointer at `+0x10`, a guest handle object at
> `+0x18`, and size `0x22b0` at `+0x28`. The caller then invokes slot 1 (`0x140fc2490`); it
> allocates a 0x80-byte inner object, but the inner object's virtual predicate at `+0x3a0`
> (`0x140fc2530`) requires `[inner+0x30] != 0`, and that field is zero. The method stores a null
> qword through its out pointer and destroys the inner object. The exact archive/device
> registration that must populate `inner+0x30` is not established; it is not an unresolved
> import. The guest's RPF header read
> is now byte-correct, but the TOC load/decompression path reached through `0x1406bd160`
> (`0x140536a70` reads the TOC at header `+0x1f0` through a codec table) still returns false. The
> exact codec/format and the reason for the failure are not established, and no usable mount
> exists. The stop follows **48.69–58.09 million** retired guest
> instructions (observed: 48,696,478–48,738,802 and 57,729,661–58,085,994; startup timing and
> helper-thread interleaving vary the exact count). This run does not reach a graphics call,
> device, frame, or gameplay; the next blocker is the RPF table-of-contents decryption/mount path,
> not an unresolved import. The count is measured, not estimated:
> `Interpreter::last_instructions()` records completed instructions even when execution fails.
>
> The historical 448-entry, category-classified unresolved inventory is in
> [`gta6-import-inventory-2026-12-03.md`](gta6-import-inventory-2026-12-03.md). It predates the
> explicit partial default-XMem bindings; the live loader now reports 428 unresolved plus 4
> partial imports. No unresolved import
> was reached before the superseded stop, so the inventory records call sites and invocation counts as
> not established rather than inventing them.
>
> The older paragraphs below are **historical pre-correction evidence** and their 129/458 count,
> XMM3 wording and DirectStorage stop are superseded by this current run. The historical 48.70M
> figure is superseded by the 48.69–58.09M range of the current explicit-offset run.

> **Historical pre-correction real-title run (2026-12-03, before the RPF mount pass).** The
> mounted title mapped, relocated, installed TLS, ran both callbacks, and entered guest code. It
> reported **129 bound / 458 unresolved imports across 68 modules**. The startup path exercised
> `OpenThread`, `GetThreadId`, thread/process priority and boost calls, thread-group affinity,
> `GetSystemTimePreciseAsFileTime`, the user-default locale/geo exports, `strtok_s` and `strchr`,
> then invoked `GameInputCreate`, `AddRef`, `Release`, and a callback registration before reaching
> `XCRDAPI.dll!DStorageGetFactory` (guest return `0x141d8e4f5`).
>
> **GameInput ABI correction.** The trace's callback was labelled `RegisterSystemButtonCallback`
> because the old provider exposed the v2 17-slot vtable. Its arguments were
> `[this, 0, 0x40000, 1, 2, 0x149ab3020]`: device null, input kind Gamepad (`0x40000`), status
> Connected (`1`) and enumeration Blocking (`2`). That is the legacy **v0** `RegisterDeviceCallback`
> slot, not the v2 system-button method; the provider was reading only six of its eight arguments.
> The provider now exposes the 22-slot v0 interface returned by the raw `GameInputCreate` export,
> with the v0 IID `11be2a7e-4254-445a-9c09-ffc40f006918`, real empty-device callback tokens, legacy
> `UnregisterCallback(token, timeout)`, and `StopCallback` that stops delivery without freeing the
> token. The IID/layout is inferred from the raw export and the callback shape; the trace did not
> call `QueryInterface`, so the IID itself was not directly observed. Focused unit and synthetic-guest tests pass; the guest test reserves the fourth float
> argument slot and verifies the following context/callback/token stack positions, but it does not
> execute a floating-point instruction into XMM3.
>
> **Historical verification gap (before the current run).** The external `T7 Shield` volume
> disappeared after the first trace, so the corrected v0 provider had temporarily not been rerun
> against the real title. That gap is closed by the current run above. The pre-correction trace
> remains useful history: at that time the next stop was `DStorageGetFactory`. The current run
> now passes that factory, the staging-buffer slot, `OpenFile`, and real Win32 file reads. There
> is still no rendering or gameplay, and no graphics device has been created **on the ARCANE
> path**. The sections below
> retain historical counts where they describe older runs; where they conflict with the current
> block, the current block wins.

## Reproduce

```sh
cd elvora-launcher/rust

# Staged, read-only report. This does not execute guest code.
cargo run -q -p arcane -- xbox-stages "/Volumes/T7 Shield/PS5/GTA6"

# Real execution trace. `--probe-unresolved` installs non-returning diagnostic probes, so an
# unresolved import is named instead of being reported as a working binding. Give this several
# minutes: one static initializer runs an embedded arithmetic decoder for tens of milliseconds of
# host time and tens of millions of guest instructions.
cargo run -q -p arcane -- xbox-load \
  "/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe" \
  --probe-unresolved --execute 100000000

# Focused suites
cargo test -p arcane-cpu --lib
cargo test -p arcane-xbox --lib
cargo test -p arcane-mem --lib
cargo test -p xbox-detect --lib
```

A single `_initterm` callback is allowed up to 500,000,000 guest instructions. The limit is a
runaway guard, not an execution budget: the current trace reaches the 150,000,000 instruction
budget with no guest fault. It does not prove that boot would complete beyond that budget.

## Current staged result

```text
A PARSE: READY — PE32+ accepted, 11 section(s)
B MAP: READY — base 0x140000000, image 0xb06d000, 120179340 mapped section byte(s)
C RELOC: READY — 598282 applied (0 HIGHLOW, 598282 DIR64), delta +0, 0 unsupported
D IAT: PARTIAL — 364 bound (209 to shipped-DLL exports), 8 partial, 215 unresolved across 68 module(s); support: 7 image(s), 319 bound, 278 unresolved
E TLS: PARTIAL — index 0 at 0x146e08b2c, 5248 byte template, 2 callback(s), TEB slot block 0x14b073000
F ENTRY: BLOCKED — entry 0x1456a1ec8, executable=true, imports_resolved=false; this command does not execute
G GDK: BLOCKED — 378 host handler(s), 315 guest export(s), 493 import(s) without a provider
H GFX: BLOCKED — 3 d3d12_xs import(s), 2 bound device/policy handler(s), 1 unresolved; this static command executes no guest code, so this does not report device creation
I ASSET: PARTIAL — 22 RPF package(s), 17 PE file(s) discovered read-only; this static command opens no archive. Native start performs one bounded read-only decode (mesh, meta, PSIN or RBF0) and reports READY or BLOCKED
J RENDER: BLOCKED — depends on H (graphics device) and a sustained guest run
```

The sample above is the current staged result. `F ENTRY` is deliberately BLOCKED even though the
entry is executable: 493 imports across the title and its images are unresolved and 8 are partial,
so this command cannot claim a startable title.
The real execution trace uses diagnostic probes to get further and is not evidence that those
imports work. The static harness prints a `G-INPUT` line: `PARTIAL` means the legacy v0
empty-device provider is bound but this command executes no guest code; it never claims the object
was created. The unresolved-import probe logs the first arguments, and the real run now passes
DirectStorage and the RPF header read, opens all top-level archives and stops on the 150M
instruction budget, not on a null file object or an unresolved import. The read offset fix is what
makes the RPF header bytes correct; it does not decode the table of contents.

The older null-file-object stop at `0x140fc2490`/`0x142237320` is retained below only as
historical evidence of the superseded trace.

## Performance pass (2026-12-03)

The measured startup bottleneck was guest execution, not PE loading. On the same read-only title, an
`xbox-load --execute 1000000` run was **20.89–21.53 s before** this pass. After the changes, eight
runs ranged from **8.03 s to 9.22 s** (median about 8.60 s); three consecutive runs after the final
dispatch gate measured 8.03, 8.04 and 8.49 s. A full startup run
reached the same guest fault in **9.99–10.07 s** across two independent measurements; that
end-to-end figure was not repeated enough times for a median. PE load itself was
only about 0.04–0.17 s, so no loader/image cache was added: it would add invalidation and memory
risk without a meaningful boot win.

Implemented generic improvements:

1. `LoadedXbox::read`/`fetch` copy directly into the caller's buffer inside the guest-space lock,
   removing a `Vec` allocation and second copy for every guest access and instruction fetch.
2. `Cursor` fetches a 16-byte instruction window once per instruction instead of separately
   fetching opcode, prefixes, ModR/M, SIB and immediates, with an exact-width fallback at executable
   boundaries so permission checks remain strict.
3. `GuestSpace::region_at`/`check` use binary search over the sorted region table instead of a
   linear scan for every access.
4. The interpreter skips the host-token hash lookup when the guest RIP is outside the inclusive
   range of registered tokens; normal guest code is outside that sparse range.
5. `xbox-detect::pe::read_bytes` parses the bytes the loader already read, avoiding a second open
   and read of the executable.

Guest-heap evidence: the 1,000,000-instruction run reports 327,680 bytes of GDK heap in use and no
allocation failures; the full startup run reports 524,288 bytes. This is guest heap only, not host
RSS or total allocator traffic. The change removes one host `Vec` allocation per guest access, but
the process-level memory saving was not separately profiled. No game file was written.

**Persistent shader cache: not implemented; an in-process pipeline cache exists.** Part 6 now
has one real GTA VI RDNA image-copy translator, Apple's Metal compiler, a genuine
`MTLComputePipelineState` and an in-process cache keyed by entry point and source. It still has no
general RDNA decoder or title-requested shader path, so a versioned persistent cache would cover
only that one operation group and its fixed resource shape. The existing converted-game launch
path already uses `CONCORDIA_SHADER_CACHE_DIR` for its external toolkit; ARCANE does not claim that
cache. A persistent ARCANE cache should wait for broader descriptor/root-state support and then
use a content/descriptor/device key, atomic writes, LRU eviction and explicit hit statistics.

## What was independently exercised

| Check | Evidence |
| --- | --- |
| Map and relocate the real title | `xbox-stages`: 120,179,340 section bytes, 598,282 DIR64 relocations, zero unsupported |
| Import inventory and binding | 155 imports bound, 4 partial, 428 unresolved, 68 modules; every unresolved symbol is listed by `xbox-load`; ws2_32 ordinal 115 resolves through the provider's stable ordinal table to `WSAStartup`; four default XMem heap exports are explicit partials while physical-page/graphics classes are refused explicitly |
| TLS directory, zero-based index, TEB slot | 5,248-byte template, 2 callbacks, index 0, TEB TLS block installed |
| TLS callbacks | Both callbacks ran (`0x1455dd4f4`, `0x1455e2ebc`) before entry; the entry then registers a per-thread exit callback through the CRT |
| Guest entry and CRT startup | Entry `0x1456a1ec8` begins; `_initterm_e` completes; `_initterm` executes the static constructors, including `0x14271a3f0`, which previously trapped in the heap allocator and now completes. CRT startup continues through `GetStartupInfoW`, SRW locks, `GetModuleFileNameW`, `LoadLibraryExW`, `wcsrchr`, one app-state and one app-constrained-change notification registration, `__p___argv`/`__p___argc`, Winsock startup, `CreateSemaphoreW`, and `LoadLibraryW`. The heap reports 12 requests, 0 failures, 327,680 bytes used |
| GDK API-impl resolver | The six documented `xgameruntime.dll` entry points (`InitializeApiImpl`, `InitializeApiImplEx`, `InitializeApiImplEx2`, `QueryApiImpl`, `UninitializeApiImpl`, `XErrorReport`) are provided with their documented signatures. The real title called `InitializeApiImplEx2` with `gdk=0x633600002712`, `gs=0x65f400001edd`, `flags=2`, `options=0`, the values observed in the real-title trace. The Ex2 options record is parsed as the documented `{ unknown = 1, isInline, gameConfig }`: the default null/non-inline record is accepted, while inline or file configuration returns `ERROR_NOT_SUPPORTED` instead of a false `S_OK`. `UninitializeApiImpl` and the high-level `XGameRuntimeUninitialize` invalidate the COM object, and a later `QueryApiImpl` returns `ERROR_NOT_SUPPORTED`; the high-level `XGameRuntimeInitialize` enables the same resolver state. Only `XThreadingImpl` is modelled, and every task-queue/time-sensitive COM method validates its `this` argument against the real object. Uninitialize also clears the process task queue and retires every queue handle. |
| XThreading object | `QueryApiImpl` returned a real guest object for `XThreadingImpl` (`073b7dcb-1fcf-4030-94be-e3c9eb623428`); its vtable stores host-call tokens, so IUnknown and the modelled methods execute without synthesized guest code. The title called `XThreadAssertNotTimeSensitive`, `Release`, queried the interface again, and created a task queue with modes (1, 1), exactly as documented |
| Honest GDK refusals | A later `QueryApiImpl` for `XNetworkingImpl` (`37e56907-2f10-41e8-b72f-36edb185331a`, interface `bf2346b2`) returned the documented `HRESULT_FROM_WIN32(ERROR_NOT_SUPPORTED)` (`0x80070032`) and a null object; the title handled the failure and continued. Task-queue callback submission and unmodelled `XThreadingImpl` methods stop with an explicit unsupported message rather than a silent success |
| Resolved int3 root cause | The trap at `0x1422106e0` was the allocator's out-of-memory path. The allocator (`0x140069d80`) loaded the two qwords at `+0x1238`/`+0x1240` with `vmovdqu`, moved the low lane with `vmovq %xmm0, %rcx`, and extracted the high lane with `vpextrq`. The interpreter implemented `VEX.128.66.0F.W1 7E /r` (`VMOVQ r/m64, xmm`) as a load into xmm instead of a store to the r/m operand, so `vmovq` overwrote xmm0 with the object's first qword and left `rcx` stale. The allocator then compared the rounded request against a corrupted counter and took its OOM path, which calls the `+0x30` trap slot. Fixing the instruction direction makes the counters advance correctly; the runtime no longer reaches `0x1422106e0` |
| Previous stop → current stop | The earlier null-file-object stop is passed. The RPF mount pass reads `appdata0.rpf` at explicit offsets `0`, `0x1000` and `0x22b0`, then opens all twelve top-level archives (`anim`, `appdata0`, `audio`, `common`, `data`, `levels`, `movies`, `navmeshes`, `packs`, `script`, `shaders`, `textures`) and reads large explicit offsets up to `0x222588000`. The run ends only on the **150,000,000**-instruction budget (`instructions=150000000`), with no CPU, memory, contended-lock or unresolved-import failure. This establishes the header/TOC read and archive-open path; complete TOC extraction and a graphics device/frame remain unverified |
| Explicit-offset file reads | `ReadFile` now reads a readable non-null `OVERLAPPED.Offset` on no-buffering handles and leaves the file position unchanged for that read; an ordinary handle with a garbage pointer keeps the sequential path. The focused file test covers offset 0/4, `OffsetHigh`, EOF, invalid handles, and position preservation, and confirms `FILE_FLAG_OVERLAPPED` creation is refused because true asynchronous completion is not implemented. Evidence from the real title: the second 4 KiB read's local `OVERLAPPED` offset is 0 while the host position is 0x1000, and the resulting header block begins `39 46 50 52` instead of the previous payload bytes |
| Windows providers | Time/profile/process/thread identity, last error, QPC/QPF, ticks, CRT initializer execution, TLS-backed globals, per-thread TEB/TLS for `CreateThread`, critical-section state, events, module-handle HLE, bounded memory primitives, synthetic registry with a guest-accepted OEM `ConsoleMode`, recursive mutexes, `IsProcessorFeaturePresent`, `RtlCaptureContext`, `RtlLookupFunctionEntry`, `_time64`, `std::_Random_device`, `__stdio_common_vsprintf` |
| Interpreter additions | VEX `VPUNPCKLBW`/`VPUNPCKHBW`, `VPSADBW`, `VPMADDWD`, 32-bit `BEXTR`/`BZHI` zero-extension, VEX.B in `VPEXTRD`, and immediate `VPERMILPS`/`VPERMILPD`; 16-bit `XCHG`/`TEST`/`DEC`/`MUL`/`DIV`, `BEXTR`, `BZHI`, `VPINSRW`/`VPEXTRW`, `VCVTSD2SS`/`VCVTSS2SD`, `VRSQRTSS`, `VINSERTF128`, `VMASKMOVPS`, 128-bit `VPSUBD`/`VPSUBW`/`VPSUBB`, scalar-SS and packed 128/256-bit FMA in all three operand orders, `VPTEST`, `ROL`/`ROR` for 8/16/32/64-bit operands with x86 flag rules, correct 8/16-bit `SAR`, FS and GS segment bases, locked `ADD` with a byte/word/dword/qword immediate, `RDFSBASE`/`RDGSBASE`/`WRFSBASE`/`WRGSBASE`, 16-bit `CMOVcc` including the memory-source form, and the corrected `VMOVQ r/m64, xmm` store direction |
| HLE additions | CRT `malloc`/`calloc`/`realloc`/`free`, `strcpy`, `strrchr`, `strstr`, ASCII ctype (`isspace`/`isalpha`/`isdigit`/`isalnum`/`isxdigit`/`isupper`/`islower`/`isprint`/`ispunct`/`iscntrl`/`isgraph`/`toupper`/`tolower`), `__stdio_common_vsscanf` (`%s` and numeric/char forms), and dispatcher retry for contended critical sections/SRW locks; `_register_thread_local_exe_atexit_callback` (recorded separately from the process-exit list), `GetStartupInfoW` (zeroed console-less `STARTUPINFOW`, `cb = 104`), `_get_narrow_winmain_command_line` (program name removed), SRW lock exclusive/shared acquire/release/try with real ownership state, `GetModuleFileNameA/W`, `LoadLibraryExW` for provider modules, and `wcsrchr` |
| Regression suites | `arcane-cpu`: **93 passed**; `arcane-xbox`: **191 passed**; full workspace: **469 passed**; `cargo clippy --workspace --all-targets -- -D warnings` clean; release build of `arcane` succeeded |

The test suites use synthetic PE/memory fixtures; the real-title checks use the installed package
read-only. No test writes to the game directory.

## CRT initialization progress

The runtime gets through the console-mode gate that previously blocked `_initterm`. The synthetic
registry still answers the OEM `ConsoleMode` query with `0x60`, the lowest value whose status the
caller accepts, and the condition-variable exports needed by the console loop are dynamically
resolvable, so the callback no longer waits forever on event `0x1000`.

Later static constructors create two real recursive mutexes through `CreateMutexW` (`0x101e`,
`0x101f`), query `IsProcessorFeaturePresent(23)` (`PF_RDWRFSGSBASE_AVAILABLE`, reported true
because `RDFSBASE`/`RDGSBASE`/`WRFSBASE`/`WRGSBASE` are implemented), and run an embedded
arithmetic decoder for tens of millions of guest instructions. The decoder's caller performs a
real stack-cookie check at `0x1455ea040`; implementing `ROL`/`ROR` made that check pass without
touching the check or `__security_cookie`.

### The heap-allocator int3: evidence and fix

Initializer `0x14271a3f0` previously reached a virtual call through vtable slot `+0x30`
(`0x142219be0`) that lands on an `int3; ret` stub at `0x1422106e0`. The stub is a deliberate
"must never happen" assertion in the heap's out-of-memory path, called when the allocator at
`0x140069d80` believes the request cannot fit. It is not a normal function and was not patched.

The allocator's prologue rounds the request and compares it with the 64-bit counter at
`[heap + 0x1240]`; a request above it takes the out-of-memory path. On the successful path it
loads the two qwords at `+0x1238` and `+0x1240` with `vmovdqu 0x1238(%rdi), %xmm0`, adds the
request to the low lane with `vmovq %xmm0, %rcx`, and subtracts it from the high lane extracted
by `vpextrq`. The interpreter decoded
`VEX.128.66.0F.W1 7E /r` (`VMOVQ r/m64, xmm`) as a **load into xmm**, the mirror of what the
instruction means. In the real trace at `0x14006a068`, `vmovq %xmm0, %rcx` therefore overwrote
xmm0 with the qword at `[rcx]` and left `rcx` stale; the following `movq %rcx, 0x1240(%rdi)`
stored a value unrelated to the free counter. Later allocations compared the rounded request
against the corrupted counter, took the out-of-memory branch, and invoked the trap slot.

Two regression tests pin the behavior down: a synthetic allocator epilogue that must advance the
low-lane counter and shrink the high-lane counter, and direct `vmovq` register and memory store
tests. With the
direction corrected, the same real-title run completes the initializer, reports `requests=10`,
`failures=0`, `used=196608`, and never reaches `0x1422106e0`. This is an interpreter fix, not a
game patch: no guest byte was modified.

### The GDK API-impl resolver, from miss to real objects

The six `xgameruntime.dll` entry points are the GDK static library's runtime interface, not
ordinary GDK functions: the library loads the DLL, resolves them with `GetProcAddress`, calls
`InitializeApiImplEx2`, and then obtains COM-style objects with
`QueryApiImpl(classId, interfaceId, &object)`. Their signatures and class IDs are public in the
clean-room `xgameruntime` documentation. The resolver is implemented with those contracts:
initialization records the requested versions, `QueryApiImpl` matches a class and interface
against the classes the layer actually models, and every other class returns the documented
`0x80070032` with a null object.

The real title proves the ABI: it initialized with `gdk=0x633600002712`, `gs=0x65f400001edd`,
`flags=2` and no options, then queried `XThreadingImpl` twice. The first query returned a guest
object whose vtable entries are host-call tokens; the title called
`XThreadAssertNotTimeSensitive`, then `Release`; a second query returned the same object. The second query
created a task queue with work and completion modes `(1, 1)`, matching the documented
`ThreadPool`/`ThreadPool` startup route. A later query for `XNetworkingImpl` was refused with
`0x80070032` and a null object, and the title continued rather than treating a placeholder as a
working service.

The task-queue lifecycle is implemented for what the runtime can honestly provide: creation,
port handles, duplicate, close, dispatch, terminate, and the process-queue accessors. A created
queue is empty, dispatch returns false, and callback submission or a termination callback is an
explicit unsupported error. There is no worker pool, so nothing pretends to run a callback.

After the resolver, startup registers app-state and app-constrained-change notifications (the
registrations are stored; a desktop runtime has no suspend/constrained transition to fire),
materialises `__p___argv`/`__p___argc`, calls `WSAStartup(2, &WSADATA)`, creates a
`CreateSemaphoreW`, and loads a module with `LoadLibraryW`. Ordinal-only imports are no longer
unbindable: `ws2_32!#115` resolves through the provider's stable ordinal table to `WSAStartup`,
and the loader reports any ordinal without a provider mapping as unresolved instead of guessing.

### Wide formatter and the following startup path are now exercised

`__stdio_common_vswprintf_s` is a secure UTF-16 formatter. It reads the UCRT six-argument ABI
correctly, writes UTF-16 code units, terminates with a wide NUL, distinguishes wide `%s`/`%c` from
narrow `%hs`/`%S`/`%hc`, honors precision as a count of UTF-16 code units (matching UCRT's
`wcsnlen` path, so a boundary can split a surrogate pair), and returns -1 with an empty destination
on truncation or invalid arguments. The narrow formatter's options/locale arguments were also
corrected: options are argument 0, not the locale slot. The formatter now also implements integer
precision zero and alternate octal/hex rules (`%.0d`, `%#o`, `%#x`), floating-point zero/space/`#`
flags, `%a`/`%A` with the UCRT default precision of 13, C99 `inf`/`-inf`/`nan` spelling, C-locale
`%hs` byte mapping, pointer-width `%p` hex without a `0x` prefix, subnormal `%a` values, signed
NaNs, standard/legacy rounding selection, and precision truncation by UTF-16 code units.
Eighteen focused wide/secure formatter tests cover these cases.

An earlier 2026-12-03 rerun exercised the formatter and the following thread/affinity,
priority-boost, precise-time and locale/geo calls. The superseded formatter trace stopped on the
null file object after the byte-correct RPF header reads; the current run reaches the 150M
instruction budget. The expanded formatter branches are covered by the focused tests, not by that
final trace. Options are
accepted, but only `%a`'s standard/legacy rounding bit is modeled; non-default locale objects and
legacy wide-specifier selection are not. Reproduce with:

```sh
cargo run -q -p arcane -- xbox-load \
  "/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe" \
  --probe-unresolved --execute 100000000
```

The next responsible claim is the first import or instruction after that startup path that the title
actually reaches. The current measured stop is the 150M instruction budget, not a null file object;
do not treat the formatter, GameInput tests, file opening or archive opening alone as a completed
title stage. The historical `0x140fc2490` stop belongs to the superseded trace.

## Honest limits

This section records the limits at the 2026-12-03 point; the dated sections above supersede these
numbers.

- The title has reached graphics-device initialization, but not a command queue, a rendered frame,
  or gameplay. The current real-title run is read-only and does reach the DirectStorage factory,
  `OpenFile`, byte-correct
  RPF header reads, `strcspn` and all top-level archive opens; it stops on the 150M instruction
  budget, not on an unresolved import or the historical null file object. RPF table contents are
  not yet decoded or indexed into game resources.
- Real-title reproducibility is not perfect: one run exceeded a 295-second observation window while
  a worker reported contended `EnterCriticalSection` and the main path waited in
  `WaitForSingleObject`; completed runs now report **48.69–58.09 million** retired instructions.
  The completed runs are the evidence for the range above; the occasional stall is a known runtime
  risk, not a successful stage.
- `IGameInput` exposes the legacy v0 interface with a genuinely empty device list.
  `GetCurrentReading`, `GetNextReading` and `GetPreviousReading` return
  `GAMEINPUT_E_READING_NOT_FOUND`; `GetTemporalReading` returns `E_NOTIMPL` because v0 never
  implemented it; the device lookups return `GAMEINPUT_E_DEVICE_NOT_FOUND`.
  `RegisterReadingCallback`, `RegisterDeviceCallback`, `RegisterGuideButtonCallback` and
  `RegisterKeyboardLayoutCallback` return unique real tokens, but no callback can fire because
  there are no devices or readings. The provider enforces the documented maximum of 64 live
  callbacks and fails the 65th without a token. `StopCallback` marks a token stopped while
  preserving it for `UnregisterCallback`; unregister is the operation that removes it.
  `GetTemporalReading` returns `E_NOTIMPL` as it did in the real v0 runtime and does not touch a
  disputed out-pointer signature. Dispatcher and aggregate device creation return `E_NOTIMPL` and
  require a non-null out pointer. A final `Release` invalidates the interface and clears its
  callback registrations until a later `GameInputCreate` obtains a fresh reference. The service object is
  process-lifetime like the XThreading object: `Release` records live references but does not
  reclaim its guest heap block. The raw export is v0; a v2 caller's `QueryInterface` for the v2
  IID returns `E_NOINTERFACE` rather than an incompatible vtable.
- The GDK resolver provides only `XThreadingImpl`. `XNetworkingImpl`, the user, save, display,
  system, and store classes are refused with the documented error; the title has not yet shown
  which of them it needs next.
- Task queues have no worker pool and accept no callbacks; duplicate handles share one queue
  object and refcount. App-state and constrained-change notifications are recorded but never
  fire; Winsock startup succeeds but no socket provider exists, so socket calls stay unresolved.
  Time-sensitive and Winsock last-error state are runtime-global rather than per-thread, and the
  COM object's vtable page is guest-writable (the guest can corrupt its own object, but only
  registered host tokens dispatch, so host execution is not exposed). No result in this report
  relies on simulated Xbox services, a fake GPU device, or an invented successful initialization.
- `_register_thread_local_exe_atexit_callback` records the callback but the runtime has no
  thread-exit hook, so the callback is not invoked. It is deliberately kept out of the
  process-exit list.
- `RtlLookupFunctionEntry` currently returns the documented leaf/no-entry answer because this
  runtime does not publish a `RUNTIME_FUNCTION` table for the guest image. Stack unwinding through
  guest frames is therefore incomplete; the captured `CONTEXT` itself contains the real register
  state.
- The `--probe-unresolved` mode is diagnostic only. A probe stops execution and is never presented
  as a working import.
- The macOS SwiftUI application was not modified by this runtime pass. Release packaging and
  verification are a separate step from the runtime evidence above.

## Runtime dependency graph

```text
PE32+ parse
  -> section map
  -> DIR64/HIGHLOW relocations
  -> IAT bind (measured 2026-12-03 current run: 155 complete / 4 partial / 428 unresolved)
  -> TLS template, index 0, TEB slot array
  -> TLS callbacks (2/2 ran)
  -> guest entry
  -> CRT startup (_initterm_e completes; _initterm executes static constructors)
  -> static initializers, including 0x14271a3f0, complete
  -> xgameruntime API-impl resolver (six exports, XThreading object, task queue lifecycle)
  -> app-state notifications, CRT argv, WSAStartup, CreateSemaphoreW, LoadLibraryW
  -> [IMPLEMENTED] __stdio_common_vswprintf_s (secure UTF-16 formatting)
  -> [IMPLEMENTED] strtok_s / strchr
  -> [IMPLEMENTED] IGameInput empty-device object (GameInputCreate)
  -> [IMPLEMENTED] XCRDAPI DirectStorage factory, 32 MiB staging, OpenFile and real G: file reads
  -> [REACHED] RPF header read + strcspn
  -> [REACHED] 150M instruction budget; TOC entry decode remains BLOCKED
       -> remaining CRT startup
       -> GDK service initialization
  -> [IMPLEMENTED] D3D12.X device creation (genuine Metal-backed; queue is the next boundary)
        -> Metal device (created) / command submission (Part 3)
       -> RDNA shader decode and resource binding
       -> asset streaming (RPF9 separately usable read-only)
       -> sustained frame loop
```

## Measured interpreter throughput (2026-12-05)

`xbox-start` now prints the same `astrix:` line as `xbox-load`, so the diagnostic's cost is
measured instead of inferred. On the real title, three 20,000,000-instruction runs of the committed
baseline took 8.925, 9.105 and 9.257 s of execute time (2,240,896 / 2,196,595 / 2,160,527
instructions/second execute-only; the `astrix:` line prints 2,170,831 / 2,147,453 / 2,137,002 per
second over the measured load+install+TLS+execute phases), and 290,000,000 took 59.833 s
(4,846,824/second execute-only; 4,837,597/second over the measured phases). The 20 M spread is 3.7%
across the three runs. The 290 M rate is more than twice the 20 M rate, and the two are not
like-for-like: the 20 M runs stop at `H GFX: BLOCKED` before the guest creates the D3D12.X device,
while the 290 M run reaches it (`H GFX: PARTIAL`, slots 78/79) and executes a different stretch of
the program. Only the order of magnitude is stable. The stop is unchanged — slots 78/79 and 0
frames — and no FPS is claimed. The same session's VORTEX frame
A/B, the title-requested 33.333 ms interval that caps the menu at 30 fps, and the measurement
tooling are recorded in `docs/gta6-frame-measurement-2026-12-05.md`.

## Provider matrix (implemented status, not percentage)

| Area | Status | Notes |
| --- | --- | --- |
| PE32+ map/relocations | READY | Tests plus real title |
| IAT binding | PARTIAL | Current real-title run: 155 bound, 4 partial, 428 unresolved. ws2_32 and GameInput ordinal tables; four partial default XMem exports; no dummy bindings |
| TLS/TEB | PARTIAL | Template, index 0, main TEB slot, per-thread worker TEB/TLS; attach/detach callbacks incomplete |
| x86-64 interpreter | PARTIAL | Large documented subset; explicit unsupported-instruction errors |
| Windows CRT/API-set providers | PARTIAL | Only the exports in `docs/xbox-import-dispatch.md` and this report; startup now includes `GetStartupInfoW`, `GetModuleFileNameA/W`, `LoadLibraryExW/W/A`, SRW locks, `wcsrchr`, `RegisterAppStateChangeNotification`, `RegisterAppConstrainedChangeNotification`, `__p___argv`/`__p___argc`, `WSAStartup`/`WSACleanup`/last-error, `CreateSemaphoreW`, and the secure wide formatter `__stdio_common_vswprintf_s` |
| Xbox GDK modules | PARTIAL | `xgameruntime` now includes the six API-impl exports, an `XThreadingImpl` object and task-queue lifecycle; `xmem` and the `d3d12_xs` virtual-memory policy remain; most title imports missing |
| D3D12.X | PARTIAL | Genuine Metal-backed device created and released; seven device methods implemented; command queue returns `E_NOTIMPL` |
| Metal | READY | Part 1 backend; ARCANE initialises and owns the single `MTLDevice`; no second GPU manager |
| RDNA2 translation | PARTIAL | One real GTA VI image-copy operation group (`s_load_dwordx16`, `v_lshl_add_u32`, `image_load`, `v_mov_b32`, `image_store`, waits, `s_endpgm`) translated to MSL, compiled and dispatched; no general decoder, title-requested path or graphics PSO |
| Input/audio devices | PARTIAL | Legacy v0 GameInput object with an empty device list; no GameController/CoreAudio device backend; callback tokens are real but cannot fire |
| Asset reading | PARTIAL | RPF9/read-only; no BCn/BCPack/TTPF/ADAT/AWC decode |
