//! Small, honest host implementations of Windows system imports used by console titles.
//!
//! This is not a Windows emulator and does not claim the ABI of the modules it recognises. An
//! export is listed here only when its documented effect can be represented in the guest space:
//! time, process/thread identity, last-error state and query performance counters. Anything else
//! stays unresolved and is reported by the loader; a call never falls through to a dummy success.
//!
//! Microsoft x64 calling convention: the dispatcher puts the first four arguments in RCX, RDX, R8
//! and R9 (and later ones on the stack), then writes the returned `u64` into RAX.

use crate::gdk::{GdkError, GdkStatus};
use arcane_cpu::Memory;
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Windows FILETIME counts 100 ns intervals from 1601-01-01 UTC. Unix time starts 11644473600 s
/// later. Keeping the constant here makes the conversion testable without a clock abstraction.
const UNIX_TO_FILETIME_SECONDS: u64 = 11_644_473_600;
pub(crate) const QPC_TICKS_PER_SECOND: u64 = 10_000_000;
/// `sizeof(STARTUPINFOW)` on 64-bit Windows, the `cb` a console-less process reports.
const STARTUPINFOW_BYTES: usize = 0x68;
/// A guest format cannot make the host allocate an arbitrary field or output. These limits are
/// far above normal printf use but small enough to keep a malicious `%2147483647d` bounded.
const MAX_PRINTF_FIELD: usize = 4_096;
const MAX_PRINTF_OUTPUT: usize = 1 << 20;

thread_local! {
    static LAST_ERROR: Cell<u32> = const { Cell::new(0) };
    static THREAD_ID: Cell<u32> = const { Cell::new(0) };
    /// The UCRT `rand`/`srand` sequence is per-thread, not process-global. Each guest thread
    /// therefore owns its own 32-bit LCG state, initialised to the CRT's default seed of 1.
    static CRT_RAND_STATE: Cell<u32> = const { Cell::new(1) };
}

static NEXT_THREAD_ID: AtomicU32 = AtomicU32::new(2);
static PROCESS_EPOCH: OnceLock<Instant> = OnceLock::new();
/// `rand_s` seed, derived once from the clock and the process id. The counter makes every call
/// distinct even when two threads race, so the result never repeats a value the caller saw.
static RAND_SEED: OnceLock<u64> = OnceLock::new();
static RAND_COUNTER: AtomicU64 = AtomicU64::new(0);
static UNHANDLED_EXCEPTION_FILTER: AtomicU64 = AtomicU64::new(0);
static NEW_MODE: AtomicU32 = AtomicU32::new(0);
static INVALID_PARAMETER_HANDLER: AtomicU64 = AtomicU64::new(0);
static PURECALL_HANDLER: AtomicU64 = AtomicU64::new(0);

fn epoch() -> &'static Instant {
    PROCESS_EPOCH.get_or_init(Instant::now)
}

/// `EINVAL`, the UCRT error code a null `rand_s` destination reports.
const EINVAL: u32 = 22;

/// The next `rand_s` value: a splitmix64 mix of a process seed and a monotonic call counter. It
/// is not a claim of cryptographic strength; it is a distinct, well-distributed 32-bit value per
/// call, which is the documented contract of `rand_s` for a caller that only needs a random word.
fn rand_next() -> u32 {
    let seed = *RAND_SEED.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        nanos ^ (u64::from(std::process::id()) << 32) ^ 0x9e37_79b9_7f4a_7c15
    });
    let counter = RAND_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut value = seed.wrapping_add(counter.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (value ^ (value >> 31)) as u32
}

/// `srand(seed)`: sets this thread's C generator state. The UCRT return type is void.
fn crt_srand(seed: u32) -> u64 {
    CRT_RAND_STATE.with(|state| state.set(seed));
    0
}

/// `rand()`: the UCRT LCG `state = state * 214013 + 2531011`, returning bits 16..30.
fn crt_rand() -> u64 {
    CRT_RAND_STATE.with(|state| {
        let next = state.get().wrapping_mul(214_013).wrapping_add(2_531_011);
        state.set(next);
        u64::from((next >> 16) & 0x7fff)
    })
}

fn module_name(module: &str) -> String {
    let lower = module.to_ascii_lowercase();
    lower.strip_suffix(".dll").unwrap_or(&lower).to_owned()
}

/// Modules for which this layer can answer at least one export. A module in this set is not a
/// complete provider: [`resolve_export`] still decides every symbol individually.
pub fn is_module(module: &str) -> bool {
    let name = module_name(module);
    name.starts_with("api-ms-win-")
        || name.starts_with("ext-ms-win-")
        || matches!(
            name.as_str(),
            "kernel32"
                | "advapi32"
                | "bcrypt"
                | "ws2_32"
                | "winhttp"
                | "mfplat"
                | "mfreadwrite"
                | "gameinput"
                | "user32"
                | "msvcrt"
                | "vcruntime140"
                | "vcruntime140_1"
                | "msvcp140"
                | "msvcp140_1"
                | "msvcp140_2"
                | "msvcp140_atomic_wait"
                | "msvcp140_codecvt_ids"
                | "concrt140"
                | "vccorlib140"
                | "vcomp140"
        )
}

/// Whether this layer implements the named export. The module is checked first so a Windows
/// function name in an unrelated console DLL is never matched by accident.
pub fn resolve_export(module: &str, function: &str) -> bool {
    is_module(module)
        && matches!(
            function,
            "GetSystemTimeAsFileTime"
                | "GetSystemTimePreciseAsFileTime"
                | "GetSystemTime"
                | "GetCurrentProcess"
                | "GetCurrentProcessId"
                | "GetCurrentThreadId"
                | "GetCurrentThread"
                | "GetLastError"
                | "SetLastError"
                | "QueryPerformanceCounter"
                | "QueryPerformanceFrequency"
                | "GetLogicalProcessorInformation"
                | "GetTickCount"
                | "GetTickCount64"
                | "GetUserDefaultGeoName"
                | "GetUserDefaultLocaleName"
                | "GetUserDefaultUILanguage"
                | "GetSystemDefaultUILanguage"
                | "GetUserDefaultLCID"
                | "GetSystemDefaultLCID"
                | "LocaleNameToLCID"
                | "GetThreadLocale"
                | "SetThreadLocale"
                | "IsDebuggerPresent"
                | "SetUnhandledExceptionFilter"
                | "_set_new_mode"
                | "rand_s"
                | "srand"
                | "rand"
                | "RegisterClassExA"
                | "RegisterClassExW"
                | "CreateWindowExA"
                | "CreateWindowExW"
                | "PeekMessageA"
                | "PeekMessageW"
                | "ShowWindow"
                | "GetClientRect"
                | "GetWindowTextA"
                | "GetWindowTextW"
                | "GetWindowTextLengthA"
                | "GetWindowTextLengthW"
                | "GetClassNameA"
                | "GetClassNameW"
                | "GetWindowLongPtrA"
                | "GetWindowLongPtrW"
                | "tanf"
                | "sinf"
                | "cosf"
                | "atanf"
                | "asinf"
                | "acosf"
                | "sqrtf"
                | "fabsf"
                | "floorf"
                | "ceilf"
                | "truncf"
                | "expf"
                | "exp2f"
                | "logf"
                | "log2f"
                | "log10f"
                | "powf"
                | "fmodf"
                | "atan2f"
                | "fminf"
                | "fmaxf"
                | "tan"
                | "sin"
                | "cos"
                | "atan"
                | "asin"
                | "acos"
                | "sqrt"
                | "fabs"
                | "floor"
                | "ceil"
                | "exp"
                | "log"
                | "pow"
                | "fmod"
                | "atan2"
                | "_initterm"
                | "_initterm_e"
                | "qsort"
                | "_set_app_type"
                | "_configure_narrow_argv"
                | "_initialize_narrow_environment"
                | "_set_fmode"
                | "_get_fmode"
                | "__p__commode"
                | "__p__fmode"
                | "_crt_atexit"
                | "_register_thread_local_exe_atexit_callback"
                | "_get_narrow_winmain_command_line"
                | "_register_onexit_function"
                | "_set_invalid_parameter_handler"
                | "_set_purecall_handler"
                | "GetCommandLineA"
                | "GetCommandLineW"
                | "InitializeSListHead"
                | "_configthreadlocale"
                | "InitializeCriticalSectionAndSpinCount"
                | "InitializeCriticalSection"
                | "GetModuleHandleW"
                | "GetModuleHandleA"
                | "GetProcAddress"
                | "GetStartupInfoW"
                | "AcquireSRWLockExclusive"
                | "AcquireSRWLockShared"
                | "ReleaseSRWLockExclusive"
                | "ReleaseSRWLockShared"
                | "TryAcquireSRWLockExclusive"
                | "TryAcquireSRWLockShared"
                | "GetModuleFileNameW"
                | "GetModuleFileNameA"
                | "LoadLibraryExW"
                | "LoadLibraryW"
                | "LoadLibraryA"
                | "CreateEventW"
                | "CreateEventA"
                | "CreateMutexW"
                | "CreateMutexA"
                | "ReleaseMutex"
                // Condition variables are executed by the dispatch layer, which owns the guest
                // thread runtime and the condition table; the name is listed here so a static
                // import binds to a host stub instead of staying an unresolved probe.
                | "InitializeConditionVariable"
                | "SleepConditionVariableCS"
                | "WakeConditionVariable"
                | "WakeAllConditionVariable"
                // Vectored exception registration and software exception raising are executed by
                // the dispatch layer, which owns the guest thread runtime; listed here so static
                // imports (Bink2Scarlett.dll) bind to host stubs instead of unresolved probes.
                | "AddVectoredExceptionHandler"
                | "RemoveVectoredExceptionHandler"
                | "RaiseException"
                | "CreateSemaphoreExW"
                | "CreateSemaphoreW"
                | "ReleaseSemaphore"
                | "SetEvent"
                | "ResetEvent"
                | "memset"
                | "memcpy"
                | "memmove"
                | "memcmp"
                | "strlen"
                | "atoi"
                | "atol"
                | "atoll"
                | "atof"
                | "strtod"
                | "strtof"
                | "strtol"
                | "strtoll"
                | "strtoul"
                | "strtoull"
                | "_strtoi64"
                | "_strtoui64"
                | "strcpy"
                | "MultiByteToWideChar"
                | "WideCharToMultiByte"
                | "GetFileAttributesW"
                | "CreateFileW"
                | "ReadFile"
                | "GetFileSizeEx"
                | "GetFileSize"
                | "SetFilePointerEx"
                | "GetFileTime"
                | "strchr"
                | "strrchr"
                | "strstr"
                | "isspace"
                | "isalpha"
                | "isdigit"
                | "isalnum"
                | "isxdigit"
                | "isupper"
                | "islower"
                | "isprint"
                | "ispunct"
                | "iscntrl"
                | "isgraph"
                | "toupper"
                | "tolower"
                | "strcspn"
                | "strtok_s"
                | "wcslen"
                | "wcscmp"
                | "strcmp"
                | "strncmp"
                | "_stricmp"
                | "_strnicmp"
                | "wcsrchr"
                | "EnterCriticalSection"
                | "LeaveCriticalSection"
                | "DeleteCriticalSection"
                | "RegOpenKeyW"
                | "RegQueryValueExW"
                | "RegCloseKey"
                | "WaitForSingleObjectEx"
                | "__stdio_common_vsprintf"
                | "__stdio_common_vsscanf"
                | "__stdio_common_vswprintf_s"
                | "_time64"
                | "?_Random_device@std@@YAIXZ"
                | "IsProcessorFeaturePresent"
                | "RtlCaptureContext"
                | "RtlLookupFunctionEntry"
                | "RtlPcToFileHeader"
                | "UnhandledExceptionFilter"
                | "RegisterAppStateChangeNotification"
                | "UnregisterAppStateChangeNotification"
                | "RegisterAppConstrainedChangeNotification"
                | "UnregisterAppConstrainedChangeNotification"
                | "__p___argv"
                | "__p___argc"
                | "WSAStartup"
                | "WSACleanup"
                | "WSAGetLastError"
                | "WSASetLastError"
        )
}

/// How many Microsoft x64 arguments the implemented export takes. The dispatcher reads only
/// these registers or stack slots; returning `None` means the export is not implemented here.
pub fn argument_count(function: &str) -> Option<usize> {
    Some(match function {
        "_initterm" | "_initterm_e" => 2,
        "qsort" => 4,
        "_set_app_type" | "_configure_narrow_argv" => 1,
        "_set_fmode" => 1,
        "_get_fmode" => 1,
        "RegisterAppStateChangeNotification" => 3,
        "UnregisterAppStateChangeNotification" => 1,
        "RegisterAppConstrainedChangeNotification" => 3,
        "UnregisterAppConstrainedChangeNotification" => 1,
        "__p___argv" | "__p___argc" => 0,
        "WSAStartup" => 2,
        "WSACleanup" => 0,
        "WSAGetLastError" => 0,
        "WSASetLastError" => 1,
        "_initialize_narrow_environment" => 0,
        "__p__commode" | "__p__fmode" => 0,
        "_crt_atexit" | "_register_thread_local_exe_atexit_callback" => 1,
        "_get_narrow_winmain_command_line" => 0,
        "_register_onexit_function" => 2,
        "_set_invalid_parameter_handler" => 1,
        "_set_purecall_handler" => 1,
        "GetCommandLineA" | "GetCommandLineW" => 0,
        "InitializeSListHead" => 1,
        "_configthreadlocale" => 1,
        "InitializeCriticalSectionAndSpinCount" => 2,
        "InitializeCriticalSection" => 1,
        "GetModuleHandleW" | "GetModuleHandleA" => 1,
        "GetProcAddress" => 2,
        "GetStartupInfoW" => 1,
        "AcquireSRWLockExclusive"
        | "AcquireSRWLockShared"
        | "ReleaseSRWLockExclusive"
        | "ReleaseSRWLockShared"
        | "TryAcquireSRWLockExclusive"
        | "TryAcquireSRWLockShared" => 1,
        "GetModuleFileNameW" | "GetModuleFileNameA" => 3,
        "LoadLibraryExW" => 3,
        "LoadLibraryW" | "LoadLibraryA" => 1,
        "CreateEventW" | "CreateEventA" => 4,
        "CreateMutexW" | "CreateMutexA" => 3,
        "ReleaseMutex" => 1,
        "InitializeConditionVariable" | "WakeConditionVariable" | "WakeAllConditionVariable" => 1,
        "SleepConditionVariableCS" => 3,
        "AddVectoredExceptionHandler" => 2,
        "RemoveVectoredExceptionHandler" => 1,
        "RaiseException" => 4,
        "CreateSemaphoreExW" => 6,
        "CreateSemaphoreW" => 4,
        "ReleaseSemaphore" => 3,
        "SetEvent" | "ResetEvent" => 1,
        "memset" | "memcpy" | "memmove" | "memcmp" => 3,
        "MultiByteToWideChar" => 6,
        "WideCharToMultiByte" => 8,
        "GetFileAttributesW" => 1,
        "CreateFileW" => 7,
        "ReadFile" => 5,
        "GetFileSizeEx" | "GetFileSize" => 2,
        "SetFilePointerEx" => 4,
        "GetFileTime" => 4,
        "strlen" | "wcslen" => 1,
        "atoi" | "atol" | "atoll" | "atof" => 1,
        "strtod" | "strtof" => 2,
        "strtol" | "strtoll" | "strtoul" | "strtoull" | "_strtoi64" | "_strtoui64" => 3,
        "wcscmp" => 2,
        "strcpy" => 2,
        "strchr" => 2,
        "strrchr" => 2,
        "strstr" => 2,
        "isspace" | "isalpha" | "isdigit" | "isalnum" | "isxdigit" | "isupper" | "islower"
        | "isprint" | "ispunct" | "iscntrl" | "isgraph" | "toupper" | "tolower" => 1,
        "strcspn" => 2,
        "strtok_s" => 3,
        "wcsrchr" => 2,
        "strcmp" | "_stricmp" => 2,
        "strncmp" | "_strnicmp" => 3,
        "EnterCriticalSection" | "LeaveCriticalSection" | "DeleteCriticalSection" => 1,
        "RegOpenKeyW" => 3,
        "RegQueryValueExW" => 6,
        "RegCloseKey" => 1,
        "WaitForSingleObjectEx" => 3,
        "__stdio_common_vsprintf" | "__stdio_common_vsscanf" => 6,
        "__stdio_common_vswprintf_s" => 6,
        "_time64" => 1,
        "?_Random_device@std@@YAIXZ" => 0,
        "IsProcessorFeaturePresent" => 1,
        "RtlCaptureContext" => 1,
        "RtlLookupFunctionEntry" => 3,
        "RtlPcToFileHeader" => 2,
        "UnhandledExceptionFilter" => 1,
        "GetSystemTimeAsFileTime"
        | "GetSystemTimePreciseAsFileTime"
        | "GetSystemTime"
        | "QueryPerformanceCounter"
        | "QueryPerformanceFrequency" => 1,
        "GetLogicalProcessorInformation" => 2,
        "SetUnhandledExceptionFilter" => 1,
        "_set_new_mode" => 1,
        "rand_s" => 1,
        "srand" => 1,
        "rand" => 0,
        "RegisterClassExA" | "RegisterClassExW" => 1,
        // Only the first eight arguments are read by the dispatcher. The class, title and
        // geometry all live in those eight; parent/menu/instance/parameter are not needed for a
        // virtual window.
        "CreateWindowExA" | "CreateWindowExW" => 8,
        "PeekMessageA" | "PeekMessageW" => 5,
        "ShowWindow" => 2,
        "GetClientRect" => 2,
        "GetWindowTextA" | "GetWindowTextW" => 3,
        "GetWindowTextLengthA" | "GetWindowTextLengthW" => 1,
        "GetClassNameA" | "GetClassNameW" => 3,
        "GetWindowLongPtrA" | "GetWindowLongPtrW" => 2,
        "tanf" => 1,
        "SetLastError" => 1,
        "GetCurrentProcess"
        | "GetCurrentProcessId"
        | "GetCurrentThreadId"
        | "GetCurrentThread"
        | "GetLastError"
        | "GetTickCount"
        | "GetTickCount64"
        | "GetUserDefaultUILanguage"
        | "GetSystemDefaultUILanguage"
        | "GetUserDefaultLCID"
        | "GetSystemDefaultLCID"
        | "GetThreadLocale"
        | "IsDebuggerPresent" => 0,
        "GetUserDefaultGeoName" | "GetUserDefaultLocaleName" => 2,
        "LocaleNameToLCID" => 2,
        "SetThreadLocale" => 1,
        "VirtualAlloc" => 4,
        "VirtualFree" => 3,
        _ => return None,
    })
}

