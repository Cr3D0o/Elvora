# Xbox import dispatch

How a bound Xbox import becomes a running host function, and exactly which exports are covered.
The short version: IAT binding alone was not execution. The dispatch layer now registers one host
handler per bound stub token, gives it the guest memory the instruction is running against, and
applies the Microsoft x64 calling convention.

> **Support-DLL pass (2026-12-03) — supersedes the coverage figures below.**
> `docs/xbox-support-dlls.md` records the mechanism. A bound import now has two forms: a
> `HostStub` token that this dispatch layer answers, or a `GuestExport` address inside a mapped
> shipped DLL that the guest executes directly. Only the first is registered here; counting a
> guest export as a missing handler would misreport real code. Live counts: **354 bound (209
> guest exports), 4 partial, 229 unresolved** across 68 modules, with seven shipped images loaded
> (319 of their own imports bound, 278 unresolved). `GetProcAddress` returns the real export
> address from the same index, following forwarders through loaded images.
>
> **Previous startup coverage (2026-12-03 RPF mount pass).**
> `docs/gta6-runtime-status.md` is canonical. That run bound **155**, had **4 explicit
> partials**, and left **428** unresolved. It opens all twelve top-level archives through
> `IDStorageFileX`/`CreateFileW`, reads `appdata0.rpf` at explicit offsets `0`, `0x1000` and
> `0x22b0`, then reads offsets up to `0x222588000` and stops only on the 150M instruction budget.
> The header/TOC read is byte-correct (`9FPR`) and the guest dump contains the directory names;
> no null file object is the current stop. The 139/448 and 129/458 blocks below are historical
> evidence, and the RPF table of contents still has no host decoder.
>
> **Historical startup coverage (2026-12-03 pre-correction rerun).** The mounted retail title
> bound **129** imports and left **458 unresolved** across 68 modules (that historical execution
> trace reported 129/458). The
> bound set includes the Windows thread/affinity/priority-boost, profile/time, locale/geo, CRT, GDK
> and synchronization exports listed below. `xbox-load --probe-unresolved` runs both TLS callbacks,
> completes `_initterm_e`, passes the synthetic OEM `ConsoleMode` guard and the stack-cookie check,
> completes initializer `0x14271a3f0`, resolves the GDK API-impl table, creates an `XThreadingImpl`
> task queue, starts Winsock, and executes the new thread/affinity startup path. It stops at
> `XCRDAPI.dll!DStorageGetFactory` (guest return `0x141d8e4f5`); no DirectStorage factory or queue
> exists, so the import remains unresolved rather than bound to a dummy. Before that, it invokes
> `GameInputCreate`, `AddRef`, `Release` and a callback registration on the real empty-device
> `IGameInput` object. The pre-correction trace labelled that callback
> `RegisterSystemButtonCallback`; its arguments fit the legacy v0 `RegisterDeviceCallback` slot.
> The provider now exposes the 22-slot v0 interface and real callback tokens; the later run above
> reaches it and continues through DirectStorage and the first RPF reads. The secure wide formatter
> and the earlier heap `VMOVQ` fix are implemented and unit-tested.
> `GetProcAddress` returns `NULL` with `ERROR_PROC_NOT_FOUND` for names
> it cannot resolve; refusal-only graphics exports are unresolved, not bound.

## Pipeline

1. `imports::bind` walks the PE import directory, resolves each name through `gdk::resolve_export`,
   writes a 16-byte stub token into a read-only guest page and stores its address in the IAT slot.
   An unresolved import keeps a zero slot with its reason.
2. `dispatch::XboxDispatch::install` registers a `GdkImport` handler with the interpreter for every
   `ImportStatus::Bound` token and every `ImportStatus::Partial` token. Partial handlers expose only
   their documented subset and never count as resolved; unresolved imports are reported and left
   unregistered.