/// Executes one resolved Windows export. `Ok(None)` means the module is recognised but this
/// export is not implemented; the caller reports that as `NotImplemented`, not success.
pub fn call(
    memory: &mut dyn Memory,
    module: &str,
    function: &str,
    arguments: &[u64],
) -> Result<Option<(u64, GdkStatus)>, GdkError> {
    if !is_module(module) || !resolve_export(module, function) {
        return Ok(None);
    }
    let result = match function {
        "GetSystemTimeAsFileTime" | "GetSystemTimePreciseAsFileTime" => {
            write_file_time(memory, argument(arguments, 0))?
        }
        "GetSystemTime" => write_system_time(memory, argument(arguments, 0))?,
        "GetCurrentProcess" => (u64::MAX, GdkStatus::Success),
        "GetCurrentProcessId" => (u64::from(std::process::id()), GdkStatus::Success),
        "GetCurrentThreadId" => (u64::from(current_thread_id()), GdkStatus::Success),
        "GetCurrentThread" => (u64::MAX - 1, GdkStatus::Success),
        "GetLastError" => (u64::from(current_last_error()), GdkStatus::Success),
        "SetLastError" => {
            set_last_error(argument(arguments, 0) as u32);
            (0, GdkStatus::Success)
        }
        "QueryPerformanceCounter" => write_u64(memory, argument(arguments, 0), qpc())?,
        "QueryPerformanceFrequency" => {
            write_u64(memory, argument(arguments, 0), QPC_TICKS_PER_SECOND)?
        }
        "GetLogicalProcessorInformation" => get_logical_processor_information(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
        )?,
        "SetUnhandledExceptionFilter" => {
            let previous =
                UNHANDLED_EXCEPTION_FILTER.swap(argument(arguments, 0), Ordering::Relaxed);
            (previous, GdkStatus::Success)
        }
        "_set_new_mode" => {
            let previous = NEW_MODE.swap(argument(arguments, 0) as u32, Ordering::Relaxed);
            (u64::from(previous), GdkStatus::Success)
        }
        // `errno_t rand_s(unsigned int *value)`: fills the caller's dword and returns zero. A null
        // destination is the documented invalid-parameter case and returns EINVAL without a store.
        "rand_s" => match write_u32(memory, argument(arguments, 0), rand_next()) {
            Ok((_, GdkStatus::InvalidParameter)) => (u64::from(EINVAL), GdkStatus::Success),
            Ok(written) => written,
            // An unmapped destination is a guest access fault, not a handled UCRT error.
            Err(error) => return Err(error),
        },
        "srand" => (crt_srand(argument(arguments, 0) as u32), GdkStatus::Success),
        "rand" => (crt_rand(), GdkStatus::Success),
        "GetTickCount" => (
            u64::from(epoch().elapsed().as_millis() as u32),
            GdkStatus::Success,
        ),
        "GetTickCount64" => (epoch().elapsed().as_millis() as u64, GdkStatus::Success),
        // The virtual window layer does not post or queue window messages. An empty queue is the
        // truthful result: PeekMessage returns FALSE and leaves the MSG buffer untouched, so the
        // title's message pump exits instead of dispatching a fabricated message.
        "PeekMessageA" | "PeekMessageW" => (0, GdkStatus::Success),
        "GetUserDefaultGeoName" => {
            write_wide_name(memory, argument(arguments, 0), argument(arguments, 1), "US")?
        }
        "GetUserDefaultLocaleName" => write_wide_name(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            "en-US",
        )?,
        "GetUserDefaultUILanguage" | "GetSystemDefaultUILanguage" => (0x0409, GdkStatus::Success),
        "GetUserDefaultLCID" | "GetSystemDefaultLCID" | "GetThreadLocale" => {
            (0x0409, GdkStatus::Success)
        }
        "LocaleNameToLCID" => locale_name_to_lcid(
            memory,
            argument(arguments, 0),
            argument(arguments, 1) as u32,
        )?,
        "SetThreadLocale" => (1, GdkStatus::Success),
        "IsDebuggerPresent" => (0, GdkStatus::Success),
        // The host CRT owns these settings. There is no Microsoft CRT state to configure, so
        // accepting the startup call is accurate; no guest-visible allocation or handle is
        // invented. Functions that would expose the state (argv/environment pointers) stay
        // unresolved until a real environment block exists.
        "_set_app_type" | "_configure_narrow_argv" | "_initialize_narrow_environment" => {
            (0, GdkStatus::Success)
        }
        "_set_fmode" => (0, GdkStatus::Success),
        "_get_fmode" => {
            let pointer = argument(arguments, 0);
            write_u32(memory, pointer, 0)?
        }
        "InitializeSListHead" => {
            let pointer = argument(arguments, 0);
            if pointer == 0 {
                (0, GdkStatus::InvalidParameter)
            } else {
                memory
                    .write(pointer, &[0_u8; 16])
                    .map_err(|_| GdkError::GuestMemory(pointer, 16))?;
                (0, GdkStatus::Success)
            }
        }
        "InitializeCriticalSectionAndSpinCount" | "InitializeCriticalSection" => {
            let pointer = argument(arguments, 0);
            if pointer == 0 {
                (0, GdkStatus::InvalidParameter)
            } else {
                let mut section = [0_u8; 40];
                if function == "InitializeCriticalSectionAndSpinCount" {
                    let spin = argument(arguments, 1) as u32;
                    section[0x20..0x24].copy_from_slice(&spin.to_le_bytes());
                }
                memory
                    .write(pointer, &section)
                    .map_err(|_| GdkError::GuestMemory(pointer, 40))?;
                // InitializeCriticalSection returns void; its and-spin-count sibling returns BOOL.
                (
                    u64::from(function == "InitializeCriticalSectionAndSpinCount"),
                    GdkStatus::Success,
                )
            }
        }
        "memset" => memset(
            memory,
            argument(arguments, 0),
            argument(arguments, 1) as u8,
            argument(arguments, 2),
        )?,
        "memcpy" => memcpy(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            argument(arguments, 2),
        )?,
        "memmove" => memmove(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            argument(arguments, 2),
        )?,
        "memcmp" => memcmp(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            argument(arguments, 2),
        )?,
        "strlen" => strlen(memory, argument(arguments, 0))?,
        "atoi" => atoi(memory, argument(arguments, 0))?,
        "atol" => strto_integer(memory, argument(arguments, 0), 0, 10, IntegerKind::I32)?,
        "atoll" => strto_integer(memory, argument(arguments, 0), 0, 10, IntegerKind::I64)?,
        "strtol" => strto_integer(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            argument(arguments, 2) as u32,
            IntegerKind::I32,
        )?,
        "strtoll" | "_strtoi64" => strto_integer(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            argument(arguments, 2) as u32,
            IntegerKind::I64,
        )?,
        "strtoul" => strto_integer(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            argument(arguments, 2) as u32,
            IntegerKind::U32,
        )?,
        "strtoull" | "_strtoui64" => strto_integer(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            argument(arguments, 2) as u32,
            IntegerKind::U64,
        )?,
        "strcpy" => strcpy(memory, argument(arguments, 0), argument(arguments, 1))?,
        "MultiByteToWideChar" => multi_byte_to_wide_char(
            memory,
            argument(arguments, 0) as u32,
            argument(arguments, 1) as u32,
            argument(arguments, 2),
            argument(arguments, 3) as u32,
            argument(arguments, 4),
            argument(arguments, 5) as u32,
        )?,
        "WideCharToMultiByte" => wide_char_to_multi_byte(
            memory,
            argument(arguments, 0) as u32,
            argument(arguments, 1) as u32,
            argument(arguments, 2),
            argument(arguments, 3) as u32,
            argument(arguments, 4),
            argument(arguments, 5) as u32,
            argument(arguments, 6),
            argument(arguments, 7),
        )?,
        "strcspn" => strcspn(memory, argument(arguments, 0), argument(arguments, 1))?,
        "strchr" => {
            let text = argument(arguments, 0);
            let character = argument(arguments, 1) as u8;
            let (length, status) = strlen(memory, text)?;
            if status != GdkStatus::Success {
                (0, status)
            } else {
                let mut found = 0;
                for offset in 0..=length {
                    let mut byte = [0_u8; 1];
                    memory
                        .read(text + offset, &mut byte)
                        .map_err(|_| GdkError::GuestMemory(text + offset, 1))?;
                    if byte[0] == character {
                        found = text + offset;
                        break;
                    }
                }
                (found, GdkStatus::Success)
            }
        }
        "strstr" => strstr(memory, argument(arguments, 0), argument(arguments, 1))?,
        "isspace" | "isalpha" | "isdigit" | "isalnum" | "isxdigit" | "isupper" | "islower"
        | "isprint" | "ispunct" | "iscntrl" | "isgraph" => (
            ctype_flag(function, argument(arguments, 0)),
            GdkStatus::Success,
        ),
        "toupper" | "tolower" => (
            ctype_map(function, argument(arguments, 0)),
            GdkStatus::Success,
        ),
        "strrchr" => {
            let text = argument(arguments, 0);
            let character = argument(arguments, 1) as u8;
            let (length, status) = strlen(memory, text)?;
            if status != GdkStatus::Success {
                (0, status)
            } else {
                let mut found = 0;
                for offset in (0..=length).rev() {
                    let mut byte = [0_u8; 1];
                    memory
                        .read(text + offset, &mut byte)
                        .map_err(|_| GdkError::GuestMemory(text + offset, 1))?;
                    if byte[0] == character {
                        found = text + offset;
                        break;
                    }
                }
                (found, GdkStatus::Success)
            }
        }
        "strtok_s" => strtok_s(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            argument(arguments, 2),
        )?,
        "wcslen" => wide_strlen(memory, argument(arguments, 0))?,
        "wcscmp" => wide_compare(memory, argument(arguments, 0), argument(arguments, 1))?,
        "wcsrchr" => wide_character_search(
            memory,
            argument(arguments, 0),
            argument(arguments, 1) as u16,
        )?,
        "strcmp" => ansi_compare(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            None,
            false,
        )?,
        "strncmp" => ansi_compare(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            Some(argument(arguments, 2)),
            false,
        )?,
        "_stricmp" => ansi_compare(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            None,
            true,
        )?,
        "_strnicmp" => ansi_compare(
            memory,
            argument(arguments, 0),
            argument(arguments, 1),
            Some(argument(arguments, 2)),
            true,
        )?,
        "__stdio_common_vsprintf" => (
            stdio_common_vsprintf(memory, arguments)?,
            GdkStatus::Success,
        ),
        "__stdio_common_vsscanf" => stdio_common_vsscanf(memory, arguments)?,
        "__stdio_common_vswprintf_s" => (
            stdio_common_vswprintf_s(memory, arguments)?,
            GdkStatus::Success,
        ),
        "_time64" => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| GdkError::GuestMemory(argument(arguments, 0), 8))?
                .as_secs() as i64;
            let pointer = argument(arguments, 0);
            if pointer != 0 {
                memory
                    .write(pointer, &(now as u64).to_le_bytes())
                    .map_err(|_| GdkError::GuestMemory(pointer, 8))?;
            }
            (now as u64, GdkStatus::Success)
        }
        "?_Random_device@std@@YAIXZ" => {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.subsec_nanos() ^ duration.as_secs() as u32)
                .unwrap_or(0);
            let mixed =
                nanos ^ std::process::id().rotate_left(13) ^ (arguments.as_ptr() as usize as u32);
            (
                u64::from(mixed.wrapping_mul(0x9e37_79b9)),
                GdkStatus::Success,
            )
        }
        "IsProcessorFeaturePresent" => {
            // Report only the instruction-set features this interpreter implements. The x64
            // baseline and every SSE generation through 4.2 are present; AVX/AVX2 are emulated
            // by the VEX decoder. XSAVE, AVX-512, and the ARM-only queries are not offered.
            let supported = matches!(
                argument(arguments, 0),
                2 | 3 | 7 | 9 | 11 | 13 | 14 | 23 | 37 | 38 | 39 | 40 | 41
            );
            (u64::from(supported), GdkStatus::Success)
        }
        "_set_invalid_parameter_handler" => {
            // Store the guest's function pointer and return the previous one. The runtime does
            // not invoke an invalid-parameter handler yet; callers that only register one (the
            // current title does) get the documented replacement semantics without a fake call.
            let previous =
                INVALID_PARAMETER_HANDLER.swap(argument(arguments, 0), Ordering::Relaxed);
            (previous, GdkStatus::Success)
        }
        "_set_purecall_handler" => {
            // Same replacement contract for the C++ pure-virtual-call handler. Storing the
            // pointer is the whole effect until the guest actually makes a purecall.
            let previous = PURECALL_HANDLER.swap(argument(arguments, 0), Ordering::Relaxed);
            (previous, GdkStatus::Success)
        }
        "GetStartupInfoW" => {
            // A console-less GUI process has no title, window placement, character buffer or
            // standard handles. Report exactly that: a zeroed STARTUPINFOW with cb set to the
            // structure's 104-byte size, which is what the CRT validates before use.
            let pointer = argument(arguments, 0);
            if pointer == 0 {
                (0, GdkStatus::InvalidParameter)
            } else {
                let mut info = [0_u8; STARTUPINFOW_BYTES];
                info[..4].copy_from_slice(&(STARTUPINFOW_BYTES as u32).to_le_bytes());
                memory
                    .write(pointer, &info)
                    .map_err(|_| GdkError::GuestMemory(pointer, STARTUPINFOW_BYTES))?;
                (0, GdkStatus::Success)
            }
        }
        "RtlLookupFunctionEntry" => {
            // This runtime does not publish a frame table for the guest image, so every lookup
            // truthfully reports the leaf/no-entry case. Callers treat a null entry as an
            // unwindable leaf frame instead of walking bytes that are not a RUNTIME_FUNCTION.
            let image_base_pointer = argument(arguments, 1);
            if image_base_pointer != 0 {
                memory
                    .write(image_base_pointer, &0_u64.to_le_bytes())
                    .map_err(|_| GdkError::GuestMemory(image_base_pointer, 8))?;
            }
            (0, GdkStatus::Success)
        }
        "UnhandledExceptionFilter" => {
            // No debugger or registered host filter: Windows' documented default is to let the
            // process terminate, which is `EXCEPTION_EXECUTE_HANDLER`.
            (1, GdkStatus::Success)
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}

fn argument(arguments: &[u64], index: usize) -> u64 {
    arguments.get(index).copied().unwrap_or(0)
}

fn write_file_time(memory: &mut dyn Memory, pointer: u64) -> Result<(u64, GdkStatus), GdkError> {
    if pointer == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| GdkError::GuestMemory(pointer, 8))?;
    let seconds = UNIX_TO_FILETIME_SECONDS.saturating_add(now.as_secs());
    let value = seconds
        .saturating_mul(10_000_000)
        .saturating_add(u64::from(now.subsec_nanos() / 100));
    write_u64(memory, pointer, value)
}

/// Writes a null-terminated UTF-16 name into a caller buffer, returning the Windows
/// character count including the terminator, or 0 when the buffer is null or too small.
fn write_wide_name(
    memory: &mut dyn Memory,
    pointer: u64,
    capacity: u64,
    text: &str,
) -> Result<(u64, GdkStatus), GdkError> {
    if pointer == 0 || capacity == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    if u64::try_from(units.len()).unwrap_or(u64::MAX) > capacity {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for unit in units {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    memory
        .write(pointer, &bytes)
        .map_err(|_| GdkError::GuestMemory(pointer, bytes.len()))?;
    Ok((
        u64::try_from(bytes.len() / 2).unwrap_or(0),
        GdkStatus::Success,
    ))
}

fn write_system_time(memory: &mut dyn Memory, pointer: u64) -> Result<(u64, GdkStatus), GdkError> {
    if pointer == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| GdkError::GuestMemory(pointer, 16))?;
    // A deterministic civil-date conversion from days since 1970-01-01. This is time, not a
    // timezone database: GetLocalTime is deliberately not implemented.
    let days = i64::try_from(now.as_secs() / 86_400).unwrap_or(0);
    let seconds = now.as_secs() % 86_400;
    let (year, month, day) = civil_from_days(days);
    let weekday = (days + 4).rem_euclid(7);
    let bytes = [
        year as u16,
        month as u16,
        weekday as u16,
        day as u16,
        (seconds / 3600) as u16,
        ((seconds / 60) % 60) as u16,
        (seconds % 60) as u16,
        (now.subsec_millis()) as u16,
    ];
    let mut raw = [0_u8; 16];
    for (at, value) in raw.chunks_mut(2).zip(bytes) {
        at.copy_from_slice(&value.to_le_bytes());
    }
    memory
        .write(pointer, &raw)
        .map_err(|_| GdkError::GuestMemory(pointer, raw.len()))?;
    Ok((0, GdkStatus::Success))
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    // Howard Hinnant's civil-from-days algorithm, with 1970-01-01 as day zero.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn write_u64(
    memory: &mut dyn Memory,
    pointer: u64,
    value: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if pointer == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    memory
        .write(pointer, &value.to_le_bytes())
        .map_err(|_| GdkError::GuestMemory(pointer, 8))?;
    Ok((0, GdkStatus::Success))
}

fn write_u32(
    memory: &mut dyn Memory,
    pointer: u64,
    value: u32,
) -> Result<(u64, GdkStatus), GdkError> {
    if pointer == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    memory
        .write(pointer, &value.to_le_bytes())
        .map_err(|_| GdkError::GuestMemory(pointer, 4))?;
    Ok((0, GdkStatus::Success))
}

/// Implements the UCRT's `__stdio_common_vsprintf` entry point from the documented six-argument
/// form. The guest `va_list` is a pointer to the first variadic slot in the Microsoft x64 calling
/// convention; integer and pointer arguments are eight-byte slots there. Conversion follows the
/// C printf grammar and checks every guest read, so a malformed format reports a guest-memory
/// error instead of formatting host data. Legacy and internal options-0 destinations stop the
/// format engine once the buffer is full, so conversions past the truncation point neither read
/// their arguments nor store through `%n`.
fn stdio_common_vsprintf(memory: &mut dyn Memory, arguments: &[u64]) -> Result<u64, GdkError> {
    let buffer = argument(arguments, 1);
    let capacity = argument(arguments, 2) as usize;
    let format_pointer = argument(arguments, 3);
    // UCRT's first argument is `options`; the fifth is the locale, which this host formatter
    // does not use. Reading options from the locale slot turned every real call into the
    // options-0 overflow form.
    let options = argument(arguments, 0);
    let mut argument_pointer = argument(arguments, 5);
    // UCRT options used by the sprintf family. `_snprintf` passes the legacy flag,
    // `vsnprintf` passes the standard flag, and the internal options-0 form has its own
    // overflow result (-2).
    const LEGACY_VSPRINTF_NULL_TERMINATION: u64 = 0x0001;
    const STANDARD_SNPRINTF_BEHAVIOR: u64 = 0x0002;
    let legacy = options & LEGACY_VSPRINTF_NULL_TERMINATION != 0;
    let standard = options & STANDARD_SNPRINTF_BEHAVIOR != 0;
    if buffer == 0 && capacity != 0 {
        return Ok(printf_result(-1));
    }
    // A legacy `_snprintf` destination holds at most `capacity` bytes and the internal options-0
    // form holds `capacity - 1` bytes plus its terminator. Once either is full the format engine
    // stops, so later conversions must neither consume arguments nor store through `%n`.
    // Standard `vsnprintf` keeps formatting because it reports the untruncated length, and a null
    // destination has nothing to fill.
    let stop_at = if buffer == 0 || standard {
        None
    } else if legacy {
        Some(capacity)
    } else {
        Some(capacity.saturating_sub(1))
    };
    let mut truncated = false;
    let format = read_guest_string(memory, format_pointer, 4096)?;
    let mut output = String::new();
    let mut index = 0_usize;
    while index < format.len() {
        // The conversion that produces the last storable bytes still runs; once any output has
        // reached the limit, every later item is skipped without reading arguments or storing
        // through `%n`. Skipping an item that writes no destination bytes (`%n`) does not itself
        // lose output, so it does not count as truncation.
        let stopped = stop_at.is_some_and(|limit| !output.is_empty() && output.len() >= limit);
        let byte = format[index];
        index += 1;
        if byte != b'%' {
            if stopped {
                truncated = true;
            } else {
                output.push(char::from(byte));
            }
            continue;
        }
        if index < format.len() && format[index] == b'%' {
            if stopped {
                truncated = true;
            } else {
                output.push('%');
            }
            index += 1;
            continue;
        }
        let mut left = false;
        let mut plus = false;
        let mut space = false;
        let mut alternate = false;
        let mut zero = false;
        while index < format.len() {
            match format[index] {
                b'-' => left = true,
                b'+' => plus = true,
                b' ' => space = true,
                b'#' => alternate = true,
                b'0' => zero = true,
                _ => break,
            }
            index += 1;
        }
        let mut width = 0_usize;
        if index < format.len() && format[index] == b'*' {
            index += 1;
            // A stopped engine does not consume the `*` width argument either.
            if !stopped {
                let raw = read_guest_argument(memory, &mut argument_pointer)? as i32;
                if raw < 0 {
                    left = true;
                    width = (-i64::from(raw)) as usize;
                } else {
                    width = raw as usize;
                }
            }
        } else {
            while index < format.len() && format[index].is_ascii_digit() {
                width = width
                    .saturating_mul(10)
                    .saturating_add(usize::from(format[index] - b'0'));
                index += 1;
            }
        }
        // A stopped engine produces no more output, so it no longer rejects an oversized field:
        // real `_snprintf` reports the truncation instead of inspecting a spec it will not use.
        if width > MAX_PRINTF_FIELD && !stopped {
            return Err(GdkError::InvalidParameter(format!(
                "printf width {width} exceeds the {MAX_PRINTF_FIELD}-character limit"
            )));
        }
        let mut precision = None;
        if index < format.len() && format[index] == b'.' {
            index += 1;
            let mut value = 0_usize;
            let mut omitted = false;
            if index < format.len() && format[index] == b'*' {
                index += 1;
                if stopped {
                    omitted = true;
                } else {
                    let raw = read_guest_argument(memory, &mut argument_pointer)? as i32;
                    if raw >= 0 {
                        value = raw as usize;
                        precision = Some(value);
                    } else {
                        omitted = true;
                    }
                }
            } else {
                while index < format.len() && format[index].is_ascii_digit() {
                    value = value
                        .saturating_mul(10)
                        .saturating_add(usize::from(format[index] - b'0'));
                    index += 1;
                }
            }
            if !omitted && precision.is_none() {
                precision = Some(value);
            }
        }
        if let Some(value) = precision {
            if value > MAX_PRINTF_FIELD && !stopped {
                return Err(GdkError::InvalidParameter(format!(
                    "printf precision {value} exceeds the {MAX_PRINTF_FIELD}-character limit"
                )));
            }
        }
        let mut length = 0_u8;
        while index < format.len() {
            match format[index] {
                b'h' | b'l' | b'j' | b'z' | b't' | b'L' | b'I' => {
                    let current = format[index];
                    index += 1;
                    if current == b'h' {
                        if index < format.len() && format[index] == b'h' {
                            length = 1;
                            index += 1;
                        } else {
                            length = 3;
                        }
                    } else if index < format.len() && format[index] == current && current == b'l' {
                        length = 2;
                        index += 1;
                    } else if current == b'I' {
                        if index + 1 < format.len()
                            && format[index] == b'6'
                            && format[index + 1] == b'4'
                        {
                            length = 2;
                            index += 2;
                        } else if index + 1 < format.len()
                            && format[index] == b'3'
                            && format[index + 1] == b'2'
                        {
                            length = 0;
                            index += 2;
                        }
                    } else if matches!(current, b'z' | b'j' | b't') {
                        length = 2;
                    } else {
                        // Windows `long` is 32-bit on x64; `ll` above is the 64-bit form.
                        length = if current == b'l' { 4 } else { 0 };
                    }
                }
                _ => break,
            }
        }
        if index >= format.len() {
            if stopped {
                truncated = true;
            } else {
                output.push('%');
            }
            break;
        }
        let conversion = format[index];
        index += 1;
        if stopped {
            // Destination full: skip the conversion, so no further argument is read and the
            // snprintf family never stores through `%n` past the truncated point. `%n` writes no
            // destination bytes, so skipping it leaves an exact fit a success.
            if conversion != b'n' {
                truncated = true;
            }
            continue;
        }
        let mut text = String::new();
        match conversion {
            b'c' => {
                let value = read_guest_argument(memory, &mut argument_pointer)? as u8;
                text.push(char::from(value));
            }
            b's' | b'S' => {
                let pointer = read_guest_argument(memory, &mut argument_pointer)?;
                if pointer == 0 {
                    text.push_str("(null)");
                } else if length == 2 || conversion == b'S' {
                    let wide = read_guest_wide_string(memory, pointer, 1 << 20)?;
                    text.push_str(&wide);
                } else {
                    let raw = read_guest_string(memory, pointer, 1 << 20)?;
                    text.push_str(&String::from_utf8_lossy(&raw));
                }
                if let Some(limit) = precision {
                    let mut end = limit.min(text.len());
                    while end > 0 && !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text.truncate(end);
                }
            }
            b'd' | b'i' => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = match length {
                    1 => i64::from(raw as i8),
                    3 => i64::from(raw as i16),
                    2 => raw as i64,
                    _ => i64::from(raw as i32),
                };
                text = if plus && value >= 0 {
                    format!("+{value}")
                } else if space && value >= 0 {
                    format!(" {value}")
                } else {
                    value.to_string()
                };
            }
            b'u' | b'o' | b'x' | b'X' => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = match length {
                    1 => raw & 0xff,
                    3 => raw & 0xffff,
                    2 => raw,
                    _ => raw & 0xffff_ffff,
                };
                text = match conversion {
                    b'u' => value.to_string(),
                    b'o' => {
                        if alternate {
                            format!("0{value:o}")
                        } else {
                            format!("{value:o}")
                        }
                    }
                    b'x' => {
                        if alternate {
                            format!("0x{value:x}")
                        } else {
                            format!("{value:x}")
                        }
                    }
                    _ => {
                        if alternate {
                            format!("0X{value:X}")
                        } else {
                            format!("{value:X}")
                        }
                    }
                };
            }
            b'p' => {
                let value = read_guest_argument(memory, &mut argument_pointer)?;
                text = format!("0x{value:x}");
            }
            b'f' | b'F' => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = f64::from_bits(raw);
                text = format!("{value:.precision$}", precision = precision.unwrap_or(6));
                if plus && value >= 0.0 {
                    text.insert(0, '+');
                }
            }
            b'e' | b'E' => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = f64::from_bits(raw);
                text =
                    format_exponent(value, precision.unwrap_or(6), conversion == b'E', alternate);
                if plus && value >= 0.0 {
                    text.insert(0, '+');
                }
            }
            b'g' | b'G' => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = f64::from_bits(raw);
                text = format_general(value, precision.unwrap_or(6), conversion == b'G', alternate);
                if plus && value >= 0.0 {
                    text.insert(0, '+');
                }
            }
            b'n' => {
                // `%n` stores the destination bytes produced so far. A stopped engine never
                // reaches this arm, so the count is always what fits.
                let pointer = read_guest_argument(memory, &mut argument_pointer)?;
                if pointer != 0 {
                    let count = output.len() as i32;
                    memory
                        .write(pointer, &count.to_le_bytes())
                        .map_err(|_| GdkError::GuestMemory(pointer, 4))?;
                }
            }
            other => {
                output.push('%');
                output.push(char::from(other));
                continue;
            }
        }
        if conversion == b'n' {
            // `%n` stores only the count; flags, width and precision produce no destination text.
            continue;
        }
        if let Some(precision) = precision {
            if matches!(conversion, b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'p') {
                let prefix = if text.starts_with(['+', '-', ' ']) {
                    1
                } else if text.starts_with("0x") || text.starts_with("0X") {
                    2
                } else {
                    0
                };
                let digits = text.len().saturating_sub(prefix);
                if precision > digits {
                    text.insert_str(prefix, &"0".repeat(precision - digits));
                }
            }
        }
        let length = text.chars().count();
        if width > length {
            let padding = width - length;
            if left {
                output.push_str(&text);
                output.extend(std::iter::repeat_n(' ', padding));
            } else {
                let integer = matches!(conversion, b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'p');
                let fill = if zero && !(integer && precision.is_some()) {
                    '0'
                } else {
                    ' '
                };
                if fill == '0' {
                    // Zero padding goes after the sign or 0x prefix, as printf specifies.
                    let prefix = if text.starts_with(['+', '-', ' ']) {
                        1
                    } else if text.starts_with("0x") || text.starts_with("0X") {
                        2
                    } else {
                        0
                    };
                    output.push_str(&text[..prefix]);
                    output.extend(std::iter::repeat_n(fill, padding));
                    output.push_str(&text[prefix..]);
                } else {
                    output.extend(std::iter::repeat_n(fill, padding));
                    output.push_str(&text);
                }
            }
        } else {
            output.push_str(&text);
        }
        if output.len() > MAX_PRINTF_OUTPUT {
            return Err(GdkError::InvalidParameter(format!(
                "printf output exceeds the {MAX_PRINTF_OUTPUT}-byte limit"
            )));
        }
    }
    let bytes = output.as_bytes();
    let required = bytes.len();
    if buffer == 0 {
        // No destination: UCRT still returns the required length and writes nothing.
        return Ok(required as u64);
    }
    if capacity == 0 {
        // With no destination space, the return value still describes the format:
        // standard snprintf returns the required length, legacy _snprintf returns -1 for a
        // non-empty format, and the options-0 form returns -1.
        if standard {
            return Ok(required as u64);
        }
        if legacy && required == 0 && !truncated {
            return Ok(0);
        }
        return Ok(printf_result(-1));
    }
    if legacy {
        if truncated || required > capacity {
            // _snprintf fills the buffer but does not terminate a truncated result.
            let written = capacity.min(required);
            memory
                .write(buffer, &bytes[..written])
                .map_err(|_| GdkError::GuestMemory(buffer, capacity))?;
            return Ok(printf_result(-1));
        }
        memory
            .write(buffer, bytes)
            .map_err(|_| GdkError::GuestMemory(buffer, required))?;
        if required < capacity {
            let terminator = buffer.checked_add(required as u64).ok_or_else(|| {
                GdkError::InvalidParameter("printf destination address overflows".to_owned())
            })?;
            memory
                .write(terminator, &[0_u8])
                .map_err(|_| GdkError::GuestMemory(terminator, 1))?;
        }
        return Ok(required as u64);
    }
    if standard {
        let written = required.min(capacity - 1);
        memory
            .write(buffer, &bytes[..written])
            .map_err(|_| GdkError::GuestMemory(buffer, written))?;
        let terminator = buffer.checked_add(written as u64).ok_or_else(|| {
            GdkError::InvalidParameter("printf destination address overflows".to_owned())
        })?;
        memory
            .write(terminator, &[0_u8])
            .map_err(|_| GdkError::GuestMemory(terminator, 1))?;
        return Ok(required as u64);
    }
    // Options 0 is the internal form: a full buffer terminates in place and reports -2.
    if truncated || required >= capacity {
        let written = (capacity - 1).min(required);
        memory
            .write(buffer, &bytes[..written])
            .map_err(|_| GdkError::GuestMemory(buffer, written))?;
        let terminator = buffer.checked_add(written as u64).ok_or_else(|| {
            GdkError::InvalidParameter("printf destination address overflows".to_owned())
        })?;
        memory
            .write(terminator, &[0_u8])
            .map_err(|_| GdkError::GuestMemory(terminator, 1))?;
        return Ok(printf_result(-2));
    }
    memory
        .write(buffer, bytes)
        .map_err(|_| GdkError::GuestMemory(buffer, required))?;
    let terminator = buffer.checked_add(required as u64).ok_or_else(|| {
        GdkError::InvalidParameter("printf destination address overflows".to_owned())
    })?;
    memory
        .write(terminator, &[0_u8])
        .map_err(|_| GdkError::GuestMemory(terminator, 1))?;
    Ok(required as u64)
}