3. Guest code calls through the IAT slot. The interpreter sees `rip` equal to a registered token,
   pops the return address and calls `HostCall::call_with_memory`.
4. The handler reads arguments (`RCX`, `RDX`, `R8`, `R9`; later ones behind the 32-byte shadow
   space). GDK exports go to [`Gdk::call`]; kernel32 thread exports go to the dispatch-level
   `ThreadRuntime`, which can allocate guest stacks, start host threads and wait on their handles.
5. `D3D12XboxCreateDevice` now reaches a real handler that creates the guest COM device over
   Part 1's Metal backend. The device's slot 27 creates real `ID3D12Resource` objects over the
   same backend. Root-signature serialization remains unbound: a probed call stops at the
   unresolved IAT, and a direct call to an unsupported D3D12.X export is an explicit refusal,
   never a silent success.

## Coverage matrix

| Module | Export | Arguments | Handler | Status | Startup need | Tested |
| --- | --- | ---: | --- | --- | --- | --- |
| `xgameruntime` | `XGameRuntimeInitialize` | 0 | `GdkImport` | implemented | yes | unit + guest call |
| `xgameruntime` | `XGameRuntimeUninitialize` | 0 | `GdkImport` | implemented | yes | through `Gdk` tests |
| `xgameruntime` | `XGameRuntimeIsInitialized` | 0 | `GdkImport` | implemented | yes | through `Gdk` tests |
| `xgameruntime` | `XGameGetXboxTitleId` | 1 | `GdkImport` | implemented; writes guest memory | yes | unit + guest memory |
| `xgameruntime` | `XGameIsCurrentGameActive` | 0 | `GdkImport` | implemented | no | through `Gdk` tests |
| `xgameruntime` | `XGameActivate` | 0 | `GdkImport` | implemented | no | through `Gdk` tests |
| `xgameruntime` | `XGameDeactivate` | 0 | `GdkImport` | implemented | no | through `Gdk` tests |
| `xgameruntime` | `InitializeApiImpl`, `InitializeApiImplEx`, `InitializeApiImplEx2`, `QueryApiImpl`, `UninitializeApiImpl`, `XErrorReport` | varies | `GdkImport` | API-impl resolver; only `XThreadingImpl` is modelled, unmodelled classes return `0x80070032` | yes | unit + real-title trace |
| `xmem` | `XMemVirtualAlloc` | 5 | `GdkImport` | implemented in the loaded guest space, 64 KiB granularity | yes | unit + guest store to returned pointer |
| `xmem` | `XMemVirtualFree` | 3 | `GdkImport` | implemented | yes | unit |
| `xmem` | `XMemGetStats` | 1 | `GdkImport` | implemented; writes guest memory | no | unit |
| `kernel32` | `CreateThread` | 6 | `ThreadRuntime` | real host thread, guest stack, `CREATE_SUSPENDED` + `ResumeThread`, reserved return slot and 32-byte shadow space; parameter in `RCX` | yes for multithreaded titles | dispatch + thread body writes guest memory |
| `kernel32` | `OpenThread`, `GetThreadId` | 3, 1 | `ThreadRuntime` | opens a unique alias handle by thread id; alias priority/affinity/resume resolve to the owning thread | yes | real-title trace |
| `kernel32` | `Set/GetThreadPriority`, `Set/GetThreadGroupAffinity`, `Set/GetProcess/ThreadPriorityBoost` | 2/1/2/2 | `ThreadRuntime` | priority/affinity/boost metadata accepted and queryable; no host scheduler effect | yes | real-title trace |
| `kernel32` | `WaitForSingleObject` | 2 | `ThreadRuntime` | joins the host thread; `INFINITE` and finite timeouts; `WAIT_OBJECT_0` / `WAIT_TIMEOUT` | yes | dispatch test |
| `kernel32` | `CloseHandle` | 1 | `ThreadRuntime` | releases the handle; a running thread is detached and frees its own memory | yes | dispatch test |
| `kernel32` | `GetCurrentThreadId` | 0 | `ThreadRuntime` | per-host-thread guest id, main thread 1 | sometimes | through `ThreadRuntime` |
| `kernel32` | `Sleep` | 1 | `ThreadRuntime` | real host sleep | sometimes | through `kernel32` binding |
| `api-ms-win-core-synch-*` | `CreateEventW/A`, `SetEvent`, `ResetEvent` | 4, 4, 1, 1 | `ThreadRuntime` | real guest-handle event objects; named events refused | yes | dispatch + event tests |
| `api-ms-win-core-synch-*` | `WaitForSingleObjectEx` | 3 | `ThreadRuntime` | waits on a thread or event with a real deadline; no APC queue | yes | dispatch |
| `api-ms-win-core-synch-*` | `InitializeCriticalSection`, `...AndSpinCount`, `Enter`, `Leave`, `Delete` | 1, 2, 1, 1, 1 | `GdkImport` | guest 40-byte object + ownership/recursion; contended wait is explicitly refused | yes | unit |
| `api-ms-win-core-libraryloader-*` | `GetModuleHandleW/A` | 1 | `GdkImport` | stable opaque HLE module handles; NULL returns the real image base | yes | unit |
| `api-ms-win-core-libraryloader-*` | `GetProcAddress` | 2 | `GdkImport` | validates handle/name, records request, returns NULL + error 127; no fake pointer | yes | unit |
| `api-ms-win-core-sysinfo/profile` | `GetSystemTimeAsFileTime`, `GetSystemTimePreciseAsFileTime`, `GetSystemTime`, `QueryPerformanceCounter/Frequency` | 1 | `windows` | real host clock/counter, guest out-parameters | yes | unit + real-title trace |
| `api-ms-win-core-processthreads` | `GetCurrentProcess(Id)`, `GetCurrentThread(Id)`, `GetLastError`, `SetLastError`, `GetUserDefaultGeoName`/`LocaleName`, `GetUserDefaultUILanguage`/`LCID`, `GetThreadLocale` | 0/1/2 | `windows` | host process/thread identity, last error, stable `US`/`en-US` locale metadata | yes | unit + real-title trace |
| `api-ms-win-core-interlocked` | `InitializeSListHead` | 1 | `windows` | writes the 16-byte zeroed x64 SLIST header | yes | unit |
| `api-ms-win-crt-runtime/stdio/locale` | `_initterm`, `_initterm_e`, `_set_app_type`, `_configure_narrow_argv`, `_initialize_narrow_environment`, `_set_fmode`, `_get_fmode`, `__p__commode`, `__p__fmode`, `_register_onexit_function`, `_configthreadlocale` | varies | dispatch + `Gdk` | re-entrant initializer execution, guest-backed globals, onexit registry, locale state | yes | guest trace + unit |
| `api-ms-win-crt-stdio-*` | `__stdio_common_vsprintf` | 6 | `windows` | narrow UCRT formatter with options-0, legacy and standard return/termination semantics | yes | unit |
| `api-ms-win-crt-stdio-*` | `__stdio_common_vswprintf_s` | 6 | `windows` | secure UTF-16 formatter: wide/narrow strings and chars, integer precision/alternate forms, float flags and zero padding, `%a`/`%A`, pointer-width `%p`, C99 non-finite spelling, UTF-16 code-unit precision, `%a` option rounding; C locale only, non-default locale objects and legacy wide-specifier options not modeled; refusal of invalid specs and default-disabled `%n`, truncation refusal | yes | 18 focused tests + direct dispatch + earlier real-title run |
| `GameInput.dll` | `#1` (`GameInputCreate`) | 1 | `Gdk` | real per-process legacy v0 `IGameInput` (22-slot vtable, v0 IID): IUnknown, monotonic timestamp, empty device list, reading/device-not-found failures; callback registrations return unique tokens but cannot fire; dispatcher/aggregate creation are `E_NOTIMPL`; no fabricated device | yes | unit + synthetic guest + real-title GameInputCreate/AddRef/Release/callback invocation (pre-v0 correction) |
| `XCRDAPI.dll` | `DStorageGetFactory` | 2 | `Gdk` | real factory for the observed `IDStorageFactoryX2` IID; configures a real 32 MiB host staging buffer; `OpenFile` and `IDStorageFileX` use real read-only Win32 handles; unsupported queue/completion slots refuse explicitly rather than returning a fake object | yes | real-title trace + focused tests |
| `vcruntime140` / CRT string | `memset`, `memcpy`, `memmove`, `memcmp`, `strlen`, `strchr`, `strtok_s` | 3/1/2/3 | `windows` | bounded/chunked guest-memory semantics; `strchr` reports the first matching byte; `strtok_s` updates the guest context and writes token terminators; explicit refusal beyond the 1 MiB scan limit | yes | unit + real-title trace |
| `advapi32` | `RegOpenKeyW`, `RegQueryValueExW`, `RegCloseKey` | 3, 6, 1 | `GdkImport` | synthetic monotonic handles for predefined hives; HKLM OEM `ConsoleMode` is a synthetic `0x60` DWORD (the lowest value whose returned status the caller accepts; zero trips its assertion), every other value is `ERROR_FILE_NOT_FOUND`, a closed handle is invalid | yes | unit |
| `d3d12_xs` | `D3D12ConfigureVirtualMemoryX` | 1 | `GdkImport` | policy validation only; no device | no | unit |
| `d3d12_xs` | `D3D12XboxCreateDevice` | 4 | `GdkImport` | genuine Metal-backed `ID3D12Device11` guest COM object; implemented device slots including 0–2, 7, 13, 15 (`D3D12GetDescriptorHandleIncrementSize`), 26, 27, 36, 37, 73 and 78–81, and queue slots 8/48; slot 27 creates real Metal buffer/texture `ID3D12Resource` objects; slot 8 and console slot 48 create real DIRECT/COMPUTE/COPY `MTLCommandQueue` objects; slot 36 creates a real `MTLSharedEvent`-backed `ID3D12Fence` with CPU signals, queue signal/wait and guest event notification; single-plane `PresentX` presentation is implemented, while swap-chain creation remains unimplemented | yes for graphics | unit + GTA VI real-title trace + app resource/queue/fence probes |
| `d3d12_xs` | `D3D12SerializeVersionedRootSignature` | 0 (see note) | `GdkImport` | **unresolved**, direct call is an explicit `NotSupported`; no fake object | yes for graphics | refusal test |