/// Implements the UCRT's `__stdio_common_vsscanf` entry point for the conversions the title
/// actually uses. The guest `va_list` is the first variadic slot, matching the x64 calling
/// convention. Input and format are bounded guest strings; `%s` writes a NUL terminator and
/// every destination is written only after its source field matched. Unsupported scansets stop
/// at the first unconverted field instead of inventing an assignment.
fn stdio_common_vsscanf(
    memory: &mut dyn Memory,
    arguments: &[u64],
) -> Result<(u64, GdkStatus), GdkError> {
    let source_pointer = argument(arguments, 1);
    let format_pointer = argument(arguments, 3);
    let mut argument_pointer = argument(arguments, 5);
    if source_pointer == 0 || format_pointer == 0 {
        return Ok((u64::from(u32::MAX), GdkStatus::InvalidParameter));
    }
    let source = read_guest_string(memory, source_pointer, 1_048_576)?;
    let format = read_guest_string(memory, format_pointer, 4096)?;
    let mut position = 0_usize;
    let mut assigned = 0_u64;
    let mut consumed = false;
    let mut index = 0_usize;
    while index < format.len() {
        let byte = format[index];
        index += 1;
        if byte.is_ascii_whitespace() {
            while position < source.len() && source[position].is_ascii_whitespace() {
                position += 1;
                consumed = true;
            }
            continue;
        }
        if byte != b'%' {
            if source.get(position) != Some(&byte) {
                return Ok((scan_result(assigned, consumed), GdkStatus::Success));
            }
            position += 1;
            consumed = true;
            continue;
        }
        if index < format.len() && format[index] == b'%' {
            if source.get(position) != Some(&b'%') {
                return Ok((scan_result(assigned, consumed), GdkStatus::Success));
            }
            position += 1;
            consumed = true;
            index += 1;
            continue;
        }
        let mut suppress = false;
        if index < format.len() && format[index] == b'*' {
            suppress = true;
            index += 1;
        }
        let mut width = None;
        let mut digits = 0_usize;
        while index < format.len() && format[index].is_ascii_digit() {
            digits = digits
                .saturating_mul(10)
                .saturating_add(usize::from(format[index] - b'0'));
            index += 1;
        }
        if digits != 0 {
            width = Some(digits);
        }
        let mut long_long = false;
        let mut long_sized = false;
        let mut short_size = None;
        while index < format.len() {
            match format[index] {
                b'h' => {
                    index += 1;
                    short_size = Some(2);
                    if index < format.len() && format[index] == b'h' {
                        short_size = Some(1);
                        index += 1;
                    }
                }
                b'l' => {
                    index += 1;
                    long_sized = true;
                    if index < format.len() && format[index] == b'l' {
                        long_long = true;
                        index += 1;
                    }
                }
                b'z' | b'j' | b't' => {
                    long_long = true;
                    index += 1;
                }
                b'I' if format.get(index + 1) == Some(&b'6')
                    && format.get(index + 2) == Some(&b'4') =>
                {
                    long_long = true;
                    index += 3;
                }
                _ => break,
            }
        }
        let Some(conversion) = format.get(index).copied() else {
            return Ok((scan_result(assigned, consumed), GdkStatus::Success));
        };
        index += 1;
        if conversion == b'n' {
            if !suppress {
                let destination = read_guest_argument(memory, &mut argument_pointer)?;
                memory
                    .write(destination, &(assigned as u32).to_le_bytes())
                    .map_err(|_| GdkError::GuestMemory(destination, 4))?;
            }
            continue;
        }
        if conversion == b'c' {
            if long_sized {
                // `%lc` stores a wide character; this narrow scanner would write the wrong
                // width, so stop at the field rather than corrupt the destination.
                return Ok((scan_result(assigned, consumed), GdkStatus::Success));
            }
            let wanted = width.unwrap_or(1);
            let Some(end) = position.checked_add(wanted) else {
                return Ok((scan_result(assigned, consumed), GdkStatus::Success));
            };
            if end > source.len() {
                return Ok((scan_result(assigned, consumed), GdkStatus::Success));
            }
            if !suppress {
                let destination = read_guest_argument(memory, &mut argument_pointer)?;
                memory
                    .write(destination, &source[position..position + wanted])
                    .map_err(|_| GdkError::GuestMemory(destination, wanted))?;
                assigned += 1;
            }
            position = end;
            consumed = true;
            continue;
        }
        if conversion == b's' {
            if long_sized {
                // `%ls` wants UTF-16 output; do not write narrow bytes into a wide buffer.
                return Ok((scan_result(assigned, consumed), GdkStatus::Success));
            }
            while position < source.len() && source[position].is_ascii_whitespace() {
                position += 1;
                consumed = true;
            }
            let start = position;
            let limit = width.unwrap_or(usize::MAX);
            while position < source.len()
                && !source[position].is_ascii_whitespace()
                && position - start < limit
            {
                position += 1;
            }
            if position == start {
                return Ok((scan_result(assigned, consumed), GdkStatus::Success));
            }
            if !suppress {
                let destination = read_guest_argument(memory, &mut argument_pointer)?;
                let mut bytes = source[start..position].to_vec();
                bytes.push(0);
                memory
                    .write(destination, &bytes)
                    .map_err(|_| GdkError::GuestMemory(destination, bytes.len()))?;
                assigned += 1;
            }
            consumed = true;
            continue;
        }
        let numeric = matches!(conversion, b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'p');
        if numeric || matches!(conversion, b'f' | b'e' | b'g' | b'E' | b'G') {
            while position < source.len() && source[position].is_ascii_whitespace() {
                position += 1;
                consumed = true;
            }
            let start = position;
            let limit = width.unwrap_or(usize::MAX);
            while position < source.len()
                && !source[position].is_ascii_whitespace()
                && position - start < limit
            {
                position += 1;
            }
            if position == start {
                return Ok((scan_result(assigned, consumed), GdkStatus::Success));
            }
            if numeric {
                // Stop at the last character the conversion can consume. C scanf parses the
                // valid numeric prefix of `42x` as 42 and leaves `x` unconsumed; consuming the
                // whole whitespace-delimited token would reject a valid field.
                let mut cursor = start;
                let negative = source.get(cursor) == Some(&b'-');
                if matches!(source.get(cursor), Some(b'+') | Some(b'-')) {
                    cursor += 1;
                }
                let mut radix = match conversion {
                    b'o' => 8,
                    b'x' | b'X' | b'p' => 16,
                    _ => 10,
                };
                let digits_start = if matches!(conversion, b'x' | b'X' | b'p' | b'i')
                    && cursor + 1 < position
                    && source[cursor] == b'0'
                    && matches!(source[cursor + 1], b'x' | b'X')
                {
                    cursor += 2;
                    radix = 16;
                    cursor
                } else {
                    if conversion == b'i' && source.get(cursor) == Some(&b'0') {
                        radix = 8;
                    }
                    cursor
                };
                while cursor < position {
                    let valid = char::from(source[cursor]).is_digit(radix);
                    if !valid {
                        break;
                    }
                    cursor += 1;
                }
                if cursor == digits_start {
                    return Ok((scan_result(assigned, consumed), GdkStatus::Success));
                }
                let mut value = 0_u64;
                for digit in &source[digits_start..cursor] {
                    let digit = char::from(*digit).to_digit(radix).unwrap_or(0);
                    value = value
                        .wrapping_mul(u64::from(radix))
                        .wrapping_add(u64::from(digit));
                }
                if negative {
                    value = 0_u64.wrapping_sub(value);
                }
                position = cursor;
                if !suppress {
                    let destination = read_guest_argument(memory, &mut argument_pointer)?;
                    let size = if conversion == b'p' || long_long {
                        8
                    } else {
                        short_size.unwrap_or(4)
                    };
                    memory
                        .write(destination, &value.to_le_bytes()[..size])
                        .map_err(|_| GdkError::GuestMemory(destination, size))?;
                    assigned += 1;
                }
            } else if !suppress {
                let text = std::str::from_utf8(&source[start..position]).unwrap_or("");
                let Ok(value) = text.parse::<f64>() else {
                    return Ok((scan_result(assigned, consumed), GdkStatus::Success));
                };
                let destination = read_guest_argument(memory, &mut argument_pointer)?;
                if long_sized || long_long {
                    memory
                        .write(destination, &value.to_le_bytes())
                        .map_err(|_| GdkError::GuestMemory(destination, 8))?;
                } else {
                    memory
                        .write(destination, &(value as f32).to_le_bytes())
                        .map_err(|_| GdkError::GuestMemory(destination, 4))?;
                }
                assigned += 1;
            }
            consumed = true;
            continue;
        }
        // A scanset or an unknown conversion is not implemented; stop rather than consume an
        // argument whose destination shape this layer cannot validate.
        return Ok((scan_result(assigned, consumed), GdkStatus::Success));
    }
    Ok((scan_result(assigned, consumed), GdkStatus::Success))
}

fn scan_result(assigned: u64, consumed: bool) -> u64 {
    if assigned == 0 && !consumed {
        u64::from(u32::MAX)
    } else {
        assigned
    }
}

/// Implements UCRT's `__stdio_common_vswprintf_s`, the secure wide formatter. The buffer count is
/// in UTF-16 code units, so capacity, width, precision, and the return value all count code units
/// rather than characters. Wide strings are copied unit-for-unit and precision counts UTF-16 code
/// units (matching UCRT's `wcsnlen` path, so a boundary may split a surrogate pair); narrow
/// `%hs`/`%S` map C-locale bytes to UTF-16 units. Integer precision/alternate forms, floating-point
/// flags, `%a`/`%A`, C99 infinity/NaN spellings, and `%a`'s standard/legacy rounding option follow
/// UCRT. The C locale is assumed; non-default locale objects and option-controlled legacy wide
/// specifiers are not modeled. The secure CRT disables `%n` by default and rejects invalid format
/// characters. Unlike `_vsnwprintf_s`, a secure destination is never truncated: the call reports -1
/// and leaves an empty string instead.
fn stdio_common_vswprintf_s(memory: &mut dyn Memory, arguments: &[u64]) -> Result<u64, GdkError> {
    let options = argument(arguments, 0);
    // Option bit 5 selects C99 round-to-nearest-even; UCRT's legacy default rounds a
    // discarded half away from zero. Only the C locale is modeled (locale argument 4 is unused).
    let standard_rounding = options & (1 << 5) != 0;
    let buffer = argument(arguments, 1);
    let capacity = argument(arguments, 2) as usize;
    let format_pointer = argument(arguments, 3);
    let mut argument_pointer = argument(arguments, 5);
    if buffer == 0 || capacity == 0 || format_pointer == 0 {
        return Ok(printf_result(-1));
    }
    let format = read_guest_wide_units(memory, format_pointer, MAX_PRINTF_FIELD)?;
    let mut output: Vec<u16> = Vec::new();
    let mut index = 0_usize;
    while index < format.len() {
        if output.len() > MAX_PRINTF_OUTPUT {
            return Err(GdkError::InvalidParameter(format!(
                "printf output exceeds the {MAX_PRINTF_OUTPUT}-unit limit"
            )));
        }
        let unit = format[index];
        index += 1;
        if unit != u16::from(b'%') {
            output.push(unit);
            continue;
        }
        if index < format.len() && format[index] == u16::from(b'%') {
            output.push(u16::from(b'%'));
            index += 1;
            continue;
        }
        let mut left = false;
        let mut plus = false;
        let mut space = false;
        let mut alternate = false;
        let mut zero = false;
        while index < format.len() {
            match format[index] {
                0x2d => left = true,
                0x2b => plus = true,
                0x20 => space = true,
                0x23 => alternate = true,
                0x30 => zero = true,
                _ => break,
            }
            index += 1;
        }
        let mut width = 0_usize;
        if index < format.len() && format[index] == u16::from(b'*') {
            index += 1;
            let raw = read_guest_argument(memory, &mut argument_pointer)? as i32;
            if raw < 0 {
                left = true;
                width = (-i64::from(raw)) as usize;
            } else {
                width = raw as usize;
            }
        } else {
            while index < format.len() && (0x30..=0x39).contains(&format[index]) {
                width = width
                    .saturating_mul(10)
                    .saturating_add(usize::from(format[index] - 0x30));
                index += 1;
            }
        }
        if width > MAX_PRINTF_FIELD {
            return Err(GdkError::InvalidParameter(format!(
                "printf width {width} exceeds the {MAX_PRINTF_FIELD}-unit limit"
            )));
        }
        let mut precision = None;
        if index < format.len() && format[index] == u16::from(b'.') {
            index += 1;
            let mut value = 0_usize;
            let mut omitted = false;
            if index < format.len() && format[index] == u16::from(b'*') {
                index += 1;
                let raw = read_guest_argument(memory, &mut argument_pointer)? as i32;
                if raw >= 0 {
                    value = raw as usize;
                    precision = Some(value);
                } else {
                    omitted = true;
                }
            } else {
                while index < format.len() && (0x30..=0x39).contains(&format[index]) {
                    value = value
                        .saturating_mul(10)
                        .saturating_add(usize::from(format[index] - 0x30));
                    index += 1;
                }
            }
            if !omitted && precision.is_none() {
                precision = Some(value);
            }
        }
        if let Some(value) = precision {
            if value > MAX_PRINTF_FIELD {
                return Err(GdkError::InvalidParameter(format!(
                    "printf precision {value} exceeds the {MAX_PRINTF_FIELD}-unit limit"
                )));
            }
        }
        let mut length = 0_u8;
        while index < format.len() {
            let current = format[index];
            match current {
                0x68 | 0x6c | 0x6a | 0x7a | 0x74 | 0x4c | 0x49 => {
                    index += 1;
                    if current == u16::from(b'h') {
                        if index < format.len() && format[index] == u16::from(b'h') {
                            length = 1;
                            index += 1;
                        } else {
                            length = 3;
                        }
                    } else if index < format.len()
                        && format[index] == current
                        && current == u16::from(b'l')
                    {
                        length = 2;
                        index += 1;
                    } else if current == u16::from(b'I') {
                        if index + 1 < format.len()
                            && format[index] == u16::from(b'6')
                            && format[index + 1] == u16::from(b'4')
                        {
                            length = 2;
                            index += 2;
                        } else if index + 1 < format.len()
                            && format[index] == u16::from(b'3')
                            && format[index + 1] == u16::from(b'2')
                        {
                            length = 0;
                            index += 2;
                        }
                    } else if matches!(current, 0x7a | 0x6a | 0x74) {
                        length = 2;
                    } else {
                        length = if current == u16::from(b'l') { 4 } else { 0 };
                    }
                }
                _ => break,
            }
        }
        if index >= format.len() {
            return secure_wide_failure(memory, buffer);
        }
        let conversion = format[index];
        index += 1;
        let mut text: Vec<u16> = Vec::new();
        match conversion {
            0x63 | 0x43 => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let wide = conversion == u16::from(b'c') && length != 1 && length != 3;
                text.push(if wide {
                    raw as u16
                } else {
                    u16::from(raw as u8)
                });
            }
            0x73 | 0x53 => {
                let pointer = read_guest_argument(memory, &mut argument_pointer)?;
                let wide = conversion == u16::from(b's') && length != 1 && length != 3;
                let mut units = if pointer == 0 {
                    "(null)".encode_utf16().collect()
                } else if wide {
                    read_guest_wide_units(memory, pointer, 1 << 20)?
                } else {
                    // The C locale maps each narrow byte to the corresponding UTF-16 code unit;
                    // decoding arbitrary bytes as UTF-8 would change the value of `%hs`/`%S`.
                    let raw = read_guest_string(memory, pointer, 1 << 20)?;
                    raw.iter().map(|byte| u16::from(*byte)).collect()
                };
                if let Some(limit) = precision {
                    truncate_wide_string(&mut units, limit);
                }
                text = units;
            }
            0x64 | 0x69 => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = match length {
                    1 => i64::from(raw as i8),
                    3 => i64::from(raw as i16),
                    2 => raw as i64,
                    _ => i64::from(raw as i32),
                };
                let digits = if precision == Some(0) && value == 0 {
                    String::new()
                } else {
                    value.unsigned_abs().to_string()
                };
                let sign = if value < 0 {
                    "-"
                } else if plus {
                    "+"
                } else if space {
                    " "
                } else {
                    ""
                };
                text = format!("{sign}{digits}").encode_utf16().collect();
            }
            0x75 | 0x6f | 0x78 | 0x58 => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = match length {
                    1 => raw & 0xff,
                    3 => raw & 0xffff,
                    2 => raw,
                    _ => raw & 0xffff_ffff,
                };
                let rendered = match conversion {
                    0x75 => {
                        if precision == Some(0) && value == 0 {
                            String::new()
                        } else {
                            value.to_string()
                        }
                    }
                    0x6f => {
                        if value == 0 {
                            // The alternate form needs one leading zero; `0` already is that
                            // digit, so it must not become `00`. With precision zero and no
                            // alternate form, the conversion produces no digits at all.
                            if alternate {
                                "0".to_owned()
                            } else if precision == Some(0) {
                                String::new()
                            } else {
                                "0".to_owned()
                            }
                        } else {
                            let digits = format!("{value:o}");
                            if alternate && !digits.starts_with('0') {
                                format!("0{digits}")
                            } else {
                                digits
                            }
                        }
                    }
                    0x78 => {
                        if value == 0 {
                            if precision == Some(0) {
                                String::new()
                            } else {
                                "0".to_owned()
                            }
                        } else if alternate {
                            format!("0x{value:x}")
                        } else {
                            format!("{value:x}")
                        }
                    }
                    _ => {
                        if value == 0 {
                            if precision == Some(0) {
                                String::new()
                            } else {
                                "0".to_owned()
                            }
                        } else if alternate {
                            format!("0X{value:X}")
                        } else {
                            format!("{value:X}")
                        }
                    }
                };
                text = rendered.encode_utf16().collect();
            }
            0x70 => {
                // UCRT treats `%p` as a pointer-width hexadecimal integer: sixteen
                // lowercase hexits on x64, zero-padded, with no `0x` prefix. The
                // conversion forces that precision, so a format precision and the
                // `0` flag do not change the digits; only width and left alignment do.
                let value = read_guest_argument(memory, &mut argument_pointer)?;
                text = format!("{value:016x}").encode_utf16().collect();
            }
            0x66 | 0x46 => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = f64::from_bits(raw);
                if let Some(rendered) = format_nonfinite(value, conversion == 0x46, plus, space) {
                    text = rendered.encode_utf16().collect();
                } else {
                    let digits = precision.unwrap_or(6);
                    let mut rendered = format!("{value:.digits$}");
                    if alternate && digits == 0 {
                        rendered.push('.');
                    }
                    text = rendered.encode_utf16().collect();
                    append_float_sign(&mut text, value, plus, space);
                }
            }
            0x65 | 0x45 => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = f64::from_bits(raw);
                if let Some(rendered) = format_nonfinite(value, conversion == 0x45, plus, space) {
                    text = rendered.encode_utf16().collect();
                } else {
                    let rendered = format_exponent(
                        value,
                        precision.unwrap_or(6),
                        conversion == 0x45,
                        alternate,
                    );
                    text = rendered.encode_utf16().collect();
                    append_float_sign(&mut text, value, plus, space);
                }
            }
            0x67 | 0x47 => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = f64::from_bits(raw);
                if let Some(rendered) = format_nonfinite(value, conversion == 0x47, plus, space) {
                    text = rendered.encode_utf16().collect();
                } else {
                    let rendered = format_general(
                        value,
                        precision.unwrap_or(6),
                        conversion == 0x47,
                        alternate,
                    );
                    text = rendered.encode_utf16().collect();
                    append_float_sign(&mut text, value, plus, space);
                }
            }
            0x61 | 0x41 => {
                let raw = read_guest_argument(memory, &mut argument_pointer)?;
                let value = f64::from_bits(raw);
                if let Some(rendered) = format_nonfinite(value, conversion == 0x41, plus, space) {
                    text = rendered.encode_utf16().collect();
                } else {
                    let rendered = format_hex_float(
                        value,
                        precision.unwrap_or(13),
                        conversion == 0x41,
                        alternate,
                        standard_rounding,
                    );
                    text = rendered.encode_utf16().collect();
                    append_float_sign(&mut text, value, plus, space);
                }
            }
            0x6e => {
                // The secure CRT disables `%n` by default; this runtime does not model
                // `_set_printf_count_output`, so a secure formatter must refuse it.
                return secure_wide_failure(memory, buffer);
            }
            _ => {
                // Unknown conversions and trailing `%` are invalid formatting characters in
                // the secure formatter, not literal text to echo.
                return secure_wide_failure(memory, buffer);
            }
        }
        if let Some(digits) = precision {
            if matches!(conversion, 0x64 | 0x69 | 0x75 | 0x6f | 0x78 | 0x58) {
                let prefix = if matches!(text.first(), Some(unit) if *unit == u16::from(b'+') || *unit == u16::from(b'-') || *unit == u16::from(b' '))
                {
                    1
                } else if text.starts_with(&[u16::from(b'0'), u16::from(b'x')])
                    || text.starts_with(&[u16::from(b'0'), u16::from(b'X')])
                {
                    2
                } else {
                    0
                };
                let existing = text.len().saturating_sub(prefix);
                if digits > existing {
                    text.splice(
                        prefix..prefix,
                        std::iter::repeat_n(u16::from(b'0'), digits - existing),
                    );
                }
            }
        }
        let length = text.len();
        if width > length {
            let padding = width - length;
            if left {
                output.extend(text);
                output.extend(std::iter::repeat_n(u16::from(b' '), padding));
            } else {
                let integer = matches!(conversion, 0x64 | 0x69 | 0x75 | 0x6f | 0x78 | 0x58);
                let pointer = conversion == 0x70;
                let numeric = integer
                    || pointer
                    || matches!(
                        conversion,
                        0x66 | 0x46 | 0x65 | 0x45 | 0x67 | 0x47 | 0x61 | 0x41
                    );
                // For integer conversions a specified precision disables zero padding; for
                // floating-point conversions the zero flag still applies. UCRT forces `%p`
                // to pointer-width precision, which disables the zero flag, and strings and
                // characters ignore the zero flag and are space-padded.
                let fill = if zero && numeric && !pointer && !(integer && precision.is_some()) {
                    u16::from(b'0')
                } else {
                    u16::from(b' ')
                };
                if fill == u16::from(b'0') {
                    let prefix = if matches!(text.first(), Some(unit) if *unit == u16::from(b'+') || *unit == u16::from(b'-') || *unit == u16::from(b' '))
                    {
                        1
                    } else if text.starts_with(&[u16::from(b'0'), u16::from(b'x')])
                        || text.starts_with(&[u16::from(b'0'), u16::from(b'X')])
                    {
                        2
                    } else {
                        0
                    };
                    output.extend_from_slice(&text[..prefix]);
                    output.extend(std::iter::repeat_n(fill, padding));
                    output.extend_from_slice(&text[prefix..]);
                } else {
                    output.extend(std::iter::repeat_n(fill, padding));
                    output.extend(text);
                }
            }
        } else {
            output.extend(text);
        }
    }
    if output.len().saturating_add(1) > capacity {
        return secure_wide_failure(memory, buffer);
    }
    let mut bytes = Vec::with_capacity((output.len() + 1) * 2);
    for unit in &output {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    memory
        .write(buffer, &bytes)
        .map_err(|_| GdkError::GuestMemory(buffer, bytes.len()))?;
    Ok(output.len() as u64)
}