`D3D12SerializeVersionedRootSignature` is not in the `D3D12X*` prefix group in
`argument_count`, so it currently reads 0 arguments; that is harmless only because the import is
unresolved and cannot be called. Implementing it requires an explicit 3-argument ABI row first.
`D3D12XboxCreateDevice` has the verified four-argument signature (adapter, creation parameters,
RIID, output) and is bound. The observed GTA VI call passes a null adapter, the creation block at
`RSP+0x1b0`, the `ID3D12Device11` IID and a stack output pointer. Device creation returns a guest
vtable whose entries are host tokens; no guest bytes are executed as host methods and no dummy
device pointer is returned. Device slot 27 (`D3D12CreateCommittedResource`) validates and
dispatches to the real Metal buffer/texture backend. Device slot 8 creates a desktop
`ID3D12CommandQueue`; console slot 48 creates its 32-byte-description queue variant (type `0x10`
maps to COPY `3`). A non-empty `ExecuteCommandLists` is still an explicit refusal until command lists
exist. The title's current out-of-scope boundary is device slot 9 (`CreateCommandAllocator`), not queue
or fence creation.

Other `xgameruntime` or `xmem` exports remain `Unresolved` at load time rather than bound to a
guess. The resolver's `XThreadingImpl` object and task-queue lifecycle are implemented; of the
title's twelve `xmem` imports, `XMemVirtualAlloc` is complete and four default XMem entries are
partial. Modules outside the GDK surface are `MissingModule`; a Windows module imported by mistake
is never silently zero-filled with a different function.