fn format_exponent(value: f64, precision: usize, upper: bool, alternate: bool) -> String {
    let mut rendered = format!("{value:.precision$e}");
    let Some((mantissa, exponent)) = rendered.split_once('e') else {
        return rendered;
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let mut mantissa = mantissa.to_owned();
    if alternate && precision == 0 {
        mantissa.push('.');
    }
    rendered = format!(
        "{mantissa}{}{}{:02}",
        if upper { 'E' } else { 'e' },
        if exponent < 0 { '-' } else { '+' },
        exponent.unsigned_abs()
    );
    rendered
}

fn format_general(value: f64, precision: usize, upper: bool, alternate: bool) -> String {
    let digits = precision.max(1);
    let exponent = if value == 0.0 || !value.is_finite() {
        0
    } else {
        value.abs().log10().floor() as i32
    };
    let mut rendered = if exponent < -4 || exponent >= digits as i32 {
        format_exponent(value, digits - 1, upper, alternate)
    } else {
        let decimals = (digits as i32 - 1 - exponent).max(0) as usize;
        format!("{value:.decimals$}")
    };
    if !alternate {
        let marker = rendered.find(['e', 'E']).unwrap_or(rendered.len());
        let (mantissa, suffix) = rendered.split_at(marker);
        let trimmed = if mantissa.contains('.') {
            mantissa.trim_end_matches('0').trim_end_matches('.')
        } else {
            mantissa
        };
        rendered = format!("{trimmed}{suffix}");
    }
    rendered
}

/// Precision for a wide string is a maximum number of UTF-16 code units, matching UCRT's
/// `wcsnlen` path. A precision boundary may therefore fall between the two units of a surrogate
/// pair; that is the UCRT behavior, even though the truncated value is not valid UTF-16.
fn truncate_wide_string(units: &mut Vec<u16>, limit: usize) {
    units.truncate(limit.min(units.len()));
}

/// Formats the C99 infinity/NaN spellings used by the UCRT. A non-finite value ignores precision,
/// alternate form, and zero padding; sign flags still apply to both infinities and NaNs.
fn format_nonfinite(value: f64, upper: bool, plus: bool, space: bool) -> Option<String> {
    if !value.is_nan() && !value.is_infinite() {
        return None;
    }
    let sign = if value.is_sign_negative() {
        "-"
    } else if plus {
        "+"
    } else if space {
        " "
    } else {
        ""
    };
    let name = if value.is_nan() {
        let fraction = value.to_bits() & ((1_u64 << 52) - 1);
        let signaling = fraction != 0 && fraction & (1_u64 << 51) == 0;
        match (signaling, upper) {
            (true, true) => "NAN(SNAN)",
            (true, false) => "nan(snan)",
            (false, true) => "NAN",
            (false, false) => "nan",
        }
    } else if upper {
        "INF"
    } else {
        "inf"
    };
    Some(format!("{sign}{name}"))
}

fn append_float_sign(text: &mut Vec<u16>, value: f64, plus: bool, space: bool) {
    if value.is_sign_positive() {
        if plus {
            text.insert(0, u16::from(b'+'));
        } else if space {
            text.insert(0, u16::from(b' '));
        }
    }
}

/// `%a`/`%A`: one leading hexadecimal digit, `precision` hexadecimal digits after the point, and
/// a binary exponent. This follows UCRT's bit-level representation: normal values lead with `1` and
/// subnormals with `0` at the fixed `-1022` exponent, without renormalizing a rounded leading digit.
/// The default precision is 13 because an f64 has 52 fraction bits; values below that precision
/// round to nearest/even, and zero is represented as `0x0p+0`.
fn format_hex_float(
    value: f64,
    precision: usize,
    upper: bool,
    alternate: bool,
    standard_rounding: bool,
) -> String {
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let abs = value.abs();
    let bits = abs.to_bits();
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1_u64 << 52) - 1);
    let (mut leading, exponent) = if abs == 0.0 {
        (0_u32, 0_i32)
    } else if exponent_bits == 0 {
        (0, -1022)
    } else {
        (1, exponent_bits - 1023)
    };
    let nibbles: Vec<u8> = (0..13)
        .map(|index| ((fraction >> (48 - index * 4)) & 0xf) as u8)
        .collect();
    let mut rendered_nibbles;
    if precision < 13 {
        let mut kept = nibbles[..precision].to_vec();
        let discarded_bits = 4 * (13 - precision);
        let discarded = fraction & ((1_u64 << discarded_bits) - 1);
        let halfway = 1_u64 << (discarded_bits - 1);
        let retained_digit = kept.last().copied().unwrap_or(leading as u8);
        let round_up = if standard_rounding {
            discarded > halfway || (discarded == halfway && retained_digit % 2 == 1)
        } else {
            discarded >= halfway
        };
        if round_up {
            let mut carry = 1_u8;
            for nibble in kept.iter_mut().rev() {
                let sum = *nibble + carry;
                if sum >= 16 {
                    *nibble = 0;
                    carry = 1;
                } else {
                    *nibble = sum;
                    carry = 0;
                    break;
                }
            }
            if carry != 0 {
                leading += 1;
            }
        }
        rendered_nibbles = kept;
    } else {
        rendered_nibbles = nibbles;
        rendered_nibbles.resize(precision, 0);
    }
    let mut rendered = format!("{sign}0x{leading:x}");
    if precision > 0 || alternate {
        rendered.push('.');
        for nibble in &rendered_nibbles {
            rendered.push(char::from_digit(u32::from(*nibble), 16).unwrap_or('0'));
        }
    }
    rendered.push(if upper { 'P' } else { 'p' });
    rendered.push(if exponent < 0 { '-' } else { '+' });
    rendered.push_str(&exponent.unsigned_abs().to_string());
    if upper {
        rendered = rendered.to_ascii_uppercase();
    }
    rendered
}

fn secure_wide_failure(memory: &mut dyn Memory, buffer: u64) -> Result<u64, GdkError> {
    memory
        .write(buffer, &0_u16.to_le_bytes())
        .map_err(|_| GdkError::GuestMemory(buffer, 2))?;
    Ok(printf_result(-1))
}

fn printf_result(value: i32) -> u64 {
    u64::from(value as u32)
}

fn read_guest_argument(memory: &dyn Memory, pointer: &mut u64) -> Result<u64, GdkError> {
    let mut bytes = [0_u8; 8];
    memory
        .read(*pointer, &mut bytes)
        .map_err(|_| GdkError::GuestMemory(*pointer, 8))?;
    *pointer = pointer.wrapping_add(8);
    Ok(u64::from_le_bytes(bytes))
}

fn read_guest_string(memory: &dyn Memory, pointer: u64, limit: usize) -> Result<Vec<u8>, GdkError> {
    let mut output = Vec::new();
    let mut offset = 0_u64;
    while output.len() < limit {
        let mut byte = [0_u8; 1];
        memory
            .read(pointer.wrapping_add(offset), &mut byte)
            .map_err(|_| GdkError::GuestMemory(pointer.wrapping_add(offset), 1))?;
        if byte[0] == 0 {
            return Ok(output);
        }
        output.push(byte[0]);
        offset += 1;
    }
    Err(GdkError::GuestMemory(pointer, limit))
}

const CP_ACP: u32 = 0;
const CP_UTF8: u32 = 65001;
const CP_ASCII: u32 = 20127;
const CP_LATIN1: u32 = 28591;
const MB_ERR_INVALID_CHARS: u32 = 0x0000_0008;
const WC_ERR_INVALID_CHARS: u32 = 0x0000_0080;
const WC_NO_BEST_FIT_CHARS: u32 = 0x0000_0400;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_NO_UNICODE_TRANSLATION: u32 = 1113;
const MAX_CONVERSION_BYTES: usize = 16 * 1024 * 1024;

fn supported_code_page(code_page: u32) -> bool {
    matches!(code_page, CP_ACP | CP_UTF8 | CP_ASCII | CP_LATIN1)
}

fn narrow_to_utf16(code_page: u32, strict: bool, bytes: &[u8]) -> Result<Vec<u16>, bool> {
    let text = match code_page {
        CP_ACP | CP_UTF8 => match std::str::from_utf8(bytes) {
            Ok(text) => text.to_owned(),
            Err(_) if strict => return Err(true),
            Err(_) => String::from_utf8_lossy(bytes).into_owned(),
        },
        CP_ASCII => {
            if bytes.iter().any(|byte| *byte >= 0x80) && strict {
                return Err(true);
            }
            bytes.iter().map(|byte| char::from(*byte)).collect()
        }
        CP_LATIN1 => bytes.iter().map(|byte| char::from(*byte)).collect(),
        _ => return Err(false),
    };
    Ok(text.encode_utf16().collect())
}

fn utf16_to_narrow(code_page: u32, strict: bool, units: &[u16]) -> Result<(Vec<u8>, bool), bool> {
    let mut replaced = false;
    let text = match String::from_utf16(units) {
        Ok(text) => text,
        Err(_) if strict => return Err(true),
        Err(_) => {
            replaced = true;
            String::from_utf16_lossy(units)
        }
    };
    match code_page {
        CP_ACP | CP_UTF8 => Ok((text.into_bytes(), replaced)),
        CP_ASCII => {
            let mut bytes = Vec::with_capacity(text.chars().count());
            for character in text.chars() {
                if character as u32 <= 0x7f {
                    bytes.push(character as u8);
                } else if strict {
                    return Err(true);
                } else {
                    bytes.push(b'?');
                    replaced = true;
                }
            }
            Ok((bytes, replaced))
        }
        CP_LATIN1 => {
            let mut bytes = Vec::with_capacity(text.chars().count());
            for character in text.chars() {
                if character as u32 <= 0xff {
                    bytes.push(character as u8);
                } else if strict {
                    return Err(true);
                } else {
                    bytes.push(b'?');
                    replaced = true;
                }
            }
            Ok((bytes, replaced))
        }
        _ => Err(false),
    }
}

fn read_narrow_input(memory: &dyn Memory, pointer: u64, count: i32) -> Result<Vec<u8>, GdkError> {
    if pointer == 0 {
        return Err(GdkError::GuestMemory(pointer, 1));
    }
    if count == -1 {
        let mut bytes = Vec::new();
        for offset in 0..MAX_CONVERSION_BYTES {
            let address = pointer.wrapping_add(offset as u64);
            let mut byte = [0_u8; 1];
            memory
                .read(address, &mut byte)
                .map_err(|_| GdkError::GuestMemory(address, 1))?;
            bytes.push(byte[0]);
            if byte[0] == 0 {
                return Ok(bytes);
            }
        }
        return Err(GdkError::InvalidParameter(
            "narrow conversion input exceeds the 16 MiB limit".to_owned(),
        ));
    }
    if count <= 0 {
        return Ok(Vec::new());
    }
    let length = usize::try_from(count).unwrap_or(0);
    if length > MAX_CONVERSION_BYTES {
        return Err(GdkError::InvalidParameter(
            "narrow conversion input exceeds the 16 MiB limit".to_owned(),
        ));
    }
    let mut bytes = vec![0_u8; length];
    memory
        .read(pointer, &mut bytes)
        .map_err(|_| GdkError::GuestMemory(pointer, length))?;
    Ok(bytes)
}

/// `MultiByteToWideChar` with the documented six-argument Win32 signature. The host supports
/// UTF-8, the host narrow (CP_ACP) encoding, US-ASCII and ISO-8859-1; an unsupported code page is
/// a real ERROR_INVALID_PARAMETER rather than an invented conversion.
fn multi_byte_to_wide_char(
    memory: &mut dyn Memory,
    code_page: u32,
    flags: u32,
    source: u64,
    source_length: u32,
    destination: u64,
    destination_length: u32,
) -> Result<(u64, GdkStatus), GdkError> {
    if !supported_code_page(code_page) || flags & !(MB_ERR_INVALID_CHARS | 1) != 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return Ok((0, GdkStatus::Success));
    }
    let source_length = source_length as i32;
    let destination_length = destination_length as i32;
    if source_length < -1 || destination_length < 0 || source == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return Ok((0, GdkStatus::Success));
    }
    if destination == 0 && destination_length != 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return Ok((0, GdkStatus::Success));
    }
    let bytes = read_narrow_input(memory, source, source_length)?;
    let units = match narrow_to_utf16(code_page, flags & MB_ERR_INVALID_CHARS != 0, &bytes) {
        Ok(units) => units,
        Err(true) => {
            set_last_error(ERROR_NO_UNICODE_TRANSLATION);
            return Ok((0, GdkStatus::Success));
        }
        Err(false) => {
            set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        }
    };
    if destination_length == 0 {
        set_last_error(0);
        return Ok((units.len() as u64, GdkStatus::Success));
    }
    if units.len() > destination_length as usize {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return Ok((0, GdkStatus::Success));
    }
    let mut encoded = Vec::with_capacity(units.len() * 2);
    for unit in &units {
        encoded.extend_from_slice(&unit.to_le_bytes());
    }
    memory
        .write(destination, &encoded)
        .map_err(|_| GdkError::GuestMemory(destination, encoded.len()))?;
    set_last_error(0);
    Ok((units.len() as u64, GdkStatus::Success))
}

/// `WideCharToMultiByte` with the documented eight-argument Win32 signature. It returns the
/// exact UTF-8 length, honors `WC_ERR_INVALID_CHARS`, and reports best-fit replacement through
/// `lpUsedDefaultChar` instead of pretending a lossy conversion was exact.
// The eight-argument Win32 signature is part of the ABI; splitting it would obscure the
// parameter order that the dispatcher must preserve.
#[allow(clippy::too_many_arguments)]
fn wide_char_to_multi_byte(
    memory: &mut dyn Memory,
    code_page: u32,
    flags: u32,
    source: u64,
    source_length: u32,
    destination: u64,
    destination_length: u32,
    _default_character: u64,
    used_default_character: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if !supported_code_page(code_page)
        || flags & !(WC_ERR_INVALID_CHARS | WC_NO_BEST_FIT_CHARS) != 0
    {
        set_last_error(ERROR_INVALID_PARAMETER);
        return Ok((0, GdkStatus::Success));
    }
    let source_length = source_length as i32;
    let destination_length = destination_length as i32;
    if source_length < -1 || destination_length < 0 || source == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return Ok((0, GdkStatus::Success));
    }
    if destination == 0 && destination_length != 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return Ok((0, GdkStatus::Success));
    }
    let units = if source_length == -1 {
        let mut units = read_guest_wide_units(memory, source, MAX_CONVERSION_BYTES / 2)?;
        units.push(0);
        units
    } else {
        let count = usize::try_from(source_length).unwrap_or(0);
        if count > MAX_CONVERSION_BYTES / 2 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return Ok((0, GdkStatus::Success));
        }
        let mut units = vec![0_u16; count];
        let mut bytes = vec![0_u8; count * 2];
        memory
            .read(source, &mut bytes)
            .map_err(|_| GdkError::GuestMemory(source, bytes.len()))?;
        for (index, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
            units[index] = u16::from_le_bytes(*chunk);
        }
        units
    };
    let (bytes, replaced) =
        match utf16_to_narrow(code_page, flags & WC_ERR_INVALID_CHARS != 0, &units) {
            Ok(result) => result,
            Err(true) => {
                set_last_error(ERROR_NO_UNICODE_TRANSLATION);
                return Ok((0, GdkStatus::Success));
            }
            Err(false) => {
                set_last_error(ERROR_INVALID_PARAMETER);
                return Ok((0, GdkStatus::Success));
            }
        };
    if used_default_character != 0 {
        let value = u32::from(replaced).to_le_bytes();
        memory
            .write(used_default_character, &value)
            .map_err(|_| GdkError::GuestMemory(used_default_character, 4))?;
    }
    if destination_length == 0 {
        set_last_error(0);
        return Ok((bytes.len() as u64, GdkStatus::Success));
    }
    if bytes.len() > destination_length as usize {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return Ok((0, GdkStatus::Success));
    }
    memory
        .write(destination, &bytes)
        .map_err(|_| GdkError::GuestMemory(destination, bytes.len()))?;
    set_last_error(0);
    Ok((bytes.len() as u64, GdkStatus::Success))
}

fn wide_strlen(memory: &dyn Memory, pointer: u64) -> Result<(u64, GdkStatus), GdkError> {
    if pointer == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let mut units = 0_u64;
    loop {
        let address = pointer.wrapping_add(units * 2);
        let mut bytes = [0_u8; 2];
        memory
            .read(address, &mut bytes)
            .map_err(|_| GdkError::GuestMemory(address, 2))?;
        if u16::from_le_bytes(bytes) == 0 {
            return Ok((units, GdkStatus::Success));
        }
        units += 1;
        if units > (1 << 24) {
            return Err(GdkError::InvalidParameter(
                "wcslen exceeds the 16 MiB wide-string safety limit".to_owned(),
            ));
        }
    }
}

/// `wcscmp`: lexicographic comparison of NUL-terminated UTF-16 code units. The return value is a
/// signed `int`-style difference, so a caller that examines only its sign observes the documented
/// ordering. Surrogate pairs are compared as their constituent code units, exactly as UCRT does
/// for `wchar_t` strings; decoding them as Unicode scalar values would change the ordering.
fn wide_compare(memory: &dyn Memory, left: u64, right: u64) -> Result<(u64, GdkStatus), GdkError> {
    if left == 0 || right == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    const MAX_UNITS: u64 = 1 << 24;
    for index in 0..MAX_UNITS {
        let offset = index * 2;
        let left_address = left.wrapping_add(offset);
        let right_address = right.wrapping_add(offset);
        let mut a = [0_u8; 2];
        let mut b = [0_u8; 2];
        memory
            .read(left_address, &mut a)
            .map_err(|_| GdkError::GuestMemory(left_address, 2))?;
        memory
            .read(right_address, &mut b)
            .map_err(|_| GdkError::GuestMemory(right_address, 2))?;
        let a = u16::from_le_bytes(a);
        let b = u16::from_le_bytes(b);
        if a != b {
            let difference = i32::from(a) - i32::from(b);
            return Ok((difference as i64 as u64, GdkStatus::Success));
        }
        if a == 0 {
            return Ok((0, GdkStatus::Success));
        }
    }
    Err(GdkError::InvalidParameter(
        "wcscmp exceeds the 16 MiB wide-string safety limit".to_owned(),
    ))
}

/// The public Windows locale names this layer maps to real LCIDs. The table is deliberately
/// explicit: an unknown name returns 0 (the documented failure) rather than an invented locale.
/// Neutral names are only accepted when `LOCALE_ALLOW_NEUTRAL_NAMES` is set, matching UCRT.
fn locale_name_to_lcid(
    memory: &dyn Memory,
    pointer: u64,
    flags: u32,
) -> Result<(u64, GdkStatus), GdkError> {
    const LOCALE_ALLOW_NEUTRAL_NAMES: u32 = 0x0800_0000;
    if pointer == 0 || flags & !LOCALE_ALLOW_NEUTRAL_NAMES != 0 {
        return Ok((0, GdkStatus::Success));
    }
    let mut name = read_guest_wide_string(memory, pointer, 85)?;
    name.make_ascii_lowercase();
    name = name.replace('_', "-");
    if name.is_empty() {
        return Ok((0, GdkStatus::Success));
    }
    if !name.contains('-') && flags & LOCALE_ALLOW_NEUTRAL_NAMES == 0 {
        return Ok((0, GdkStatus::Success));
    }
    let lcid: u32 = match name.as_str() {
        "en" | "en-us" => 0x0409,
        "en-gb" => 0x0809,
        "en-au" => 0x0c09,
        "en-ca" => 0x1009,
        "en-nz" => 0x1409,
        "en-ie" => 0x1809,
        "en-za" => 0x1c09,
        "en-in" => 0x4009,
        "en-sg" => 0x4809,
        "fr" | "fr-fr" => 0x040c,
        "fr-be" => 0x080c,
        "fr-ca" => 0x0c0c,
        "fr-ch" => 0x100c,
        "de" | "de-de" => 0x0407,
        "de-at" => 0x0c07,
        "de-ch" => 0x0807,
        "es" | "es-es" => 0x0c0a,
        "es-mx" => 0x080a,
        "es-ar" => 0x2c0a,
        "es-co" => 0x240a,
        "es-cl" => 0x340a,
        "it" | "it-it" => 0x0410,
        "ja" | "ja-jp" => 0x0411,
        "ko" | "ko-kr" => 0x0412,
        "zh" | "zh-cn" | "zh-hans" => 0x0804,
        "zh-tw" | "zh-hant" => 0x0404,
        "zh-hk" => 0x0c04,
        "pt" | "pt-br" => 0x0416,
        "pt-pt" => 0x0816,
        "ru" | "ru-ru" => 0x0419,
        "pl" | "pl-pl" => 0x0415,
        "nl" | "nl-nl" => 0x0413,
        "sv" | "sv-se" => 0x041d,
        "da" | "da-dk" => 0x0406,
        "fi" | "fi-fi" => 0x040b,
        "nb" | "nb-no" => 0x0414,
        "nn" | "nn-no" => 0x0814,
        "tr" | "tr-tr" => 0x041f,
        "cs" | "cs-cz" => 0x0405,
        "hu" | "hu-hu" => 0x040e,
        "el" | "el-gr" => 0x0408,
        "he" | "he-il" => 0x040d,
        "ar" | "ar-sa" => 0x0401,
        "th" | "th-th" => 0x041e,
        "vi" | "vi-vn" => 0x042a,
        "id" | "id-id" => 0x0421,
        "uk" | "uk-ua" => 0x0422,
        "ro" | "ro-ro" => 0x0418,
        "sk" | "sk-sk" => 0x041b,
        "sl" | "sl-si" => 0x0424,
        "hr" | "hr-hr" => 0x041a,
        "bg" | "bg-bg" => 0x0402,
        "lt" | "lt-lt" => 0x0427,
        "lv" | "lv-lv" => 0x0426,
        "et" | "et-ee" => 0x0425,
        "fa" | "fa-ir" => 0x0429,
        "hi" | "hi-in" => 0x0439,
        "fil" | "fil-ph" => 0x0464,
        "ms" | "ms-my" => 0x043e,
        "ca" | "ca-es" => 0x0403,
        "is" | "is-is" => 0x040f,
        "af" | "af-za" => 0x0436,
        "sq" | "sq-al" => 0x041c,
        "hy" | "hy-am" => 0x042b,
        "ka" | "ka-ge" => 0x0437,
        "kk" | "kk-kz" => 0x043f,
        "mn" | "mn-mn" => 0x0450,
        _ => 0,
    };
    Ok((u64::from(lcid), GdkStatus::Success))
}

pub(crate) fn read_guest_wide_string(
    memory: &dyn Memory,
    pointer: u64,
    limit: usize,
) -> Result<String, GdkError> {
    Ok(String::from_utf16_lossy(&read_guest_wide_units(
        memory, pointer, limit,
    )?))
}

/// Reads wide characters as UTF-16 code units, preserving surrogate pairs. The wide formatter and
/// `%n` count these units, so decoding them individually would corrupt non-BMP text.
fn read_guest_wide_units(
    memory: &dyn Memory,
    pointer: u64,
    limit: usize,
) -> Result<Vec<u16>, GdkError> {
    let mut output = Vec::new();
    for index in 0..limit {
        let address = pointer.wrapping_add((index as u64) * 2);
        let mut bytes = [0_u8; 2];
        memory
            .read(address, &mut bytes)
            .map_err(|_| GdkError::GuestMemory(address, 2))?;
        let value = u16::from_le_bytes(bytes);
        if value == 0 {
            return Ok(output);
        }
        output.push(value);
    }
    Err(GdkError::GuestMemory(pointer, limit))
}

/// The number of logical processors this runtime reports to the guest: the host's logical CPUs,
/// capped at one 64-bit affinity word. `GetLogicalProcessorInformation` and the thread affinity
/// calls share this count so a processor number or mask bit the guest sees is the same one the
/// affinity calls accept.
pub(crate) fn logical_processor_count() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(64)
}

/// Fills SYSTEM_LOGICAL_PROCESSOR_INFORMATION entries for the host's logical processors.
///
/// Each entry describes one processor core with a one-bit affinity mask; cache entries are not
/// reported because this runtime has no cache topology to expose. The required-length query is
/// the documented two-call pattern (ERROR_INSUFFICIENT_BUFFER, then the caller's buffer).
fn get_logical_processor_information(
    memory: &mut dyn Memory,
    buffer: u64,
    length_pointer: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if length_pointer == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let processors = logical_processor_count();
    let required = (processors * 32) as u32;
    if buffer == 0 {
        write_u32(memory, length_pointer, required)?;
        set_last_error(122);
        return Ok((0, GdkStatus::Success));
    }
    let mut supplied = [0_u8; 4];
    memory
        .read(length_pointer, &mut supplied)
        .map_err(|_| GdkError::GuestMemory(length_pointer, 4))?;
    if u32::from_le_bytes(supplied) < required {
        write_u32(memory, length_pointer, required)?;
        set_last_error(122);
        return Ok((0, GdkStatus::Success));
    }
    let mut entries = vec![0_u8; required as usize];
    for index in 0..processors {
        let mask = 1_u64 << index;
        entries[index * 32..index * 32 + 8].copy_from_slice(&mask.to_le_bytes());
        // Relationship = RelationProcessorCore (0), union flags are zero.
    }
    memory
        .write(buffer, &entries)
        .map_err(|_| GdkError::GuestMemory(buffer, required as usize))?;
    write_u32(memory, length_pointer, required)?;
    set_last_error(0);
    Ok((1, GdkStatus::Success))
}

const MAX_CRT_BLOCK: u64 = 256 * 1024 * 1024;
const CRT_CHUNK: usize = 4096;

fn checked_span(destination: u64, length: u64) -> Result<(), GdkError> {
    destination
        .checked_add(length)
        .map(|_| ())
        .ok_or(GdkError::GuestMemory(destination, CRT_CHUNK))
}

fn memset(
    memory: &mut dyn Memory,
    destination: u64,
    byte: u8,
    length: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if length > MAX_CRT_BLOCK {
        return Ok((
            0,
            GdkStatus::NotSupported("memset block exceeds the 256 MiB host safety limit"),
        ));
    }
    if length == 0 {
        return Ok((destination, GdkStatus::Success));
    }
    checked_span(destination, length)?;
    let chunk = [byte; CRT_CHUNK];
    let mut offset = 0_u64;
    while offset < length {
        let count = usize::try_from((length - offset).min(CRT_CHUNK as u64)).expect("chunk");
        memory
            .write(destination + offset, &chunk[..count])
            .map_err(|_| GdkError::GuestMemory(destination + offset, count))?;
        offset += count as u64;
    }
    Ok((destination, GdkStatus::Success))
}

fn memcpy(
    memory: &mut dyn Memory,
    destination: u64,
    source: u64,
    length: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if length > MAX_CRT_BLOCK {
        return Ok((
            0,
            GdkStatus::NotSupported("memcpy block exceeds the 256 MiB host safety limit"),
        ));
    }
    if length == 0 {
        return Ok((destination, GdkStatus::Success));
    }
    checked_span(destination, length)?;
    checked_span(source, length)?;
    if destination > source && destination < source + length {
        return Ok((
            0,
            GdkStatus::NotSupported("memcpy source and destination overlap; use memmove"),
        ));
    }
    let mut buffer = vec![0_u8; CRT_CHUNK];
    let mut offset = 0_u64;
    while offset < length {
        let count = usize::try_from((length - offset).min(CRT_CHUNK as u64)).expect("chunk");
        memory
            .read(source + offset, &mut buffer[..count])
            .map_err(|_| GdkError::GuestMemory(source + offset, count))?;
        memory
            .write(destination + offset, &buffer[..count])
            .map_err(|_| GdkError::GuestMemory(destination + offset, count))?;
        offset += count as u64;
    }
    Ok((destination, GdkStatus::Success))
}

fn memmove(
    memory: &mut dyn Memory,
    destination: u64,
    source: u64,
    length: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if length > MAX_CRT_BLOCK {
        return Ok((
            0,
            GdkStatus::NotSupported("memmove block exceeds the 256 MiB host safety limit"),
        ));
    }
    if length == 0 {
        return Ok((destination, GdkStatus::Success));
    }
    checked_span(destination, length)?;
    checked_span(source, length)?;
    if destination > source && destination < source + length {
        let mut buffer = vec![0_u8; CRT_CHUNK];
        let mut remaining = length;
        while remaining > 0 {
            let count = usize::try_from(remaining.min(CRT_CHUNK as u64)).expect("chunk");
            let offset = remaining - count as u64;
            memory
                .read(source + offset, &mut buffer[..count])
                .map_err(|_| GdkError::GuestMemory(source + offset, count))?;
            memory
                .write(destination + offset, &buffer[..count])
                .map_err(|_| GdkError::GuestMemory(destination + offset, count))?;
            remaining = offset;
        }
    } else {
        return memcpy(memory, destination, source, length);
    }
    Ok((destination, GdkStatus::Success))
}

fn memcmp(
    memory: &dyn Memory,
    left: u64,
    right: u64,
    length: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if length > MAX_CRT_BLOCK {
        return Ok((
            0,
            GdkStatus::NotSupported("memcmp block exceeds the 256 MiB host safety limit"),
        ));
    }
    checked_span(left, length)?;
    checked_span(right, length)?;
    for offset in 0..length {
        let mut a = [0_u8; 1];
        let mut b = [0_u8; 1];
        memory
            .read(left + offset, &mut a)
            .map_err(|_| GdkError::GuestMemory(left + offset, 1))?;
        memory
            .read(right + offset, &mut b)
            .map_err(|_| GdkError::GuestMemory(right + offset, 1))?;
        if a[0] != b[0] {
            let difference = i64::from(a[0]) - i64::from(b[0]);
            return Ok((difference as u64, GdkStatus::Success));
        }
    }
    Ok((0, GdkStatus::Success))
}

fn strlen(memory: &dyn Memory, pointer: u64) -> Result<(u64, GdkStatus), GdkError> {
    for offset in 0..1_048_576_u64 {
        let mut byte = [0_u8; 1];
        memory
            .read(pointer + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(pointer + offset, 1))?;
        if byte[0] == 0 {
            return Ok((offset, GdkStatus::Success));
        }
    }
    Ok((
        0,
        GdkStatus::NotSupported("string is not NUL-terminated within 1 MiB"),
    ))
}

/// C `atoi`: leading ASCII whitespace, an optional sign, then decimal digits. Parsing stops at
/// the first non-digit, and no digits means zero. Values outside the 32-bit `int` range saturate
/// at `INT_MIN`/`INT_MAX`, matching the UCRT's `long`-then-cast behaviour on Windows where `long`
/// is 32 bits. The number is accumulated with saturation so a hostile string cannot overflow the
/// host arithmetic.
fn atoi(memory: &dyn Memory, pointer: u64) -> Result<(u64, GdkStatus), GdkError> {
    const MAX_CHARS: u64 = 1_048_576;
    if pointer == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let mut offset = 0_u64;
    loop {
        if offset >= MAX_CHARS {
            return Err(GdkError::InvalidParameter(
                "atoi input exceeds the 1 MiB safety limit".to_owned(),
            ));
        }
        let mut byte = [0_u8; 1];
        memory
            .read(pointer + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(pointer + offset, 1))?;
        if !matches!(byte[0], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            break;
        }
        offset += 1;
    }
    let negative = {
        let mut byte = [0_u8; 1];
        memory
            .read(pointer + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(pointer + offset, 1))?;
        if byte[0] == b'+' || byte[0] == b'-' {
            offset += 1;
            byte[0] == b'-'
        } else {
            false
        }
    };
    let mut magnitude = 0_u64;
    let mut digits = 0_u64;
    loop {
        if offset >= MAX_CHARS {
            return Err(GdkError::InvalidParameter(
                "atoi input exceeds the 1 MiB safety limit".to_owned(),
            ));
        }
        let mut byte = [0_u8; 1];
        memory
            .read(pointer + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(pointer + offset, 1))?;
        if !byte[0].is_ascii_digit() {
            break;
        }
        magnitude = magnitude
            .saturating_mul(10)
            .saturating_add(u64::from(byte[0] - b'0'));
        digits += 1;
        offset += 1;
    }
    if digits == 0 {
        return Ok((0, GdkStatus::Success));
    }
    let value = if negative {
        if magnitude >= 1_u64 << 31 {
            i64::from(i32::MIN)
        } else {
            -(magnitude as i64)
        }
    } else {
        magnitude.min(i64::from(i32::MAX) as u64) as i64
    };
    Ok((value as u64, GdkStatus::Success))
}

/// The four integer targets of the CRT string-to-integer exports: Windows `long` is 32 bits.
#[derive(Clone, Copy)]
enum IntegerKind {
    I64,
    I32,
    U64,
    U32,
}

fn is_c_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn digit_value(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some(u32::from(byte - b'0')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 10),
        b'A'..=b'Z' => Some(u32::from(byte - b'A') + 10),
        _ => None,
    }
}