The **428 unresolved plus 4 partial** imports in the current real-title trace are listed
individually by `xbox-load`. `__stdio_common_vswprintf_s`, `strtok_s`, `strchr`, the DirectStorage
factory, the console file path and explicit `OVERLAPPED` offsets on no-buffering reads are
implemented; the measured current stop is the 150M instruction budget, not an unresolved import.
An unresolved slot is never treated as a whitelist. Dynamic `GetProcAddress`
exports, named events, contended critical sections and alertable/APC waits are explicit
limitations, not success paths.

## Invariants enforced

- A handler exists only for a token the loader actually bound.
- Arguments come only from real registers/stack slots; the loader does not read arbitrary stack
  bytes for an export that takes no arguments.
- Guest pointers are read and written through `Memory`, so image protections and bounds apply.
  An invalid pointer is a `CpuError::Host` naming the address, not a host write.
- Unsupported exports stop execution with their reason instead of returning zero.
- The GDK heap is a 64 KiB-aligned mapped region inside the loaded image's one guest space, not a
  second arena. `XMemVirtualAlloc` results are ordinary guest addresses; the CPU and every guest
  thread read and write them through the same protections. The heap range is fixed at load and
  exhausted with `OutOfMemory` rather than growing outside it. Freed blocks are coalesced and
  reused by a first-fit free list; reused blocks are zeroed before they are returned.