fn starts_with_ignore_case(text: &[u8], prefix: &[u8]) -> bool {
    text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Scans a C floating-point subject sequence at the start of `text` (C locale). Returns the
/// converted value and the number of bytes the subject sequence occupies, or `None` when no
/// conversion can be performed. The longest valid prefix is taken: `"1e"` converts `1` and
/// leaves `e` for the caller.
fn scan_float(text: &[u8]) -> Option<(f64, usize)> {
    let mut index = 0;
    while index < text.len() && is_c_space(text[index]) {
        index += 1;
    }
    let mut negative = false;
    if index < text.len() && (text[index] == b'+' || text[index] == b'-') {
        negative = text[index] == b'-';
        index += 1;
    }
    let sign = |value: f64| if negative { -value } else { value };
    let rest = &text[index..];
    if starts_with_ignore_case(rest, b"inf") {
        let consumed = if starts_with_ignore_case(rest, b"infinity") {
            8
        } else {
            3
        };
        return Some((sign(f64::INFINITY), index + consumed));
    }
    if starts_with_ignore_case(rest, b"nan") {
        let mut consumed = 3;
        if rest.get(3) == Some(&b'(') {
            let mut cursor = 4;
            while cursor < rest.len()
                && (rest[cursor].is_ascii_alphanumeric() || rest[cursor] == b'_')
            {
                cursor += 1;
            }
            if rest.get(cursor) == Some(&b')') {
                consumed = cursor + 1;
            }
        }
        return Some((sign(f64::NAN), index + consumed));
    }
    if rest.len() >= 2 && rest[0] == b'0' && (rest[1] == b'x' || rest[1] == b'X') {
        if let Some((value, consumed)) = scan_hex_float(&rest[2..]) {
            return Some((sign(value), index + 2 + consumed));
        }
        // No hex mantissa: only the leading `0` is a valid subject sequence.
        return Some((sign(0.0), index + 1));
    }
    let mut cursor = 0;
    let mut integer_digits = 0;
    while cursor < rest.len() && rest[cursor].is_ascii_digit() {
        cursor += 1;
        integer_digits += 1;
    }
    let mut fraction_digits = 0;
    if cursor < rest.len() && rest[cursor] == b'.' {
        cursor += 1;
        while cursor < rest.len() && rest[cursor].is_ascii_digit() {
            cursor += 1;
            fraction_digits += 1;
        }
    }
    if integer_digits == 0 && fraction_digits == 0 {
        return None;
    }
    let mut end = cursor;
    if cursor < rest.len() && (rest[cursor] == b'e' || rest[cursor] == b'E') {
        let mut exponent = cursor + 1;
        if exponent < rest.len() && (rest[exponent] == b'+' || rest[exponent] == b'-') {
            exponent += 1;
        }
        let digits_start = exponent;
        while exponent < rest.len() && rest[exponent].is_ascii_digit() {
            exponent += 1;
        }
        if exponent > digits_start {
            end = exponent;
        }
    }
    // Normalise the accepted prefix so Rust's parser sees a plain decimal literal.
    let mut literal = String::with_capacity(end + 4);
    if negative {
        literal.push('-');
    }
    if integer_digits > 0 {
        literal.push_str(std::str::from_utf8(&rest[..integer_digits]).ok()?);
    } else {
        literal.push('0');
    }
    if fraction_digits > 0 {
        let fraction_start = integer_digits + 1;
        literal.push('.');
        literal.push_str(
            std::str::from_utf8(&rest[fraction_start..fraction_start + fraction_digits]).ok()?,
        );
    }
    if end > cursor {
        literal.extend(rest[cursor..end].iter().map(|&byte| char::from(byte)));
    }
    let value = literal.parse::<f64>().ok()?;
    Some((value, index + end))
}

/// Scans the hex mantissa and optional binary exponent after `0x`. Returns the value and the
/// consumed byte count, or `None` when there is no hex digit at all (the leading `0` is then
/// the whole subject sequence).
fn scan_hex_float(rest: &[u8]) -> Option<(f64, usize)> {
    let mut cursor = 0;
    let mut value = 0.0_f64;
    let mut integer_digits = 0;
    while cursor < rest.len() && rest[cursor].is_ascii_hexdigit() {
        value = value * 16.0 + f64::from(digit_value(rest[cursor]).expect("hex digit"));
        cursor += 1;
        integer_digits += 1;
    }
    let mut fraction_scale = 1.0_f64;
    let mut fraction_digits = 0;
    if cursor < rest.len() && rest[cursor] == b'.' {
        let mut look = cursor + 1;
        while look < rest.len() && rest[look].is_ascii_hexdigit() {
            fraction_scale /= 16.0;
            value += f64::from(digit_value(rest[look]).expect("hex digit")) * fraction_scale;
            look += 1;
            fraction_digits += 1;
        }
        if integer_digits > 0 || fraction_digits > 0 {
            cursor = look;
        }
    }
    if integer_digits == 0 && fraction_digits == 0 {
        return None;
    }
    let mut end = cursor;
    let mut exponent = 0_i64;
    if cursor < rest.len() && (rest[cursor] == b'p' || rest[cursor] == b'P') {
        let mut look = cursor + 1;
        let mut negative_exponent = false;
        if look < rest.len() && (rest[look] == b'+' || rest[look] == b'-') {
            negative_exponent = rest[look] == b'-';
            look += 1;
        }
        let digits_start = look;
        let mut magnitude = 0_i64;
        while look < rest.len() && rest[look].is_ascii_digit() {
            magnitude = (magnitude * 10 + i64::from(rest[look] - b'0')).min(1_000_000);
            look += 1;
        }
        if look > digits_start {
            exponent = if negative_exponent {
                -magnitude
            } else {
                magnitude
            };
            end = look;
        }
    }
    Some((scale_by_power_of_two(value, exponent), end))
}

/// Multiplies `value` by `2^exponent` in normal-range steps so overflow becomes infinity and
/// underflow becomes zero instead of producing an invalid exponent field.
fn scale_by_power_of_two(mut value: f64, exponent: i64) -> f64 {
    if value == 0.0 {
        return 0.0;
    }
    let mut remaining = exponent;
    while remaining > 1023 {
        value *= f64::from_bits(2046_u64 << 52);
        remaining -= 1023;
        if value.is_infinite() {
            return value;
        }
    }
    while remaining < -1022 {
        value *= f64::from_bits(1_u64 << 52);
        remaining += 1022;
    }
    value * f64::from_bits(((1023 + remaining) as u64) << 52)
}

/// `strtod(string, endptr)` for the C locale. Writes the first byte after the converted number
/// through `endptr` when it is non-null (the original string when no conversion happened).
pub(crate) fn strtod_parse(
    memory: &mut dyn Memory,
    string: u64,
    endptr: u64,
) -> Result<(f64, GdkStatus), GdkError> {
    const MAX_CHARS: usize = 1 << 20;
    if string == 0 {
        return Ok((0.0, GdkStatus::InvalidParameter));
    }
    let text = read_guest_string(memory, string, MAX_CHARS)?;
    match scan_float(&text) {
        Some((value, consumed)) => {
            if endptr != 0 {
                write_u64(memory, endptr, string.wrapping_add(consumed as u64))?;
            }
            Ok((value, GdkStatus::Success))
        }
        None => {
            if endptr != 0 {
                write_u64(memory, endptr, string)?;
            }
            Ok((0.0, GdkStatus::Success))
        }
    }
}

/// Scans a C integer subject sequence: leading white space, an optional sign, an optional
/// `0x`/`0X` prefix when the base is 0 or 16 and at least one hex digit follows, then digits of
/// the selected base. Returns the sign, the digit value (`overflow` once it no longer fits in
/// 64 bits), the consumed byte count and the overflow flag.
fn scan_integer(text: &[u8], base: u32) -> Option<(bool, u128, usize, bool)> {
    let mut index = 0;
    while index < text.len() && is_c_space(text[index]) {
        index += 1;
    }
    let mut negative = false;
    if index < text.len() && (text[index] == b'+' || text[index] == b'-') {
        negative = text[index] == b'-';
        index += 1;
    }
    let mut radix = base;
    if radix == 0 || radix == 16 {
        if index + 1 < text.len()
            && text[index] == b'0'
            && (text[index + 1] == b'x' || text[index + 1] == b'X')
        {
            let hex_digit_follows = index + 2 < text.len() && text[index + 2].is_ascii_hexdigit();
            if hex_digit_follows {
                radix = 16;
                index += 2;
            } else if radix == 0 {
                radix = 8;
            }
        } else if radix == 0 {
            radix = if index < text.len() && text[index] == b'0' {
                8
            } else {
                10
            };
        }
    }
    let digit_start = index;
    let mut value = 0_u128;
    let mut overflow = false;
    while index < text.len() {
        let Some(digit) = digit_value(text[index]) else {
            break;
        };
        if digit >= radix {
            break;
        }
        if !overflow {
            value = value * u128::from(radix) + u128::from(digit);
            if value > u128::from(u64::MAX) {
                overflow = true;
            }
        }
        index += 1;
    }
    if index == digit_start {
        return None;
    }
    Some((negative, value, index, overflow))
}

/// `strtol`/`strtoul`/`_strtoi64`/`_strtoui64` and `atol`/`atoll`: an optional end pointer, a
/// base (0 for auto, else 2..=36) and the same saturation rules as the CRT.
fn strto_integer(
    memory: &mut dyn Memory,
    string: u64,
    endptr: u64,
    base: u32,
    kind: IntegerKind,
) -> Result<(u64, GdkStatus), GdkError> {
    const MAX_CHARS: usize = 1 << 20;
    if string == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    if base != 0 && !(2..=36).contains(&base) {
        if endptr != 0 {
            write_u64(memory, endptr, string)?;
        }
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let text = read_guest_string(memory, string, MAX_CHARS)?;
    let Some((negative, magnitude, consumed, overflow)) = scan_integer(&text, base) else {
        if endptr != 0 {
            write_u64(memory, endptr, string)?;
        }
        return Ok((0, GdkStatus::Success));
    };
    if endptr != 0 {
        write_u64(memory, endptr, string.wrapping_add(consumed as u64))?;
    }
    let value = match kind {
        IntegerKind::I64 => {
            let limit = if negative {
                1_u128 << 63
            } else {
                (1_u128 << 63) - 1
            };
            if overflow || magnitude > limit {
                if negative {
                    i64::MIN as u64
                } else {
                    i64::MAX as u64
                }
            } else if negative {
                0_u128.wrapping_sub(magnitude) as u64
            } else {
                magnitude as u64
            }
        }
        IntegerKind::I32 => {
            let limit = if negative {
                1_u128 << 31
            } else {
                (1_u128 << 31) - 1
            };
            if overflow || magnitude > limit {
                if negative {
                    u64::from(i32::MIN as u32)
                } else {
                    u64::from(i32::MAX as u32)
                }
            } else if negative {
                0_u128.wrapping_sub(magnitude) as u32 as u64
            } else {
                magnitude as u32 as u64
            }
        }
        IntegerKind::U64 => {
            if overflow || magnitude > u128::from(u64::MAX) {
                u64::MAX
            } else {
                let value = magnitude as u64;
                if negative {
                    value.wrapping_neg()
                } else {
                    value
                }
            }
        }
        IntegerKind::U32 => {
            if overflow || magnitude > u128::from(u32::MAX) {
                u64::from(u32::MAX)
            } else {
                let value = magnitude as u32;
                u64::from(if negative {
                    value.wrapping_neg()
                } else {
                    value
                })
            }
        }
    };
    Ok((value, GdkStatus::Success))
}

fn strstr(memory: &dyn Memory, haystack: u64, needle: u64) -> Result<(u64, GdkStatus), GdkError> {
    if haystack == 0 || needle == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let (haystack_length, status) = strlen(memory, haystack)?;
    if status != GdkStatus::Success {
        return Ok((0, status));
    }
    let (needle_length, status) = strlen(memory, needle)?;
    if status != GdkStatus::Success {
        return Ok((0, status));
    }
    if needle_length == 0 {
        return Ok((haystack, GdkStatus::Success));
    }
    if needle_length > haystack_length {
        return Ok((0, GdkStatus::Success));
    }
    let mut haystack_bytes = vec![0_u8; usize::try_from(haystack_length).unwrap_or(0)];
    memory
        .read(haystack, &mut haystack_bytes)
        .map_err(|_| GdkError::GuestMemory(haystack, haystack_bytes.len()))?;
    let mut needle_bytes = vec![0_u8; usize::try_from(needle_length).unwrap_or(0)];
    memory
        .read(needle, &mut needle_bytes)
        .map_err(|_| GdkError::GuestMemory(needle, needle_bytes.len()))?;
    let last = haystack_bytes.len() - needle_bytes.len();
    for offset in 0..=last {
        if haystack_bytes[offset..offset + needle_bytes.len()] == needle_bytes {
            return Ok((haystack + offset as u64, GdkStatus::Success));
        }
    }
    Ok((0, GdkStatus::Success))
}

fn ctype_byte(value: u64) -> Option<u8> {
    let value = value as i32;
    (0..=255).contains(&value).then_some(value as u8)
}

fn ctype_flag(function: &str, value: u64) -> u64 {
    let Some(byte) = ctype_byte(value) else {
        return 0;
    };
    let result = match function {
        "isspace" => byte.is_ascii_whitespace(),
        "isalpha" => byte.is_ascii_alphabetic(),
        "isdigit" => byte.is_ascii_digit(),
        "isalnum" => byte.is_ascii_alphanumeric(),
        "isxdigit" => byte.is_ascii_hexdigit(),
        "isupper" => byte.is_ascii_uppercase(),
        "islower" => byte.is_ascii_lowercase(),
        "isprint" => (0x20..=0x7e).contains(&byte),
        "isgraph" => (0x21..=0x7e).contains(&byte),
        "ispunct" => (0x21..=0x7e).contains(&byte) && !byte.is_ascii_alphanumeric(),
        "iscntrl" => byte <= 0x1f || byte == 0x7f,
        _ => false,
    };
    u64::from(result)
}

fn ctype_map(function: &str, value: u64) -> u64 {
    let Some(byte) = ctype_byte(value) else {
        return u64::from(value as u32);
    };
    let mapped = match function {
        "toupper" => byte.to_ascii_uppercase(),
        "tolower" => byte.to_ascii_lowercase(),
        _ => byte,
    };
    u64::from(mapped)
}

fn strcpy(
    memory: &mut dyn Memory,
    destination: u64,
    source: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if destination == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let (length, status) = strlen(memory, source)?;
    if status != GdkStatus::Success {
        return Ok((0, status));
    }
    let mut bytes = vec![0_u8; usize::try_from(length).unwrap_or(0) + 1];
    memory
        .read(source, &mut bytes[..usize::try_from(length).unwrap_or(0)])
        .map_err(|_| GdkError::GuestMemory(source, bytes.len()))?;
    memory
        .write(destination, &bytes)
        .map_err(|_| GdkError::GuestMemory(destination, bytes.len()))?;
    Ok((destination, GdkStatus::Success))
}

fn strcspn(memory: &dyn Memory, text: u64, reject: u64) -> Result<(u64, GdkStatus), GdkError> {
    if text == 0 || reject == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let mut rejects = Vec::new();
    let mut terminated = false;
    for offset in 0..1_048_576_u64 {
        let mut byte = [0_u8; 1];
        memory
            .read(reject + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(reject + offset, 1))?;
        if byte[0] == 0 {
            terminated = true;
            break;
        }
        rejects.push(byte[0]);
    }
    if !terminated {
        return Ok((
            0,
            GdkStatus::NotSupported("strcspn reject set is not NUL-terminated within 1 MiB"),
        ));
    }
    for offset in 0..1_048_576_u64 {
        let mut byte = [0_u8; 1];
        memory
            .read(text + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(text + offset, 1))?;
        if byte[0] == 0 || rejects.contains(&byte[0]) {
            return Ok((offset, GdkStatus::Success));
        }
    }
    Ok((
        0,
        GdkStatus::NotSupported("strcspn input is not NUL-terminated within 1 MiB"),
    ))
}

/// `strtok_s` on guest ANSI memory. The first call supplies the string, later calls pass null and
/// use the saved context. Delimiters are NUL-terminated; the function writes the terminating NUL
/// into the token and saves the address after it. It is bounded to 1 MiB like the other CRT string
/// helpers and reports malformed pointers instead of scanning arbitrary memory.
fn strtok_s(
    memory: &mut dyn Memory,
    token: u64,
    delimiters: u64,
    context: u64,
) -> Result<(u64, GdkStatus), GdkError> {
    if context == 0 || delimiters == 0 {
        return Ok((0, GdkStatus::InvalidParameter));
    }
    let mut saved = [0_u8; 8];
    memory
        .read(context, &mut saved)
        .map_err(|_| GdkError::GuestMemory(context, 8))?;
    let start = if token != 0 {
        token
    } else {
        u64::from_le_bytes(saved)
    };
    if start == 0 {
        return Ok((0, GdkStatus::Success));
    }
    let (delimiter_len, delimiter_status) = strlen(memory, delimiters)?;
    if delimiter_status != GdkStatus::Success {
        return Ok((0, delimiter_status));
    }
    let delimiter_len = usize::try_from(delimiter_len).unwrap_or(0);
    let mut delimiter_bytes = vec![0_u8; delimiter_len];
    if delimiter_len != 0 {
        memory
            .read(delimiters, &mut delimiter_bytes)
            .map_err(|_| GdkError::GuestMemory(delimiters, delimiter_len))?;
    }
    let is_delimiter = |byte: u8| delimiter_bytes.contains(&byte);
    let mut offset = 0_u64;
    loop {
        if offset >= 1_048_576 {
            return Ok((
                0,
                GdkStatus::NotSupported("strtok_s token is not NUL-terminated within 1 MiB"),
            ));
        }
        let mut byte = [0_u8; 1];
        memory
            .read(start + offset, &mut byte)
            .map_err(|_| GdkError::GuestMemory(start + offset, 1))?;
        if byte[0] == 0 {
            memory
                .write(context, &0_u64.to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(context, 8))?;
            return Ok((0, GdkStatus::Success));
        }
        if !is_delimiter(byte[0]) {
            break;
        }
        offset += 1;
    }
    let token_start = start + offset;
    loop {
        let address = start + offset;
        if offset >= 1_048_576 {
            return Ok((
                0,
                GdkStatus::NotSupported("strtok_s token is not NUL-terminated within 1 MiB"),
            ));
        }
        let mut byte = [0_u8; 1];
        memory
            .read(address, &mut byte)
            .map_err(|_| GdkError::GuestMemory(address, 1))?;
        if byte[0] == 0 {
            memory
                .write(context, &0_u64.to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(context, 8))?;
            return Ok((token_start, GdkStatus::Success));
        }
        if is_delimiter(byte[0]) {
            memory
                .write(address, &[0])
                .map_err(|_| GdkError::GuestMemory(address, 1))?;
            let next = address + 1;
            memory
                .write(context, &next.to_le_bytes())
                .map_err(|_| GdkError::GuestMemory(context, 8))?;
            return Ok((token_start, GdkStatus::Success));
        }
        offset += 1;
    }
}

/// ANSI string comparison with the CRT's return convention: the signed difference of the first
/// differing bytes, or zero. `limit` is the maximum number of bytes inspected (`None` means the
/// strings are compared through their NUL terminators).
fn ansi_compare(
    memory: &dyn Memory,
    left: u64,
    right: u64,
    limit: Option<u64>,
    case_insensitive: bool,
) -> Result<(u64, GdkStatus), GdkError> {
    let maximum = limit.unwrap_or(1_048_576).min(1_048_576);
    for offset in 0..maximum {
        let mut a = [0_u8; 1];
        let mut b = [0_u8; 1];
        memory
            .read(left + offset, &mut a)
            .map_err(|_| GdkError::GuestMemory(left + offset, 1))?;
        memory
            .read(right + offset, &mut b)
            .map_err(|_| GdkError::GuestMemory(right + offset, 1))?;
        let (a, b) = if case_insensitive {
            (a[0].to_ascii_lowercase(), b[0].to_ascii_lowercase())
        } else {
            (a[0], b[0])
        };
        if a != b {
            let difference = i32::from(a) - i32::from(b);
            return Ok((difference as i64 as u64, GdkStatus::Success));
        }
        if a == 0 {
            break;
        }
    }
    Ok((0, GdkStatus::Success))
}

/// `wcsrchr`: the last occurrence of `needle` in a NUL-terminated UTF-16 string, or NULL.
/// Passing 0 finds the terminator, as the C standard specifies.
fn wide_character_search(
    memory: &dyn Memory,
    string: u64,
    needle: u16,
) -> Result<(u64, GdkStatus), GdkError> {
    let mut found = 0_u64;
    let mut offset = 0_u64;
    loop {
        let mut bytes = [0_u8; 2];
        memory
            .read(string.wrapping_add(offset), &mut bytes)
            .map_err(|_| GdkError::GuestMemory(string.wrapping_add(offset), 2))?;
        let unit = u16::from_le_bytes(bytes);
        if unit == needle {
            found = string.wrapping_add(offset);
        }
        if unit == 0 {
            break;
        }
        offset = offset.wrapping_add(2);
    }
    Ok((found, GdkStatus::Success))
}

fn current_last_error() -> u32 {
    LAST_ERROR.with(Cell::get)
}

pub(crate) fn set_last_error(value: u32) {
    LAST_ERROR.with(|slot| slot.set(value));
}

pub(crate) fn current_thread_id() -> u32 {
    THREAD_ID.with(|slot| {
        let current = slot.get();
        if current != 0 {
            return current;
        }
        let assigned = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
        slot.set(assigned);
        assigned
    })
}

/// Host monotonic counter in the same 10 MHz timebase reported by
/// `QueryPerformanceFrequency`. D3D12 queue timestamps use this clock so guest CPU and GPU
/// calibration values share one coherent monotonic timebase.
pub(crate) fn qpc() -> u64 {
    (epoch().elapsed().as_nanos() / 100).min(u128::from(u64::MAX)) as u64
}

/// The provider's public capability matrix. It is deliberately small and explicit so the
/// compatibility report can quote it instead of inferring support from a module name.
pub fn export_table() -> [(&'static str, &'static str, &'static str); 13] {
    [
        (
            "GetSystemTimeAsFileTime",
            "implemented",
            "writes the 100 ns FILETIME",
        ),
        (
            "GetSystemTime",
            "implemented",
            "writes the 16-byte UTC SYSTEMTIME",
        ),
        ("GetCurrentProcess", "implemented", "pseudo-handle -1"),
        ("GetCurrentProcessId", "implemented", "host process id"),
        (
            "GetCurrentThreadId",
            "implemented",
            "per-host-thread guest id",
        ),
        ("GetCurrentThread", "implemented", "pseudo-handle -2"),
        ("GetLastError", "implemented", "per-host-thread value"),
        ("SetLastError", "implemented", "per-host-thread value"),
        (
            "QueryPerformanceCounter",
            "implemented",
            "monotonic 100 ns ticks",
        ),
        ("QueryPerformanceFrequency", "implemented", "10,000,000 Hz"),
        (
            "GetTickCount",
            "implemented",
            "milliseconds since process start",
        ),
        (
            "GetTickCount64",
            "implemented",
            "milliseconds since process start",
        ),
        (
            "IsDebuggerPresent",
            "implemented",
            "false; no debugger is attached",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_cpu::CpuError;

    struct Buffer(Vec<u8>);

    impl Memory for Buffer {
        fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
            let start = usize::try_from(address).map_err(|_| CpuError::Memory {
                rip: address,
                length: out.len(),
            })?;
            let end = start
                .checked_add(out.len())
                .filter(|end| *end <= self.0.len())
                .ok_or(CpuError::Memory {
                    rip: address,
                    length: out.len(),
                })?;
            out.copy_from_slice(&self.0[start..end]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
            let start = usize::try_from(address).map_err(|_| CpuError::Memory {
                rip: address,
                length: bytes.len(),
            })?;
            let end = start
                .checked_add(bytes.len())
                .filter(|end| *end <= self.0.len())
                .ok_or(CpuError::Memory {
                    rip: address,
                    length: bytes.len(),
                })?;
            self.0[start..end].copy_from_slice(bytes);
            Ok(())
        }
    }

    #[test]
    fn precise_file_time_has_the_same_windows_epoch() {
        let mut memory = Buffer(vec![0; 0x20]);
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let (value, status) = call(
            &mut memory,
            "api-ms-win-core-sysinfo-l1-2-0.dll",
            "GetSystemTimePreciseAsFileTime",
            &[0x10],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(value, 0);
        assert_eq!(status, GdkStatus::Success);
        let written = u64::from_le_bytes(memory.0[0x10..0x18].try_into().expect("eight bytes"));
        let seconds = written / 10_000_000;
        assert!(seconds >= before + UNIX_TO_FILETIME_SECONDS);
        assert!(seconds <= before + UNIX_TO_FILETIME_SECONDS + 2);
    }

    #[test]
    fn multi_byte_to_wide_char_converts_utf8_and_checks_the_buffer() {
        let mut memory = Buffer(vec![0; 0x100]);
        memory.0[0x20..0x24].copy_from_slice(b"h\xc3\xa9\0");
        let (required, status) = call(
            &mut memory,
            "api-ms-win-core-string-l1-1-0.dll",
            "MultiByteToWideChar",
            &[65001, 0, 0x20, u32::MAX as u64, 0, 0],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(required, 3, "two characters plus the terminating NUL");
        let (written, status) = call(
            &mut memory,
            "api-ms-win-core-string-l1-1-0.dll",
            "MultiByteToWideChar",
            &[65001, 0, 0x20, u32::MAX as u64, 0x40, 3],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(written, 3);
        assert_eq!(&memory.0[0x40..0x46], b"h\0\xe9\0\0\0");
        let (too_small, _) = call(
            &mut memory,
            "api-ms-win-core-string-l1-1-0.dll",
            "MultiByteToWideChar",
            &[65001, 0, 0x20, u32::MAX as u64, 0x60, 2],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(too_small, 0);
        assert_eq!(current_last_error(), ERROR_INSUFFICIENT_BUFFER);
    }

    #[test]
    fn wide_char_to_multi_byte_converts_utf16_and_reports_defaults() {
        let mut memory = Buffer(vec![0; 0x100]);
        for (index, unit) in [b'h' as u16, 0x00e9, 0].into_iter().enumerate() {
            memory.0[0x40 + index * 2..0x42 + index * 2].copy_from_slice(&unit.to_le_bytes());
        }
        let (required, status) = call(
            &mut memory,
            "api-ms-win-core-string-l1-1-0.dll",
            "WideCharToMultiByte",
            &[65001, 0, 0x40, u32::MAX as u64, 0, 0, 0, 0x90],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(required, 4, "h, two UTF-8 bytes for e-acute, and NUL");
        assert_eq!(&memory.0[0x90..0x94], &0_u32.to_le_bytes());
        let (written, _) = call(
            &mut memory,
            "api-ms-win-core-string-l1-1-0.dll",
            "WideCharToMultiByte",
            &[65001, 0, 0x40, u32::MAX as u64, 0x70, 4, 0, 0x90],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(written, 4);
        assert_eq!(&memory.0[0x70..0x74], b"h\xc3\xa9\0");
        assert_eq!(&memory.0[0x90..0x94], &0_u32.to_le_bytes());
    }

    #[test]
    fn conversion_rejects_invalid_utf8_when_strict_and_replaces_otherwise() {
        let mut memory = Buffer(vec![0; 0x100]);
        memory.0[0x20..0x23].copy_from_slice(b"\xffa\0");
        let (strict, _) = call(
            &mut memory,
            "api-ms-win-core-string-l1-1-0.dll",
            "MultiByteToWideChar",
            &[
                65001,
                MB_ERR_INVALID_CHARS as u64,
                0x20,
                u32::MAX as u64,
                0,
                0,
            ],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(strict, 0);
        assert_eq!(current_last_error(), ERROR_NO_UNICODE_TRANSLATION);
        let (lossy, _) = call(
            &mut memory,
            "api-ms-win-core-string-l1-1-0.dll",
            "MultiByteToWideChar",
            &[65001, 0, 0x20, u32::MAX as u64, 0, 0],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(
            lossy, 3,
            "replacement character, a, and NUL in UTF-16 units"
        );
    }

    #[test]
    fn strcspn_counts_until_a_rejected_byte() {
        let mut memory = Buffer(vec![0; 0x40]);
        memory.0[0x20..0x29].copy_from_slice(b"abc,def\0\0");
        memory.0[0x30..0x32].copy_from_slice(b",\0");
        let (length, status) = call(
            &mut memory,
            "api-ms-win-crt-string-l1-1-0.dll",
            "strcspn",
            &[0x20, 0x30],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(length, 3);
    }

    #[test]
    fn locale_and_geo_names_are_utf16_and_terminated() {
        let mut memory = Buffer(vec![0; 0x40]);
        let (geo, status) = call(
            &mut memory,
            "api-ms-win-core-localization-l1-2-3.dll",
            "GetUserDefaultGeoName",
            &[0x10, 0x20],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(geo, 3);
        assert_eq!(&memory.0[0x10..0x16], b"U\0S\0\0\0");
        let (locale, status) = call(
            &mut memory,
            "api-ms-win-core-localization-l1-2-3.dll",
            "GetUserDefaultLocaleName",
            &[0x10, 0x20],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(locale, 6);
        assert_eq!(&memory.0[0x10..0x1c], b"e\0n\0-\0U\0S\0\0\0");
    }

    #[test]
    fn file_time_has_the_windows_epoch_and_resolution() {
        let mut memory = Buffer(vec![0; 0x20]);
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let (value, status) = call(
            &mut memory,
            "api-ms-win-core-sysinfo-l1-1-0.dll",
            "GetSystemTimeAsFileTime",
            &[0x10],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(value, 0);
        assert_eq!(status, GdkStatus::Success);
        let written = u64::from_le_bytes(memory.0[0x10..0x18].try_into().expect("eight bytes"));
        let seconds = written / 10_000_000;
        assert!(seconds >= before + UNIX_TO_FILETIME_SECONDS);
        assert!(seconds <= before + UNIX_TO_FILETIME_SECONDS + 2);
    }

    #[test]
    fn qpc_is_monotonic_and_frequency_is_fixed() {
        let mut first = Buffer(vec![0; 0x20]);
        let mut second = Buffer(vec![0; 0x20]);
        call(
            &mut first,
            "api-ms-win-core-profile-l1-1-0.dll",
            "QueryPerformanceCounter",
            &[0x10],
        )
        .expect("call")
        .expect("implemented");
        std::thread::sleep(std::time::Duration::from_millis(2));
        call(
            &mut second,
            "api-ms-win-core-profile-l1-1-0.dll",
            "QueryPerformanceCounter",
            &[0x10],
        )
        .expect("call")
        .expect("implemented");
        let a = u64::from_le_bytes(first.0[0x10..0x18].try_into().expect("eight"));
        let b = u64::from_le_bytes(second.0[0x10..0x18].try_into().expect("eight"));
        assert!(b >= a);
        let mut frequency = Buffer(vec![0; 0x20]);
        call(
            &mut frequency,
            "api-ms-win-core-profile-l1-1-0.dll",
            "QueryPerformanceFrequency",
            &[0x10],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(
            u64::from_le_bytes(frequency.0[0x10..0x18].try_into().expect("eight")),
            QPC_TICKS_PER_SECOND
        );
    }

    #[test]
    fn wcslen_counts_utf16_units_and_rejects_a_null_pointer() {
        let mut memory = Buffer(vec![0_u8; 0x100]);
        let text = "π😀".encode_utf16().collect::<Vec<_>>();
        write_wide(&mut memory, 0x10, &text);
        let (length, status) = wide_strlen(&memory, 0x10).expect("wcslen");
        assert_eq!(length, 3, "π plus the surrogate pair's two units");
        assert_eq!(status, GdkStatus::Success);
        let (length, status) = wide_strlen(&memory, 0).expect("null");
        assert_eq!(length, 0);
        assert_eq!(status, GdkStatus::InvalidParameter);
    }

    #[test]
    fn wcscmp_compares_utf16_units_with_a_signed_result() {
        let module = "api-ms-win-crt-string-l1-1-0.dll";
        assert!(resolve_export(module, "wcscmp"));
        assert_eq!(argument_count("wcscmp"), Some(2));
        let mut memory = Buffer(vec![0_u8; 0x200]);
        let values = [
            "same", "same", "abc", "abd", "z", "a", "abc", "abcd", "π😀", "π😁",
        ];
        let mut pointers = Vec::new();
        for (index, value) in values.iter().enumerate() {
            let pointer = 0x10 + index as u64 * 0x20;
            let units = value.encode_utf16().collect::<Vec<_>>();
            write_wide(&mut memory, pointer, &units);
            pointers.push(pointer);
        }
        let compare = |memory: &mut Buffer, index: usize| {
            call(
                memory,
                module,
                "wcscmp",
                &[pointers[index], pointers[index + 1]],
            )
            .expect("call")
            .expect("implemented")
            .0 as i64 as i32
        };
        assert_eq!(compare(&mut memory, 0), 0);
        assert!(compare(&mut memory, 2) < 0);
        assert!(compare(&mut memory, 4) > 0);
        assert!(
            compare(&mut memory, 6) < 0,
            "the shorter prefix sorts first"
        );
        assert!(
            compare(&mut memory, 8) < 0,
            "surrogate code units are ordered"
        );

        let (result, status) = call(&mut memory, module, "wcscmp", &[0, pointers[1]])
            .expect("null call")
            .expect("implemented");
        assert_eq!(result, 0);
        assert_eq!(status, GdkStatus::InvalidParameter);
        let error = call(&mut memory, module, "wcscmp", &[0x100, 0x300])
            .expect_err("an unmapped wide string is a guest-memory fault");
        assert!(matches!(error, GdkError::GuestMemory(_, 2)), "{error:?}");
    }

    #[test]
    fn locale_name_to_lcid_maps_real_names_and_rejects_unknown_ones() {
        let module = "api-ms-win-core-localization-l1-2-0.dll";
        assert!(resolve_export(module, "LocaleNameToLCID"));
        assert_eq!(argument_count("LocaleNameToLCID"), Some(2));
        let mut memory = Buffer(vec![0_u8; 0x200]);
        for (index, name) in ["en-US", "EN-gb", "fr-CA", "de-DE", "not-a-locale"]
            .iter()
            .enumerate()
        {
            let pointer = 0x10 + index as u64 * 0x20;
            let units = name.encode_utf16().collect::<Vec<_>>();
            write_wide(&mut memory, pointer, &units);
        }
        let lookup = |memory: &mut Buffer, pointer: u64, flags: u64| {
            call(memory, module, "LocaleNameToLCID", &[pointer, flags])
                .expect("call")
                .expect("implemented")
                .0
        };
        assert_eq!(lookup(&mut memory, 0x10, 0), 0x0409);
        assert_eq!(lookup(&mut memory, 0x30, 0), 0x0809);
        assert_eq!(lookup(&mut memory, 0x50, 0), 0x0c0c);
        assert_eq!(lookup(&mut memory, 0x70, 0), 0x0407);
        assert_eq!(
            lookup(&mut memory, 0x90, 0),
            0,
            "unknown names fail honestly"
        );
        assert_eq!(
            lookup(&mut memory, 0x90, 0x0800_0000),
            0,
            "allowing neutral names does not invent an unknown locale"
        );
        write_wide(&mut memory, 0xb0, &"en".encode_utf16().collect::<Vec<_>>());
        assert_eq!(
            lookup(&mut memory, 0xb0, 0),
            0,
            "neutral name needs its flag"
        );
        assert_eq!(lookup(&mut memory, 0xb0, 0x0800_0000), 0x0409);
        assert_eq!(lookup(&mut memory, 0, 0), 0);
        assert_eq!(lookup(&mut memory, 0x10, 1), 0, "unknown flags fail");
        let error = call(&mut memory, module, "LocaleNameToLCID", &[0x300, 0])
            .expect_err("an unmapped locale name is a guest-memory fault");
        assert!(matches!(error, GdkError::GuestMemory(_, 2)), "{error:?}");
    }

    #[test]
    fn atoi_parses_sign_whitespace_digits_and_saturates() {
        let module = "api-ms-win-crt-convert-l1-1-0.dll";
        assert!(resolve_export(module, "atoi"));
        assert_eq!(argument_count("atoi"), Some(1));
        let mut memory = Buffer(vec![0_u8; 0x200]);
        let values: [&[u8]; 8] = [
            b"42\0",
            b"-17\0",
            b" \t\r\n+42xyz\0",
            b"abc\0",
            b"+0007\0",
            b"999999999999999999999\0",
            b"-999999999999999999999\0",
            b"2147483648\0",
        ];
        for (index, value) in values.iter().enumerate() {
            memory
                .write(0x10 + index as u64 * 0x20, value)
                .expect("string");
        }
        let value = |memory: &mut Buffer, pointer: u64| {
            call(memory, module, "atoi", &[pointer])
                .expect("call")
                .expect("implemented")
                .0 as i64 as i32
        };
        assert_eq!(value(&mut memory, 0x10), 42);
        assert_eq!(value(&mut memory, 0x30), -17);
        assert_eq!(
            value(&mut memory, 0x50),
            42,
            "leading C whitespace and sign"
        );
        assert_eq!(value(&mut memory, 0x70), 0, "no digits is zero");
        assert_eq!(value(&mut memory, 0x90), 7);
        assert_eq!(
            value(&mut memory, 0xb0),
            i32::MAX,
            "positive overflow saturates"
        );
        assert_eq!(
            value(&mut memory, 0xd0),
            i32::MIN,
            "negative overflow saturates"
        );
        assert_eq!(value(&mut memory, 0xf0), i32::MAX);
        let (result, status) = call(&mut memory, module, "atoi", &[0])
            .expect("null")
            .expect("implemented");
        assert_eq!(result, 0);
        assert_eq!(status, GdkStatus::InvalidParameter);
        let error = call(&mut memory, module, "atoi", &[0x300])
            .expect_err("unmapped input is a guest-memory fault");
        assert!(matches!(error, GdkError::GuestMemory(_, 1)), "{error:?}");
    }

    #[test]
    fn strtod_parses_decimal_hex_and_special_values_with_endptr() {
        let module = "api-ms-win-crt-convert-l1-1-0.dll";
        for name in ["strtod", "strtof", "atof"] {
            assert!(resolve_export(module, name), "{name}");
        }
        assert_eq!(argument_count("strtod"), Some(2));
        assert_eq!(argument_count("strtof"), Some(2));
        assert_eq!(argument_count("atof"), Some(1));
        let mut memory = Buffer(vec![0_u8; 0x400]);
        let cases: [(&[u8], f64, usize); 17] = [
            (b"3.5#x\0", 3.5, 3),
            (b"  -0.25e2tail\0", -25.0, 9),
            (b"+.5\0", 0.5, 3),
            (b"1.\0", 1.0, 2),
            (b"1e\0", 1.0, 1),
            (b"1e+\0", 1.0, 1),
            (b"1e-3\0", 0.001, 4),
            (b"0x1.8p1!\0", 3.0, 7),
            (b"0x10\0", 16.0, 4),
            (b"0x\0", 0.0, 1),
            (b"infinity!\0", f64::INFINITY, 8),
            (b"-INFx\0", f64::NEG_INFINITY, 4),
            (b"nan(abc_1)!\0", f64::NAN, 10),
            (b"abc\0", 0.0, 0),
            (b"   +xyz\0", 0.0, 0),
            (b"1e999\0", f64::INFINITY, 5),
            (b"-1e-999\0", -0.0, 7),
        ];
        for (index, (text, expected, consumed)) in cases.iter().enumerate() {
            let address = 0x10 + index as u64 * 0x20;
            memory.write(address, text).expect("string");
            memory
                .write(0x300, &0_u64.to_le_bytes())
                .expect("endptr reset");
            let (value, status) = strtod_parse(&mut memory, address, 0x300).expect("strtod");
            assert_eq!(status, GdkStatus::Success, "case {index}");
            if expected.is_nan() {
                assert!(value.is_nan(), "case {index}: {value}");
            } else {
                assert_eq!(value.to_bits(), expected.to_bits(), "case {index}: {value}");
            }
            let end = u64::from_le_bytes(memory.0[0x300..0x308].try_into().expect("endptr"));
            assert_eq!(end, address + *consumed as u64, "case {index} endptr");
        }
        // A null end pointer is allowed; a null string is the invalid-parameter case.
        assert_eq!(
            strtod_parse(&mut memory, 0x10, 0).expect("no endptr").0,
            3.5
        );
        let (value, status) = strtod_parse(&mut memory, 0, 0x300).expect("null string");
        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        assert_eq!(status, GdkStatus::InvalidParameter);
    }

    #[test]
    fn strto_integer_family_handles_bases_signs_and_saturation() {
        let module = "api-ms-win-crt-convert-l1-1-0.dll";
        for (name, count) in [
            ("strtol", 3),
            ("strtoll", 3),
            ("strtoul", 3),
            ("strtoull", 3),
            ("_strtoi64", 3),
            ("_strtoui64", 3),
            ("atol", 1),
            ("atoll", 1),
        ] {
            assert!(resolve_export(module, name), "{name}");
            assert_eq!(argument_count(name), Some(count), "{name}");
        }
        let mut memory = Buffer(vec![0_u8; 0x600]);
        let strings: [&[u8]; 12] = [
            b"  -42xyz\0",
            b"0x1f\0",
            b"077\0",
            b"z\0",
            b"99999999999999999999\0",
            b"-99999999999999999999\0",
            b"0x\0",
            b"  +12\0",
            b"-1\0",
            b"7fffffff\0",
            b"4294967296\0",
            b"-0\0",
        ];
        for (index, text) in strings.iter().enumerate() {
            memory
                .write(0x10 + index as u64 * 0x20, text)
                .expect("string");
        }
        let call_int =
            |memory: &mut Buffer, name: &str, string: u64, endptr: u64, base: u64| -> u64 {
                call(memory, module, name, &[string, endptr, base])
                    .expect("call")
                    .expect("implemented")
                    .0
            };
        let read_end = |memory: &Buffer, pointer: usize| -> u64 {
            u64::from_le_bytes(memory.0[pointer..pointer + 8].try_into().expect("endptr"))
        };
        assert_eq!(call_int(&mut memory, "strtoll", 0x10, 0x300, 0) as i64, -42);
        assert_eq!(read_end(&memory, 0x300), 0x15);
        // Hex and octal auto bases.
        assert_eq!(call_int(&mut memory, "strtoll", 0x30, 0, 0), 0x1f);
        assert_eq!(call_int(&mut memory, "strtoll", 0x50, 0, 0), 0o77);
        // Base 36 accepts letters; base 10 leaves them unconsumed.
        assert_eq!(call_int(&mut memory, "strtoll", 0x70, 0, 36), 35);
        assert_eq!(call_int(&mut memory, "strtoll", 0x70, 0, 10), 0);
        // Saturation for both signs.
        assert_eq!(
            call_int(&mut memory, "strtoll", 0x90, 0, 10) as i64,
            i64::MAX
        );
        assert_eq!(
            call_int(&mut memory, "strtoll", 0xb0, 0, 10) as i64,
            i64::MIN
        );
        assert_eq!(
            call_int(&mut memory, "_strtoi64", 0x90, 0, 10) as i64,
            i64::MAX
        );
        // "0x" with no hex digit parses the leading zero in the auto base.
        assert_eq!(call_int(&mut memory, "strtoll", 0xd0, 0x310, 0), 0);
        assert_eq!(read_end(&memory, 0x310), 0xd1);
        // An unsupported base converts nothing.
        assert_eq!(call_int(&mut memory, "strtoll", 0x30, 0, 1), 0);
        // 32-bit long saturates at LONG_MAX/ULONG_MAX and keeps only 32 bits.
        assert_eq!(
            call_int(&mut memory, "strtol", 0x90, 0, 10),
            u64::from(i32::MAX as u32)
        );
        assert_eq!(
            call_int(&mut memory, "strtol", 0x10, 0, 0) as u32,
            (-42_i32) as u32
        );
        assert_eq!(
            call_int(&mut memory, "atol", 0x10, 0, 0) as u32,
            (-42_i32) as u32
        );
        assert_eq!(call_int(&mut memory, "atoll", 0x10, 0, 0) as i64, -42);
        // Unsigned: "-1" wraps and overflow saturates.
        assert_eq!(call_int(&mut memory, "strtoull", 0x110, 0, 0), u64::MAX);
        assert_eq!(call_int(&mut memory, "_strtoui64", 0x90, 0, 10), u64::MAX);
        assert_eq!(
            call_int(&mut memory, "strtoul", 0x110, 0, 0),
            u64::from(u32::MAX)
        );
        assert_eq!(
            call_int(&mut memory, "strtoul", 0x150, 0, 0),
            u64::from(u32::MAX)
        );
        assert_eq!(call_int(&mut memory, "strtoul", 0xf0, 0, 0), 12);
        assert_eq!(call_int(&mut memory, "atoll", 0x70, 0, 0), 0);
        // A null end pointer is allowed; a null string is the invalid-parameter case.
        assert_eq!(call_int(&mut memory, "strtoll", 0x10, 0, 0) as i64, -42);
        let (result, status) = call(&mut memory, module, "strtoll", &[0, 0, 10])
            .expect("null")
            .expect("implemented");
        assert_eq!(result, 0);
        assert_eq!(status, GdkStatus::InvalidParameter);
    }

    #[test]
    fn wcsrchr_finds_the_last_occurrence_and_the_terminator() {
        let mut memory = Buffer(vec![0_u8; 0x40]);
        let text: Vec<u8> = "abcabc"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .chain([0, 0])
            .collect();
        memory.0[0x10..0x10 + text.len()].copy_from_slice(&text);
        let module = "VCRUNTIME140.dll";
        let (found, status) = call(&mut memory, module, "wcsrchr", &[0x10, u64::from(b'b')])
            .expect("call")
            .expect("implemented");
        assert!(status.is_success());
        assert_eq!(found, 0x10 + 4 * 2, "the second 'b', not the first");
        let (found, _) = call(&mut memory, module, "wcsrchr", &[0x10, 0])
            .expect("terminator")
            .expect("implemented");
        assert_eq!(found, 0x10 + 6 * 2);
        let (found, _) = call(&mut memory, module, "wcsrchr", &[0x10, u64::from(b'z')])
            .expect("missing")
            .expect("implemented");
        assert_eq!(found, 0, "an absent character reports NULL");
    }

    #[test]
    fn strcpy_copies_the_source_and_terminator_to_the_destination() {
        assert!(resolve_export("api-ms-win-crt-string-l1-1-0.dll", "strcpy"));
        assert_eq!(argument_count("strcpy"), Some(2));
        let mut memory = Buffer(vec![0_u8; 0x200]);
        memory.write(0x10, b"hello").expect("source");
        let (result, status) = call(
            &mut memory,
            "api-ms-win-crt-string-l1-1-0.dll",
            "strcpy",
            &[0x100, 0x10],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(result, 0x100);
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(&memory.0[0x100..0x106], b"hello\0");
    }

    #[test]
    fn strstr_returns_the_first_guest_substring_or_null() {
        assert!(resolve_export("VCRUNTIME140.dll", "strstr"));
        assert_eq!(argument_count("strstr"), Some(2));
        let mut memory = Buffer(vec![0_u8; 0x200]);
        memory.write(0x10, b"alpha beta alpha").expect("haystack");
        memory.write(0x30, b"beta").expect("needle");
        let call = |memory: &mut Buffer, needle: u64| {
            call(memory, "VCRUNTIME140.dll", "strstr", &[0x10, needle])
                .expect("call")
                .expect("implemented")
        };
        assert_eq!(call(&mut memory, 0x30).0, 0x16);
        memory.write(0x40, b"").expect("empty needle");
        assert_eq!(call(&mut memory, 0x40).0, 0x10);
        memory.write(0x50, b"missing").expect("missing needle");
        assert_eq!(call(&mut memory, 0x50).0, 0);
    }

    #[test]
    fn strrchr_returns_the_last_guest_byte_or_null() {
        assert!(resolve_export("VCRUNTIME140.dll", "strrchr"));
        assert_eq!(argument_count("strrchr"), Some(2));
        let mut memory = Buffer(vec![0_u8; 0x200]);
        memory.write(0x10, b"a/b/c").expect("source");
        let call = |memory: &mut Buffer, character: u64| {
            call(memory, "VCRUNTIME140.dll", "strrchr", &[0x10, character])
                .expect("call")
                .expect("implemented")
        };
        assert_eq!(call(&mut memory, u64::from(b'/')).0, 0x13);
        assert_eq!(call(&mut memory, u64::from(b'a')).0, 0x10);
        assert_eq!(call(&mut memory, 0).0, 0x15, "the terminator is found");
        assert_eq!(call(&mut memory, u64::from(b'z')).0, 0);
    }

    #[test]
    fn strchr_returns_the_first_guest_byte_or_null() {
        let mut memory = Buffer(vec![0; 0x40]);
        memory.0[0x10..0x18].copy_from_slice(b"ab\0cd\0\0\0");
        let (found, status) = call(
            &mut memory,
            "VCRUNTIME140.dll",
            "strchr",
            &[0x10, u64::from(b'b')],
        )
        .expect("found")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(found, 0x11);
        let (missing, _) = call(
            &mut memory,
            "VCRUNTIME140.dll",
            "strchr",
            &[0x10, u64::from(b'z')],
        )
        .expect("missing")
        .expect("implemented");
        assert_eq!(missing, 0, "an absent character reports NULL");
        let (terminator, _) = call(&mut memory, "VCRUNTIME140.dll", "strchr", &[0x10, 0])
            .expect("terminator")
            .expect("implemented");
        assert_eq!(terminator, 0x12, "the NUL terminator is a valid match");
    }

    #[test]
    fn strtok_s_handles_empty_and_delimiter_only_inputs() {
        let mut memory = Buffer(vec![0; 0x80]);
        memory.0[0x10..0x17].copy_from_slice(b",,,a,b\0");
        memory.0[0x20..0x22].copy_from_slice(b",\0");
        let (first, status) = call(
            &mut memory,
            "api-ms-win-crt-string-l1-1-0.dll",
            "strtok_s",
            &[0x10, 0x20, 0x30],
        )
        .expect("leading delimiters")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(first, 0x13);
        assert_eq!(&memory.0[0x30..0x38], &0x15_u64.to_le_bytes());
        let (second, _) = call(
            &mut memory,
            "api-ms-win-crt-string-l1-1-0.dll",
            "strtok_s",
            &[0, 0x20, 0x30],
        )
        .expect("second token")
        .expect("implemented");
        assert_eq!(second, 0x15);
        assert_eq!(
            &memory.0[0x30..0x38],
            &0_u64.to_le_bytes(),
            "the final token clears context"
        );
        memory.0[0x40..0x43].copy_from_slice(b",,\0");
        let (none, _) = call(
            &mut memory,
            "api-ms-win-crt-string-l1-1-0.dll",
            "strtok_s",
            &[0x40, 0x20, 0x30],
        )
        .expect("delimiter only")
        .expect("implemented");
        assert_eq!(none, 0, "a delimiter-only string has no token");
        let (invalid, status) = call(
            &mut memory,
            "api-ms-win-crt-string-l1-1-0.dll",
            "strtok_s",
            &[0x10, 0x20, 0],
        )
        .expect("null context")
        .expect("implemented");
        assert_eq!(invalid, 0);
        assert_eq!(status, GdkStatus::InvalidParameter);
    }

    #[test]
    fn strtok_s_splits_guest_strings_and_updates_context() {
        let mut memory = Buffer(vec![0; 0x40]);
        memory.0[0x10..0x19].copy_from_slice(b"a,b,c\0\0\0\0");
        memory.0[0x20..0x23].copy_from_slice(b",\0\0");
        let (first, status) = call(
            &mut memory,
            "api-ms-win-crt-string-l1-1-0.dll",
            "strtok_s",
            &[0x10, 0x20, 0x30],
        )
        .expect("first token")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(first, 0x10);
        assert_eq!(&memory.0[0x10..0x14], b"a\0b,");
        assert_eq!(&memory.0[0x30..0x38], &0x12_u64.to_le_bytes());
        let (second, status) = call(
            &mut memory,
            "api-ms-win-crt-string-l1-1-0.dll",
            "strtok_s",
            &[0, 0x20, 0x30],
        )
        .expect("second token")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(second, 0x12);
        assert_eq!(&memory.0[0x30..0x38], &0x14_u64.to_le_bytes());
    }

    #[test]
    fn startup_info_is_a_zeroed_structure_with_its_size() {
        let mut memory = Buffer(vec![0xaa; 0x80]);
        let (value, status) = call(
            &mut memory,
            "api-ms-win-core-processthreads-l1-1-0.dll",
            "GetStartupInfoW",
            &[0x10],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(value, 0);
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(&memory.0[0x10..0x14], &0x68_u32.to_le_bytes());
        assert!(memory.0[0x14..0x10 + STARTUPINFOW_BYTES]
            .iter()
            .all(|byte| *byte == 0));
        let (_, status) = call(
            &mut memory,
            "api-ms-win-core-processthreads-l1-1-0.dll",
            "GetStartupInfoW",
            &[0],
        )
        .expect("null")
        .expect("implemented");
        assert_eq!(status, GdkStatus::InvalidParameter);
    }

    #[test]
    fn an_unknown_export_stays_unimplemented() {
        let mut memory = Buffer(vec![0; 8]);
        assert!(call(
            &mut memory,
            "api-ms-win-core-sysinfo-l1-1-0.dll",
            "GetLocalTime",
            &[0]
        )
        .expect("call")
        .is_none());
        assert!(!resolve_export(
            "api-ms-win-core-sysinfo-l1-1-0.dll",
            "GetLocalTime"
        ));
    }

    #[test]
    fn crt_memory_primitives_are_bounded_and_overlap_safe() {
        let mut memory = Buffer(vec![0_u8; 0x80]);
        memory.0[0x10..0x18].copy_from_slice(b"ABCDEFGH");
        let module = "api-ms-win-crt-string-l1-1-0.dll";
        let (result, status) = call(&mut memory, module, "memset", &[0x20, 0xaa, 8])
            .expect("memset")
            .expect("implemented");
        assert_eq!(result, 0x20);
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(&memory.0[0x20..0x28], &[0xaa; 8]);
        call(&mut memory, module, "memcpy", &[0x20, 0x10, 8])
            .expect("memcpy")
            .expect("implemented");
        assert_eq!(&memory.0[0x20..0x28], b"ABCDEFGH");
        call(&mut memory, module, "memmove", &[0x11, 0x10, 8])
            .expect("memmove")
            .expect("implemented");
        assert_eq!(&memory.0[0x11..0x19], b"ABCDEFGH");
        let (equal, _) = call(&mut memory, module, "memcmp", &[0x11, 0x11, 8])
            .expect("memcmp")
            .expect("implemented");
        assert_eq!(equal, 0);
        let (_, refused) = call(&mut memory, module, "memset", &[0x20, 0, MAX_CRT_BLOCK + 1])
            .expect("oversized memset")
            .expect("implemented");
        assert!(!refused.is_success(), "oversized requests are refused");
    }

    #[test]
    fn rand_s_fills_the_destination_and_reports_a_null_as_einval() {
        let mut memory = Buffer(vec![0_u8; 0x20]);
        let module = "api-ms-win-crt-utility-l1-1-0.dll";
        let (first, status) = call(&mut memory, module, "rand_s", &[0x10])
            .expect("rand_s")
            .expect("implemented");
        assert_eq!(first, 0);
        assert_eq!(status, GdkStatus::Success);
        let (second, _) = call(&mut memory, module, "rand_s", &[0x14])
            .expect("rand_s")
            .expect("implemented");
        assert_eq!(second, 0);
        let first_value = u32::from_le_bytes(memory.0[0x10..0x14].try_into().expect("word"));
        let second_value = u32::from_le_bytes(memory.0[0x14..0x18].try_into().expect("word"));
        assert_ne!(
            first_value, second_value,
            "consecutive calls must not repeat a value"
        );
        let (refused, status) = call(&mut memory, module, "rand_s", &[0])
            .expect("null rand_s")
            .expect("implemented");
        assert_eq!(refused, u64::from(EINVAL));
        assert_eq!(status, GdkStatus::Success);
    }

    #[test]
    fn srand_and_rand_follow_the_msvc_ucrt_sequence() {
        let mut memory = Buffer(vec![0_u8; 0x20]);
        let module = "api-ms-win-crt-utility-l1-1-0.dll";
        let (_, status) = call(&mut memory, module, "srand", &[1])
            .expect("srand")
            .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        let mut values = Vec::new();
        for _ in 0..6 {
            let (value, status) = call(&mut memory, module, "rand", &[])
                .expect("rand")
                .expect("implemented");
            assert_eq!(status, GdkStatus::Success);
            values.push(value);
        }
        assert_eq!(values, [41, 18_467, 6_334, 26_500, 19_169, 15_724]);

        call(&mut memory, module, "srand", &[42])
            .expect("reseed")
            .expect("implemented");
        let (first, _) = call(&mut memory, module, "rand", &[])
            .expect("rand")
            .expect("implemented");
        call(&mut memory, module, "srand", &[42])
            .expect("reseed")
            .expect("implemented");
        let (repeat, _) = call(&mut memory, module, "rand", &[])
            .expect("rand")
            .expect("implemented");
        assert_eq!(first, repeat, "the generator is deterministic after srand");
    }

    #[test]
    fn rand_state_is_per_thread() {
        crt_srand(1);
        assert_eq!(crt_rand(), 41);
        let worker = std::thread::spawn(|| {
            crt_srand(1);
            (0..3).map(|_| crt_rand()).collect::<Vec<_>>()
        });
        assert_eq!(
            crt_rand(),
            18_467,
            "the worker must not advance this thread"
        );
        assert_eq!(worker.join().expect("worker"), [41, 18_467, 6_334]);
    }

    fn sprintf(format: &str, arguments: &[u64]) -> String {
        let mut memory = Buffer(vec![0_u8; 0x4000]);
        memory.write(0x10, format.as_bytes()).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        for (index, value) in arguments.iter().enumerate() {
            memory
                .write(0x200 + index as u64 * 8, &value.to_le_bytes())
                .expect("argument fits");
        }
        stdio_common_vsprintf(&mut memory, &[0, 0x1000, 0x1000, 0x10, 0, 0x200]).expect("printf");
        let end = memory.0[0x1000..]
            .iter()
            .position(|byte| *byte == 0)
            .expect("terminator");
        String::from_utf8(memory.0[0x1000..0x1000 + end].to_vec()).expect("utf-8")
    }

    fn write_wide(memory: &mut Buffer, address: u64, units: &[u16]) {
        let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
        memory.write(address, &bytes).expect("wide text fits");
        memory
            .write(address + bytes.len() as u64, &0_u16.to_le_bytes())
            .expect("wide nul");
    }

    fn read_wide(memory: &Buffer, address: u64) -> Vec<u16> {
        let mut units = Vec::new();
        let mut offset = 0_u64;
        loop {
            let at = address + offset;
            let mut bytes = [0_u8; 2];
            memory.read(at, &mut bytes).expect("wide read");
            let unit = u16::from_le_bytes(bytes);
            if unit == 0 {
                return units;
            }
            units.push(unit);
            offset += 2;
        }
    }

    fn wide_call(
        format: &[u16],
        arguments: &[u64],
        capacity: usize,
    ) -> Result<(u64, Vec<u16>), GdkError> {
        let mut memory = Buffer(vec![0_u8; 0x40000]);
        write_wide(&mut memory, 0x10, format);
        for (index, value) in arguments.iter().enumerate() {
            memory
                .write(0x400 + index as u64 * 8, &value.to_le_bytes())
                .expect("argument fits");
        }
        let written =
            stdio_common_vswprintf_s(&mut memory, &[0, 0x10000, capacity as u64, 0x10, 0, 0x400])?;
        Ok((written, read_wide(&memory, 0x10000)))
    }

    #[test]
    fn wide_printf_formats_wide_strings_and_numeric_fields() {
        let format = "hi %s %d".encode_utf16().collect::<Vec<_>>();
        let mut memory = Buffer(vec![0_u8; 0x40000]);
        write_wide(&mut memory, 0x10, &format);
        write_wide(
            &mut memory,
            0x900,
            &"wörld😀".encode_utf16().collect::<Vec<_>>(),
        );
        memory
            .write(0x400, &0x900_u64.to_le_bytes())
            .expect("pointer");
        memory.write(0x408, &42_u64.to_le_bytes()).expect("value");
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x10000, 0x8000, 0x10, 0, 0x400])
            .expect("wide printf");
        assert_eq!(
            written,
            13,
            "actual output: {:?}",
            String::from_utf16_lossy(&read_wide(&memory, 0x10000))
        );
        assert_eq!(
            String::from_utf16_lossy(&read_wide(&memory, 0x10000)),
            "hi wörld😀 42"
        );
    }

    #[test]
    fn wide_printf_distinguishes_wide_and_narrow_string_and_char_conversions() {
        let format = "%hs %S %ls %c%hc%lc".encode_utf16().collect::<Vec<_>>();
        let mut memory = Buffer(vec![0_u8; 0x40000]);
        write_wide(&mut memory, 0x10, &format);
        memory.write(0x900, b"ab\0").expect("narrow string");
        memory.write(0x910, b"cd\0").expect("narrow string");
        write_wide(&mut memory, 0x920, &[0x0065, 0x0066]);
        for (index, value) in [0x900_u64, 0x910, 0x920, 0x263A, 0x41, 0x263B]
            .iter()
            .enumerate()
        {
            memory
                .write(0x400 + index as u64 * 8, &value.to_le_bytes())
                .expect("argument");
        }
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x10000, 0x8000, 0x10, 0, 0x400])
            .expect("wide strings and chars");
        assert_eq!(written, 12);
        assert_eq!(
            String::from_utf16_lossy(&read_wide(&memory, 0x10000)),
            "ab cd ef ☺A☻"
        );
    }

    #[test]
    fn wide_printf_applies_width_precision_and_zero_padding() {
        let format = "%5.2s|%05d|%.5d|%08.5d|%+d"
            .encode_utf16()
            .collect::<Vec<_>>();
        let args = [0x900_u64, 42, 42, 42, 42];
        let mut memory = Buffer(vec![0_u8; 0x40000]);
        write_wide(&mut memory, 0x10, &format);
        write_wide(
            &mut memory,
            0x900,
            &"abcde".encode_utf16().collect::<Vec<_>>(),
        );
        for (index, value) in args.iter().enumerate() {
            memory
                .write(0x400 + index as u64 * 8, &value.to_le_bytes())
                .expect("argument");
        }
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x10000, 0x8000, 0x10, 0, 0x400])
            .expect("padded fields");
        assert_eq!(written, 30);
        assert_eq!(
            String::from_utf16_lossy(&read_wide(&memory, 0x10000)),
            "   ab|00042|00042|   00042|+42"
        );
    }

    #[test]
    fn wide_printf_uses_ucrt_integer_precision_and_alternate_forms() {
        let format = "%#o|%o|%.0o|%#.0o|%#x|%#.0x|%.0d|%+.0d|% .0d"
            .encode_utf16()
            .collect::<Vec<_>>();
        let args = [0_u64; 9];
        let (written, units) = wide_call(&format, &args, 0x100).expect("integer forms");
        let expected = "0|0||0|0|||+| ";
        assert_eq!(
            written,
            expected.encode_utf16().count() as u64,
            "actual: {:?}",
            String::from_utf16_lossy(&units)
        );
        assert_eq!(String::from_utf16_lossy(&units), expected);
    }

    #[test]
    fn wide_printf_formats_pointers_as_ucrt_pointer_width_hex() {
        let format = "%p|%20p|%-20p|%.3p|%#p|%020p"
            .encode_utf16()
            .collect::<Vec<_>>();
        let pointer = 0x141d8e4f5_u64;
        let args = [pointer; 6];
        let (written, units) = wide_call(&format, &args, 0x400).expect("pointer forms");
        let digits = "0000000141d8e4f5";
        let expected = format!("{digits}|    {digits}|{digits}    |{digits}|{digits}|    {digits}");
        assert_eq!(written, expected.encode_utf16().count() as u64);
        assert_eq!(String::from_utf16_lossy(&units), expected);
    }

    #[test]
    fn wide_printf_applies_float_flags_zero_padding_and_hex_float() {
        let format = "%08.2f|% 8.2f|%#.0f|%#.0e|%a|%.3a|%A"
            .encode_utf16()
            .collect::<Vec<_>>();
        let args = [
            std::f64::consts::PI.to_bits(),
            std::f64::consts::PI.to_bits(),
            1.0_f64.to_bits(),
            1.0_f64.to_bits(),
            1.5_f64.to_bits(),
            1.5_f64.to_bits(),
            1.5_f64.to_bits(),
        ];
        let (written, units) = wide_call(&format, &args, 0x400).expect("float forms");
        let expected =
            "00003.14|    3.14|1.|1.e+00|0x1.8000000000000p+0|0x1.800p+0|0X1.8000000000000P+0";
        assert_eq!(written, expected.encode_utf16().count() as u64);
        assert_eq!(String::from_utf16_lossy(&units), expected);
    }

    #[test]
    fn wide_printf_handles_hex_float_zero_and_precision_zero() {
        let format = "%a|%.0a|%#.0a|%a".encode_utf16().collect::<Vec<_>>();
        let args = [
            0_u64,
            1.5_f64.to_bits(),
            1.5_f64.to_bits(),
            f64::from_bits(1).to_bits(),
        ];
        let (written, units) = wide_call(&format, &args, 0x200).expect("hex float edges");
        let expected = "0x0.0000000000000p+0|0x2p+0|0x2.p+0|0x0.0000000000001p-1022";
        assert_eq!(written, expected.encode_utf16().count() as u64);
        assert_eq!(String::from_utf16_lossy(&units), expected);
    }

    #[test]
    fn wide_printf_truncates_wide_strings_by_code_units() {
        let format = "%.1s|%.2s".encode_utf16().collect::<Vec<_>>();
        let string = "😀".encode_utf16().collect::<Vec<_>>();
        let mut memory = Buffer(vec![0_u8; 0x40000]);
        write_wide(&mut memory, 0x10, &format);
        write_wide(&mut memory, 0x900, &string);
        memory
            .write(0x400, &0x900_u64.to_le_bytes())
            .expect("pointer");
        memory
            .write(0x408, &0x900_u64.to_le_bytes())
            .expect("pointer");
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x10000, 0x100, 0x10, 0, 0x400])
            .expect("wide precision");
        assert_eq!(written, 4);
        assert_eq!(
            read_wide(&memory, 0x10000),
            vec![0xD83D, u16::from(b'|'), 0xD83D, 0xDE00]
        );
    }

    #[test]
    fn wide_printf_maps_narrow_string_bytes_in_the_c_locale() {
        let format = "%hs".encode_utf16().collect::<Vec<_>>();
        let mut memory = Buffer(vec![0_u8; 0x40000]);
        write_wide(&mut memory, 0x10, &format);
        memory.write(0x900, &[0xE9, 0]).expect("narrow byte");
        memory
            .write(0x400, &0x900_u64.to_le_bytes())
            .expect("pointer");
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x10000, 0x100, 0x10, 0, 0x400])
            .expect("narrow string");
        assert_eq!(written, 1);
        assert_eq!(read_wide(&memory, 0x10000), vec![0x00E9]);
    }

    #[test]
    fn wide_printf_formats_nonfinite_values_with_c99_spelling() {
        let format = "%f|%F|%e|%g".encode_utf16().collect::<Vec<_>>();
        let args = [
            f64::INFINITY.to_bits(),
            f64::INFINITY.to_bits(),
            f64::NEG_INFINITY.to_bits(),
            f64::NAN.to_bits(),
        ];
        let (written, units) = wide_call(&format, &args, 0x100).expect("nonfinite");
        let expected = "inf|INF|-inf|nan";
        assert_eq!(written, expected.encode_utf16().count() as u64);
        assert_eq!(String::from_utf16_lossy(&units), expected);
    }

    #[test]
    fn wide_printf_applies_sign_flags_to_nan() {
        let format = "%f|%+f|% f|%e".encode_utf16().collect::<Vec<_>>();
        let args = [
            f64::NAN.to_bits(),
            f64::NAN.to_bits(),
            f64::NAN.to_bits(),
            (-f64::NAN).to_bits(),
        ];
        let (_, units) = wide_call(&format, &args, 0x100).expect("signed nan");
        assert_eq!(String::from_utf16_lossy(&units), "nan|+nan| nan|-nan");
    }

    #[test]
    fn wide_printf_distinguishes_signaling_nan_spelling() {
        let format = "%f|%F".encode_utf16().collect::<Vec<_>>();
        let signaling = f64::from_bits(0x7FF0_0000_0000_0001).to_bits();
        let args = [signaling, signaling];
        let (_, units) = wide_call(&format, &args, 0x100).expect("signaling nan");
        assert_eq!(String::from_utf16_lossy(&units), "nan(snan)|NAN(SNAN)");
    }

    #[test]
    fn wide_printf_uses_c_style_exponents_and_general_format() {
        let format = "%e|%E|%g|%G|%g".encode_utf16().collect::<Vec<_>>();
        let args = [
            1234.5_f64.to_bits(),
            1234.5_f64.to_bits(),
            1_234_567.0_f64.to_bits(),
            0.000_012_34_f64.to_bits(),
            100_000.0_f64.to_bits(),
        ];
        let (written, units) = wide_call(&format, &args, 0x8000).expect("floats");
        assert_eq!(written, 54);
        assert_eq!(
            String::from_utf16_lossy(&units),
            "1.234500e+03|1.234500E+03|1.23457e+06|1.234E-05|100000"
        );
    }

    #[test]
    fn secure_wide_printf_refuses_percent_n_by_default() {
        let format = "ab%n".encode_utf16().collect::<Vec<_>>();
        let mut memory = Buffer(vec![0_u8; 0x40000]);
        write_wide(&mut memory, 0x10, &format);
        memory
            .write(0x400, &0x900_u64.to_le_bytes())
            .expect("pointer");
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x10000, 0x8000, 0x10, 0, 0x400])
            .expect("percent n");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(
            memory.0[0x10000..0x10002],
            [0, 0],
            "the secure formatter clears the destination"
        );
        assert_eq!(
            i32::from_le_bytes(memory.0[0x900..0x904].try_into().expect("count")),
            0,
            "nothing is written through %n"
        );
    }

    #[test]
    fn secure_wide_printf_refuses_truncation_and_invalid_destinations() {
        let format = "abc".encode_utf16().collect::<Vec<_>>();
        let (written, units) = wide_call(&format, &[], 3).expect("too small");
        assert_eq!(written, u64::from(u32::MAX));
        assert!(units.is_empty(), "a refused buffer starts with a wide NUL");

        let (written, units) = wide_call(&format, &[], 4).expect("exact fit");
        assert_eq!(written, 3);
        assert_eq!(String::from_utf16_lossy(&units), "abc");

        let mut memory = Buffer(vec![0_u8; 0x400]);
        let written =
            stdio_common_vswprintf_s(&mut memory, &[0, 0, 1, 0x10, 0, 0x200]).expect("null buffer");
        assert_eq!(written, u64::from(u32::MAX));
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x100, 1, 0, 0, 0x200])
            .expect("null format");
        assert_eq!(written, u64::from(u32::MAX));
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x100, 0, 0x10, 0, 0x200])
            .expect("zero capacity");
        assert_eq!(written, u64::from(u32::MAX));

        let mut memory = Buffer(vec![0_u8; 0x2000]);
        write_wide(&mut memory, 0x10, &"%q".encode_utf16().collect::<Vec<_>>());
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x1000, 0x100, 0x10, 0, 0x200])
            .expect("invalid conversion");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(memory.0[0x1000..0x1002], [0, 0]);

        let mut memory = Buffer(vec![0_u8; 0x2000]);
        write_wide(
            &mut memory,
            0x10,
            &"abc%".encode_utf16().collect::<Vec<_>>(),
        );
        let written = stdio_common_vswprintf_s(&mut memory, &[0, 0x1000, 0x100, 0x10, 0, 0x200])
            .expect("trailing percent");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(memory.0[0x1000..0x1002], [0, 0]);
    }

    #[test]
    fn wide_printf_honors_standard_rounding_option_for_hex_float_ties() {
        let format = "%.1a".encode_utf16().collect::<Vec<_>>();
        let value = f64::from_bits(0x3FF8_8000_0000_0000).to_bits();
        let mut memory = Buffer(vec![0_u8; 0x40000]);
        write_wide(&mut memory, 0x10, &format);
        memory.write(0x400, &value.to_le_bytes()).expect("argument");
        stdio_common_vswprintf_s(&mut memory, &[0, 0x10000, 0x100, 0x10, 0, 0x400])
            .expect("legacy rounding");
        assert_eq!(
            String::from_utf16_lossy(&read_wide(&memory, 0x10000)),
            "0x1.9p+0"
        );
        stdio_common_vswprintf_s(&mut memory, &[1 << 5, 0x10000, 0x100, 0x10, 0, 0x400])
            .expect("standard rounding");
        assert_eq!(
            String::from_utf16_lossy(&read_wide(&memory, 0x10000)),
            "0x1.8p+0"
        );
    }

    #[test]
    fn wide_printf_preserves_non_ascii_format_units_and_null_strings() {
        let format = "π=%s".encode_utf16().collect::<Vec<_>>();
        let (written, units) = wide_call(&format, &[0], 0x100).expect("null string");
        assert_eq!(written, 8);
        assert_eq!(String::from_utf16_lossy(&units), "π=(null)");
        assert_eq!(
            units[0], 0x03C0,
            "a non-ASCII format unit is copied unchanged"
        );
    }

    #[test]
    fn secure_wide_printf_is_a_resolved_six_argument_import() {
        assert!(resolve_export(
            "api-ms-win-crt-stdio-l1-1-0.dll",
            "__stdio_common_vswprintf_s"
        ));
        assert_eq!(argument_count("__stdio_common_vswprintf_s"), Some(6));
        let mut memory = Buffer(vec![0_u8; 0x2000]);
        write_wide(&mut memory, 0x10, &"ok".encode_utf16().collect::<Vec<_>>());
        let (written, status) = call(
            &mut memory,
            "api-ms-win-crt-stdio-l1-1-0.dll",
            "__stdio_common_vswprintf_s",
            &[0, 0x1000, 8, 0x10, 0, 0x200],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(written, 2);
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(String::from_utf16_lossy(&read_wide(&memory, 0x1000)), "ok");
    }

    #[test]
    fn invalid_parameter_handler_registration_returns_the_previous_handler() {
        assert_eq!(PURECALL_HANDLER.swap(0, Ordering::Relaxed), 0);
        let mut memory = Buffer(vec![0_u8; 0x100]);
        let (previous, status) = call(
            &mut memory,
            "vcruntime140.dll",
            "_set_purecall_handler",
            &[0x1234],
        )
        .expect("purecall")
        .expect("implemented");
        assert_eq!(previous, 0);
        assert_eq!(status, GdkStatus::Success);
        let (previous, _) = call(
            &mut memory,
            "vcruntime140.dll",
            "_set_purecall_handler",
            &[0x5678],
        )
        .expect("purecall replacement")
        .expect("implemented");
        assert_eq!(previous, 0x1234);
        PURECALL_HANDLER.store(0, Ordering::Relaxed);
        assert_eq!(INVALID_PARAMETER_HANDLER.swap(0, Ordering::Relaxed), 0);
        let mut memory = Buffer(vec![0_u8; 0x100]);
        let (previous, status) = call(
            &mut memory,
            "api-ms-win-crt-runtime-l1-1-0.dll",
            "_set_invalid_parameter_handler",
            &[0x1234],
        )
        .expect("call")
        .expect("implemented");
        assert_eq!(previous, 0);
        assert_eq!(status, GdkStatus::Success);
        let (previous, _) = call(
            &mut memory,
            "api-ms-win-crt-runtime-l1-1-0.dll",
            "_set_invalid_parameter_handler",
            &[0x5678],
        )
        .expect("second call")
        .expect("implemented");
        assert_eq!(previous, 0x1234, "the old handler is returned");
        assert_eq!(INVALID_PARAMETER_HANDLER.load(Ordering::Relaxed), 0x5678);
        INVALID_PARAMETER_HANDLER.store(0, Ordering::Relaxed);
    }

    #[test]
    fn narrow_printf_reads_options_from_the_first_argument() {
        let mut memory = Buffer(vec![0_u8; 0x2000]);
        let format = b"%d";
        memory.write(0x10, format).expect("format");
        memory.write(0x12, &[0]).expect("nul");
        memory.write(0x200, &42_u64.to_le_bytes()).expect("value");
        // Standard snprintf behavior (0x2) belongs in argument 0. Putting the locale pointer in
        // argument 4 used to mask it, so a real call always took the options-0 path.
        let written = stdio_common_vsprintf(&mut memory, &[2, 0x1000, 1, 0x10, 0, 0x200])
            .expect("standard options");
        assert_eq!(written, 2);
        assert_eq!(memory.0[0x1000], 0);
    }

    #[test]
    fn printf_rejects_oversized_width_and_precision_before_allocating() {
        let mut memory = Buffer(vec![0_u8; 0x4000]);
        let format = b"%2147483647d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        let error = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 1, 0x10, 0, 0x200])
            .expect_err("oversized literal width");
        assert!(matches!(error, GdkError::InvalidParameter(_)), "{error:?}");

        let format = b"%*d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x200, &(i32::MAX as u64).to_le_bytes())
            .expect("argument");
        let error = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 1, 0x10, 0, 0x200])
            .expect_err("oversized star width");
        assert!(matches!(error, GdkError::InvalidParameter(_)), "{error:?}");

        let format = b"%.*f";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x200, &(i32::MAX as u64).to_le_bytes())
            .expect("argument");
        memory
            .write(0x208, &0.0_f64.to_bits().to_le_bytes())
            .expect("value");
        let error = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 1, 0x10, 0, 0x200])
            .expect_err("oversized star precision");
        assert!(matches!(error, GdkError::InvalidParameter(_)), "{error:?}");
    }

    #[test]
    fn printf_with_one_byte_capacity_still_writes_only_a_terminator() {
        let mut memory = Buffer(vec![0_u8; 0x4000]);
        let format = b"%2147483647d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        let error = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 1, 0x10, 0, 0x200])
            .expect_err("oversized field is rejected even with a one-byte buffer");
        assert!(matches!(error, GdkError::InvalidParameter(_)), "{error:?}");

        let format = b"%d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x200, &42_u64.to_le_bytes())
            .expect("argument");
        let written = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 1, 0x10, 0, 0x200])
            .expect("small format");
        assert_eq!(written, u64::from(u32::MAX - 1), "options-0 overflow is -2");
        assert_eq!(memory.0[0x1000], 0);
    }

    #[test]
    fn printf_zero_capacity_returns_the_mode_specific_result() {
        let mut memory = Buffer(vec![0xAA_u8; 0x4000]);
        let format = b"%d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x200, &42_u64.to_le_bytes())
            .expect("argument");

        // Internal options 0: no destination and a non-empty format is an error.
        let written = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 0, 0x10, 0, 0x200])
            .expect("zero capacity");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(memory.0[0x1000], 0xAA, "capacity zero must not write");

        // Standard snprintf (flag 0x2) still reports the required length.
        let written = stdio_common_vsprintf(&mut memory, &[2, 0x1000, 0, 0x10, 0, 0x200])
            .expect("standard zero capacity");
        assert_eq!(written, 2);
        assert_eq!(memory.0[0x1000], 0xAA, "capacity zero must not write");

        // Legacy _snprintf (flag 0x1) returns -1 for a non-empty format.
        let written = stdio_common_vsprintf(&mut memory, &[1, 0x1000, 0, 0x10, 0, 0x200])
            .expect("legacy zero capacity");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(memory.0[0x1000], 0xAA, "capacity zero must not write");
    }

    #[test]
    fn printf_distinguishes_standard_truncation_from_legacy_truncation() {
        let mut memory = Buffer(vec![0_u8; 0x4000]);
        let format = b"%d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x200, &42_u64.to_le_bytes())
            .expect("argument");

        // Standard: return the required length and always terminate.
        let written = stdio_common_vsprintf(&mut memory, &[2, 0x1000, 1, 0x10, 0, 0x200])
            .expect("standard truncation");
        assert_eq!(written, 2);
        assert_eq!(memory.0[0x1000], 0);

        // Legacy: fill the buffer without a terminator and return -1.
        let written = stdio_common_vsprintf(&mut memory, &[1, 0x1000, 1, 0x10, 0, 0x200])
            .expect("legacy truncation");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(memory.0[0x1000], b'4');
    }

    #[test]
    fn printf_stops_a_full_legacy_buffer_before_later_n_and_arguments() {
        // The `%n` argument slot lies past the end of guest memory. "abcd" fills the legacy
        // destination exactly, so the store is skipped (proving no read) while the result stays a
        // success: skipping a conversion that writes no destination bytes is not truncation.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"abcd%n";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        let written = stdio_common_vsprintf(&mut memory, &[1, 0x1000, 4, 0x10, 0, 0x2000])
            .expect("exact fit stops before %n");
        assert_eq!(written, 4, "an exact fit is not a truncation");
        assert_eq!(&memory.0[0x1000..0x1004], b"abcd");
        assert_eq!(memory.0[0x1004], 0xAA, "an exact fit is not terminated");

        // A conversion that overflows the destination also stops the engine: `%n` after it is
        // neither read nor stored.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"%d%n";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x200, &123_456_u64.to_le_bytes())
            .expect("value");
        memory
            .write(0x208, &0x1800_u64.to_le_bytes())
            .expect("count pointer");
        let written = stdio_common_vsprintf(&mut memory, &[1, 0x1000, 4, 0x10, 0, 0x200])
            .expect("overflowing conversion stops before %n");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(&memory.0[0x1000..0x1004], b"1234");
        assert_eq!(memory.0[0x1800], 0xAA, "%n must not store after truncation");

        // An ordinary conversion after the truncation point is skipped too: the `va_list` ends
        // after the first slot, so reading the second `%d` argument would fail the call.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"%d%d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x1FF8, &123_456_u64.to_le_bytes())
            .expect("first value");
        let written = stdio_common_vsprintf(&mut memory, &[1, 0x1000, 4, 0x10, 0, 0x1FF8])
            .expect("second argument is not read after truncation");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(&memory.0[0x1000..0x1004], b"1234");

        // The `*` width of a later conversion is not read either: the next `va_list` slot is the
        // width argument and lies past the end of guest memory.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"%d%*d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x1FF8, &123_456_u64.to_le_bytes())
            .expect("first value");
        let written = stdio_common_vsprintf(&mut memory, &[1, 0x1000, 4, 0x10, 0, 0x1FF8])
            .expect("width argument is not read after truncation");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(&memory.0[0x1000..0x1004], b"1234");

        // A stopped engine does not inspect a later field's bound, so an oversized literal width
        // after the stop reports the truncation result instead of a field error.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"abcd%9999d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        let written = stdio_common_vsprintf(&mut memory, &[1, 0x1000, 4, 0x10, 0, 0x2000])
            .expect("stopped engine does not reject a later field");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(&memory.0[0x1000..0x1004], b"abcd");

        // A later `%s` argument is not read either. Its text could only be known to be empty by
        // reading it, so the documented rule counts it as truncation.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"abcd%s";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        let written = stdio_common_vsprintf(&mut memory, &[1, 0x1000, 4, 0x10, 0, 0x2000])
            .expect("string argument is not read after truncation");
        assert_eq!(written, u64::from(u32::MAX));
        assert_eq!(&memory.0[0x1000..0x1004], b"abcd");
    }

    #[test]
    fn ctype_helpers_follow_ascii_and_preserve_eof() {
        for function in ["isspace", "isalpha", "isdigit", "toupper", "tolower"] {
            assert!(resolve_export("api-ms-win-crt-string-l1-1-0.dll", function));
            assert_eq!(argument_count(function), Some(1));
        }
        let mut memory = Buffer(vec![0_u8; 0x100]);
        let call = |memory: &mut Buffer, function: &str, value: u64| {
            call(
                memory,
                "api-ms-win-crt-string-l1-1-0.dll",
                function,
                &[value],
            )
            .expect("call")
            .expect("implemented")
            .0
        };
        assert_eq!(call(&mut memory, "isspace", u64::from(b' ')), 1);
        assert_eq!(call(&mut memory, "isspace", u64::from(b'x')), 0);
        assert_eq!(call(&mut memory, "isalpha", u64::from(b'x')), 1);
        assert_eq!(call(&mut memory, "isdigit", u64::from(b'7')), 1);
        assert_eq!(
            call(&mut memory, "toupper", u64::from(b'q')),
            u64::from(b'Q')
        );
        assert_eq!(
            call(&mut memory, "tolower", u64::from(b'Q')),
            u64::from(b'q')
        );
        assert_eq!(
            call(&mut memory, "toupper", u64::from(u32::MAX)),
            u64::from(u32::MAX),
            "EOF is returned unchanged"
        );
    }

    #[test]
    fn vsscanf_assigns_strings_integers_hex_and_characters() {
        assert!(resolve_export(
            "api-ms-win-crt-stdio-l1-1-0.dll",
            "__stdio_common_vsscanf"
        ));
        assert_eq!(argument_count("__stdio_common_vsscanf"), Some(6));
        let mut memory = Buffer(vec![0_u8; 0x800]);
        memory.write(0x100, b"hello 42 2a Z").expect("input");
        memory.write(0x200, b"%s %d %x %c").expect("format");
        for (index, destination) in [0x400_u64, 0x410, 0x414, 0x418].iter().enumerate() {
            memory
                .write(0x300 + index as u64 * 8, &destination.to_le_bytes())
                .expect("argument pointer");
        }
        let (assigned, status) = call(
            &mut memory,
            "api-ms-win-crt-stdio-l1-1-0.dll",
            "__stdio_common_vsscanf",
            &[2, 0x100, u64::MAX, 0x200, 0, 0x300],
        )
        .expect("scan")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(assigned, 4);
        assert_eq!(&memory.0[0x400..0x406], b"hello\0");
        assert_eq!(
            i32::from_le_bytes(memory.0[0x410..0x414].try_into().unwrap()),
            42
        );
        assert_eq!(
            u32::from_le_bytes(memory.0[0x414..0x418].try_into().unwrap()),
            0x2a
        );
        assert_eq!(memory.0[0x418], b'Z');
    }

    #[test]
    fn vsscanf_handles_hex_prefixes_pointer_width_and_lf_double() {
        let mut memory = Buffer(vec![0_u8; 0x800]);
        memory.write(0x100, b"0x2a 3.5 0x1234").expect("input");
        memory.write(0x200, b"%x %lf %p").expect("format");
        for (index, destination) in [0x500_u64, 0x508, 0x510].iter().enumerate() {
            memory
                .write(0x300 + index as u64 * 8, &destination.to_le_bytes())
                .expect("argument pointer");
        }
        let (assigned, status) = call(
            &mut memory,
            "api-ms-win-crt-stdio-l1-1-0.dll",
            "__stdio_common_vsscanf",
            &[2, 0x100, u64::MAX, 0x200, 0, 0x300],
        )
        .expect("scan")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(assigned, 3);
        assert_eq!(
            u32::from_le_bytes(memory.0[0x500..0x504].try_into().unwrap()),
            0x2a
        );
        assert_eq!(
            f64::from_le_bytes(memory.0[0x508..0x510].try_into().unwrap()),
            3.5
        );
        assert_eq!(
            u64::from_le_bytes(memory.0[0x510..0x518].try_into().unwrap()),
            0x1234
        );
    }

    #[test]
    fn vsscanf_consumes_valid_numeric_prefixes_and_octal_i() {
        let mut memory = Buffer(vec![0_u8; 0x800]);
        memory.write(0x100, b"42x 08").expect("input");
        memory.write(0x200, b"%d %*c %i").expect("format");
        for (index, destination) in [0x500_u64, 0x504].iter().enumerate() {
            memory
                .write(0x300 + index as u64 * 8, &destination.to_le_bytes())
                .expect("argument pointer");
        }
        let (assigned, status) = call(
            &mut memory,
            "api-ms-win-crt-stdio-l1-1-0.dll",
            "__stdio_common_vsscanf",
            &[2, 0x100, u64::MAX, 0x200, 0, 0x300],
        )
        .expect("scan")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(assigned, 2);
        assert_eq!(
            i32::from_le_bytes(memory.0[0x500..0x504].try_into().unwrap()),
            42
        );
        assert_eq!(
            i32::from_le_bytes(memory.0[0x504..0x508].try_into().unwrap()),
            0
        );
    }

    #[test]
    fn vsscanf_reads_the_real_version_number_token() {
        let mut memory = Buffer(vec![0_u8; 0x400]);
        memory.write(0x100, b"[VERSION_NUMBER]").expect("input");
        memory.write(0x200, b"%s").expect("format");
        memory
            .write(0x300, &0x380_u64.to_le_bytes())
            .expect("argument pointer");
        let (assigned, status) = call(
            &mut memory,
            "api-ms-win-crt-stdio-l1-1-0.dll",
            "__stdio_common_vsscanf",
            &[2, 0x100, u64::MAX, 0x200, 0, 0x300],
        )
        .expect("scan")
        .expect("implemented");
        assert_eq!(status, GdkStatus::Success);
        assert_eq!(assigned, 1);
        assert_eq!(&memory.0[0x380..0x391], b"[VERSION_NUMBER]\0");
    }

    #[test]
    fn printf_n_writes_the_count_without_padding_text() {
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"%5n%-5n%05n";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        for (index, pointer) in [0x1800_u64, 0x1810, 0x1820].iter().enumerate() {
            memory
                .write(0x200 + index as u64 * 8, &pointer.to_le_bytes())
                .expect("pointer");
        }
        let written = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 0x1000, 0x10, 0, 0x200])
            .expect("percent n");
        assert_eq!(written, 0, "%n produces no destination text");
        assert_eq!(memory.0[0x1000], 0, "the destination stays empty");
        for pointer in [0x1800_usize, 0x1810, 0x1820] {
            let count =
                u32::from_le_bytes(memory.0[pointer..pointer + 4].try_into().expect("count"));
            assert_eq!(count, 0, "%n stores the produced byte count");
        }
    }

    #[test]
    fn printf_stops_a_full_options_zero_buffer_before_later_n_and_arguments() {
        // Options 0 keeps one byte for the terminator, so a four-byte destination stops after
        // three bytes. Both later argument slots are past the end of guest memory.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"abc%n%d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        let written = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 4, 0x10, 0, 0x2000])
            .expect("options-0 truncation stops before %n");
        assert_eq!(written, u64::from(u32::MAX - 1), "options-0 overflow is -2");
        assert_eq!(&memory.0[0x1000..0x1004], b"abc\0");
        assert_eq!(
            memory.0[0x1004], 0xAA,
            "only capacity - 1 bytes and the terminator are written"
        );

        // Filling the destination exactly and then meeting a skipped `%n` is still a success: the
        // store writes no destination bytes, so nothing was lost.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"abc%n";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        let written = stdio_common_vsprintf(&mut memory, &[0, 0x1000, 4, 0x10, 0, 0x2000])
            .expect("exact fit stops before %n");
        assert_eq!(written, 3, "an exact fit is not an overflow");
        assert_eq!(&memory.0[0x1000..0x1004], b"abc\0");
    }

    #[test]
    fn printf_standard_truncation_still_formats_and_stores_the_count() {
        // Standard snprintf reports the untruncated length, so it keeps formatting after the
        // destination is full and `%n` records the full count.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"abcdef%n";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        memory
            .write(0x200, &0x1800_u64.to_le_bytes())
            .expect("count pointer");
        let written = stdio_common_vsprintf(&mut memory, &[2, 0x1000, 4, 0x10, 0, 0x200])
            .expect("standard truncation");
        assert_eq!(
            written, 6,
            "standard snprintf reports the untruncated length"
        );
        assert_eq!(&memory.0[0x1000..0x1004], b"abc\0");
        let count = u32::from_le_bytes(memory.0[0x1800..0x1804].try_into().expect("count"));
        assert_eq!(
            count, 6,
            "%n records the length that would have been written"
        );

        // The standard form must still read later arguments to measure them, so a missing one is
        // a guest-memory error rather than a silent short result.
        let mut memory = Buffer(vec![0xAA_u8; 0x2000]);
        let format = b"abcdef%d";
        memory.write(0x10, format).expect("format fits");
        memory.write(0x10 + format.len() as u64, &[0]).expect("nul");
        let error = stdio_common_vsprintf(&mut memory, &[2, 0x1000, 4, 0x10, 0, 0x2000])
            .expect_err("standard mode still reads later arguments");
        assert!(matches!(error, GdkError::GuestMemory(_, 8)), "{error:?}");
    }

    #[test]
    fn peek_message_reports_an_empty_virtual_queue() {
        let module = "ext-ms-win-rtcore-ntuser-message-ansi-l1-1-0.dll";
        assert!(resolve_export(module, "PeekMessageA"));
        assert!(resolve_export(module, "PeekMessageW"));
        assert_eq!(argument_count("PeekMessageA"), Some(5));
        assert_eq!(argument_count("PeekMessageW"), Some(5));
        let mut memory = Buffer(vec![0xAA_u8; 0x100]);
        let (result, status) = call(&mut memory, module, "PeekMessageA", &[0x40, 0, 0, 0, 1])
            .expect("PeekMessageA")
            .expect("implemented");
        assert_eq!(result, 0, "empty queue reports no message");
        assert_eq!(status, GdkStatus::Success);
        assert!(
            memory.0[0x40..0x40 + 48].iter().all(|byte| *byte == 0xAA),
            "MSG output must stay untouched when PeekMessage returns FALSE"
        );
    }

    #[test]
    fn printf_handles_sign_padding_star_width_and_integer_lengths() {
        assert_eq!(sprintf("%d", &[(-42_i64) as u64]), "-42");
        assert_eq!(sprintf("%05d", &[(-42_i64) as u64]), "-0042");
        assert_eq!(sprintf("%*d", &[5, 42]), "   42");
        assert_eq!(sprintf("%*d", &[(-5_i64) as u64, 42]), "42   ");
        assert_eq!(sprintf("%zu", &[0x1_0000_0000]), "4294967296");
        assert_eq!(sprintf("%I64d", &[u64::MAX]), "-1");
        assert_eq!(sprintf("%hhd", &[0x1234]), "52");
        assert_eq!(sprintf("%hd", &[0x12345]), "9029");
        assert_eq!(sprintf("%ld", &[0x1_0000_0000]), "0");
        assert_eq!(sprintf("%.5d", &[42]), "00042");
        assert_eq!(sprintf("%.5x", &[42]), "0002a");
        assert_eq!(sprintf("%e", &[1234.5_f64.to_bits()]), "1.234500e+03");
        assert_eq!(sprintf("%g", &[1_234_567.0_f64.to_bits()]), "1.23457e+06");
        assert_eq!(sprintf("%g", &[100_000.0_f64.to_bits()]), "100000");
        // The 0 flag is ignored for an integer conversion that has a precision.
        assert_eq!(sprintf("%08.5d", &[42]), "   00042");
    }
}