- A guest thread owns a stack and a one-byte `hlt` sentinel in that same space. Both are released
  after the thread stops; `WaitForSingleObject` cannot return before that cleanup.
- `CreateThread` arguments include the fifth and sixth stack arguments; the handler reads only the
  six the export defines.

## Tests

`arcane-xbox` runs these without a title:

- `install_registers_bound_tokens_and_skips_unresolved_imports`
- `a_handler_reads_registers_and_writes_guest_memory`
- `an_invalid_guest_pointer_fails_instead_of_writing_host_memory`
- `a_structured_refusal_is_an_error_not_a_silent_success`
- `arguments_come_from_the_first_four_registers`
- `a_guest_call_through_a_bound_token_reaches_the_host_handler` (full PE fixture: call → IAT →
  token → handler → `RAX` → `hlt`)
- `xmem_allocations_are_dereferenceable_inside_the_guest_space` (guest allocates, stores through
  the returned pointer, and the heap region is read-write and bounded)
- `kernel32_create_thread_runs_guest_code_and_wait_joins_it` (CreateThread → real host thread →
  guest store through the parameter → WaitForSingleObject → CloseHandle)

`arcane-mem` also has a regression test for the decommit bug this work exposed: unmapping a thread
stack must not decommit a neighbour that shares its 16 KiB host page.

## Remaining work

- The live run opens all top-level archives and reaches the 150M instruction budget; the old null
  file object at `0x140fc2490`/`0x142237320` is historical, not the current stop. The next work is
  the RPF9 table-of-contents decryption/mount path, not another import binding. The real
  empty-device legacy-v0 `IGameInput` object is implemented and covered by unit and synthetic-guest
  tests, and the current run exercises it.
- D3D12.X command allocators, command lists, descriptors, root signatures and the swap
  chain/presenter (Part 6 onward); queues, resources and fences already exist.
- More kernel32 exports (`ExitThread`, `GetExitCodeThread`, mutexes as guest handles) and per-thread
  TEB/TLS attach callbacks for guest threads.
- The rest of the interpreter (AVX-256 arithmetic, SSE3+, x87, exceptions) and the RDNA decoder.
