//! Clean-room built-in handlers for the first PlayStation 5 CRT/libc imports.
//!
//! The host registry is keyed by the exact `(NID, library code, module code)` identity the
//! guest image uses. Names are resolved with the public NID algorithm; no copied symbol table
//! is embedded. Only well-understood boot functions are provided here. Every other import is
//! left to the explicit unresolved-import trap so it stops with its exact identity when called
//! instead of returning a fabricated success.

use crate::Hle;
use arcane_cpu::{CpuError, GuestState, HostCall, Memory};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The libc/CRT library and module codes observed on the real PS5 image. These are part of the
/// guest import identity, not a guessed ABI; another image's codes are still handled by the
/// exact-identity registry and the unresolved-import trap.
pub const LIBC_LIBRARY_CODE: &str = "B";
pub const LIBC_MODULE_CODE: &str = "C";

/// Upper bound for one NULL-terminated string scan. It keeps a malformed guest pointer from
/// turning a string call into an unbounded host walk.
const MAX_STRING: usize = 1 << 20;
/// Maximum bytes one bounded copy/compare may touch.
const MAX_BOUNDED: usize = 1 << 20;
/// Maximum callbacks kept by `atexit`/`__cxa_atexit`.
const MAX_ATEXIT: usize = 1024;
/// Maximum distinct guest mutex addresses tracked by the single-threaded lock handlers.
const MAX_MUTEXES: usize = 4096;
/// Maximum distinct opaque pthread attribute handles tracked by the attribute handlers.
const MAX_PTHREAD_ATTRS: usize = 4096;
/// POSIX-style error numbers returned by the pthread entry points (0 means success).
const PTHREAD_EPERM: u64 = 1;
const PTHREAD_EAGAIN: u64 = 11;
const PTHREAD_ENOMEM: u64 = 12;
const PTHREAD_EINVAL: u64 = 22;
/// Public pthread detach states accepted by `scePthreadAttrSetdetachstate`.
const PTHREAD_CREATE_JOINABLE: i32 = 0;
const PTHREAD_CREATE_DETACHED: i32 = 1;
/// Public pthread scheduling-inheritance states accepted by `scePthreadAttrSetinheritsched`.
const PTHREAD_INHERIT_SCHED: i32 = 0;
const PTHREAD_EXPLICIT_SCHED: i32 = 1;
/// First opaque aligned handle written by `scePthreadAttrInit`. The guest receives an 8-byte
/// handle, not a host pointer, and passes it back to libkernel attribute calls.
const PTHREAD_ATTR_HANDLE_BASE: u64 = 0x4154_5452_0000_0000;

/// Detach state stored for an initialized attribute handle. The enum makes any value other
/// than the two public pthread states unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PthreadDetachState {
    Joinable,
    Detached,
}

/// Scheduling-inheritance state stored for an initialized attribute handle. The enum makes any
/// value other than the two public pthread states unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PthreadInheritSched {
    Inherit,
    Explicit,
}

/// Attribute fields kept for one initialized handle. A fresh attribute starts joinable and
/// scheduling-inheriting, as the public pthread defaults specify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PthreadAttrState {
    detach: PthreadDetachState,
    inherit_sched: PthreadInheritSched,
}

impl Default for PthreadAttrState {
    fn default() -> Self {
        Self {
            detach: PthreadDetachState::Joinable,
            inherit_sched: PthreadInheritSched::Inherit,
        }
    }
}

/// Shared state for the opaque handles written by `scePthreadAttrInit`. The guest attribute
/// object holds only the 8-byte handle; the detach and scheduling-inheritance states are kept
/// here so the attribute setters can update them without writing past the handle the guest
/// expects. The table is bounded.
struct PthreadAttrTable {
    next_handle: u64,
    attrs: HashMap<u64, PthreadAttrState>,
}

impl Default for PthreadAttrTable {
    fn default() -> Self {
        Self {
            next_handle: PTHREAD_ATTR_HANDLE_BASE,
            attrs: HashMap::new(),
        }
    }
}

type SharedAttrTable = Arc<Mutex<PthreadAttrTable>>;

/// Shared state for `scePthreadMutexLock` and `scePthreadMutexUnlock`. ARCANE's bring-up
/// interpreter is single-threaded, so a nesting count per guest mutex address models a real
/// acquire/release pair without blocking the only guest thread. The table is bounded.
#[derive(Default)]
pub struct PthreadMutexTable {
    counts: HashMap<u64, u32>,
}

type SharedMutexTable = Arc<Mutex<PthreadMutexTable>>;

/// The value stored in ARCANE's dedicated read-only `__stack_chk_guard` guest object. Its low
/// byte is zero, as on common stack-protector ABIs, and the remaining bytes are a fixed
/// clean-room bring-up canary rather than borrowed image data.
pub const STACK_CHK_GUARD_VALUE: u64 = 0xa55a_3c9e_3779_6b00;

/// Registers the built-in PS5 libkernel data export `__stack_chk_guard` at `canary_address`,
/// the readable guest address of a dedicated canary object (see
/// `LoadedImage::map_read_only_object`). The guest reads the 8-byte canary value from that
/// address; it is not a call token and does not alias image bytes. Returns the number added.
pub fn register_data_builtins(hle: &mut Hle, canary_address: u64) -> usize {
    hle.register_data(
        crate::ImportName::new(
            arcane_nid::Nid::for_name("__stack_chk_guard"),
            LIBKERNEL_LIBRARY_CODE,
            LIBKERNEL_MODULE_CODE,
        ),
        canary_address,
    );
    1
}

/// The libkernel library and module codes observed on the real PS5 image.
pub const LIBKERNEL_LIBRARY_CODE: &str = "A";
pub const LIBKERNEL_MODULE_CODE: &str = "B";

/// Registers the built-in PS5 CRT/libc handlers in `hle`. Returns the number registered.
pub fn register_builtins(hle: &mut Hle) -> usize {
    let before = hle.len();
    let handlers: [(&str, Box<dyn HostCall>); 14] = [
        ("_init_env", Box::new(LibcBuiltin::InitEnv)),
        (
            "atexit",
            Box::new(LibcBuiltin::Atexit {
                cxa: false,
                callbacks: Vec::new(),
            }),
        ),
        (
            "__cxa_atexit",
            Box::new(LibcBuiltin::Atexit {
                cxa: true,
                callbacks: Vec::new(),
            }),
        ),
        ("__cxa_guard_acquire", Box::new(LibcBuiltin::GuardAcquire)),
        ("__cxa_guard_release", Box::new(LibcBuiltin::GuardRelease)),
        ("exit", Box::new(LibcBuiltin::Exit)),
        ("rand", Box::new(LibcBuiltin::Rand { state: 1 })),
        ("strlen", Box::new(LibcBuiltin::Strlen)),
        ("strcmp", Box::new(LibcBuiltin::Strcmp)),
        ("strncmp", Box::new(LibcBuiltin::Strncmp)),
        ("strcpy", Box::new(LibcBuiltin::Strcpy)),
        ("strncpy", Box::new(LibcBuiltin::Strncpy)),
        ("strstr", Box::new(LibcBuiltin::Strstr)),
        ("bcmp", Box::new(LibcBuiltin::Bcmp)),
    ];
    for (name, host) in handlers {
        hle.register_named(name, LIBC_LIBRARY_CODE, LIBC_MODULE_CODE, host);
    }
    let mutexes: SharedMutexTable = Arc::new(Mutex::new(PthreadMutexTable::default()));
    hle.register_named(
        "scePthreadMutexLock",
        LIBKERNEL_LIBRARY_CODE,
        LIBKERNEL_MODULE_CODE,
        Box::new(LibcBuiltin::PthreadMutexLock {
            mutexes: Arc::clone(&mutexes),
        }),
    );
    hle.register_named(
        "scePthreadMutexUnlock",
        LIBKERNEL_LIBRARY_CODE,
        LIBKERNEL_MODULE_CODE,
        Box::new(LibcBuiltin::PthreadMutexUnlock { mutexes }),
    );
    let attrs: SharedAttrTable = Arc::new(Mutex::new(PthreadAttrTable::default()));
    hle.register_named(
        "scePthreadAttrInit",
        LIBKERNEL_LIBRARY_CODE,
        LIBKERNEL_MODULE_CODE,
        Box::new(LibcBuiltin::PthreadAttrInit {
            attrs: Arc::clone(&attrs),
        }),
    );
    hle.register_named(
        "scePthreadAttrSetdetachstate",
        LIBKERNEL_LIBRARY_CODE,
        LIBKERNEL_MODULE_CODE,
        Box::new(LibcBuiltin::PthreadAttrSetdetachstate {
            attrs: Arc::clone(&attrs),
        }),
    );
    hle.register_named(
        "scePthreadAttrSetinheritsched",
        LIBKERNEL_LIBRARY_CODE,
        LIBKERNEL_MODULE_CODE,
        Box::new(LibcBuiltin::PthreadAttrSetinheritsched { attrs }),
    );
    hle.len().saturating_sub(before)
}

fn argument(state: &GuestState, index: usize) -> u64 {
    let register = match index {
        0 => GuestState::RDI,
        1 => GuestState::RSI,
        2 => GuestState::RDX,
        3 => GuestState::RCX,
        4 => GuestState::R8,
        5 => GuestState::R9,
        _ => return 0,
    };
    state.registers[register]
}

fn set_result(state: &mut GuestState, value: u64) {
    state.registers[GuestState::RAX] = value;
}

fn host_error(function: &str, message: impl AsRef<str>) -> CpuError {
    CpuError::Host(format!("{function}: {}", message.as_ref()))
}

fn readable_bytes(
    memory: &dyn Memory,
    address: u64,
    length: usize,
    function: &str,
) -> Result<Vec<u8>, CpuError> {
    if address == 0 && length != 0 {
        return Err(host_error(function, "null buffer pointer"));
    }
    let mut bytes = vec![0_u8; length];
    memory.read(address, &mut bytes).map_err(|_| {
        host_error(
            function,
            format!("unreadable guest memory at 0x{address:x} for {length} byte(s)"),
        )
    })?;
    Ok(bytes)
}

/// Reads an 8-byte little-endian guest integer. A short or unreadable region is a host error,
/// not a fabricated zero.
fn read_u64(memory: &dyn Memory, address: u64, function: &str) -> Result<u64, CpuError> {
    if address == 0 {
        return Err(host_error(function, "null integer pointer"));
    }
    let mut bytes = [0_u8; 8];
    memory.read(address, &mut bytes).map_err(|_| {
        host_error(
            function,
            format!("unreadable guest memory at 0x{address:x} for 8 byte(s)"),
        )
    })?;
    Ok(u64::from_le_bytes(bytes))
}

fn writeable_bytes(
    memory: &mut dyn Memory,
    address: u64,
    bytes: &[u8],
    function: &str,
) -> Result<(), CpuError> {
    if address == 0 && !bytes.is_empty() {
        return Err(host_error(function, "null output pointer"));
    }
    memory.write(address, bytes).map_err(|_| {
        host_error(
            function,
            format!(
                "unwritable guest memory at 0x{address:x} for {} byte(s)",
                bytes.len()
            ),
        )
    })
}

/// Reads a NULL-terminated guest string. A chunk read that fails near a region boundary falls
/// back to byte reads so a terminator just before the boundary is still found.
fn read_c_string(memory: &dyn Memory, address: u64, function: &str) -> Result<Vec<u8>, CpuError> {
    if address == 0 {
        return Err(host_error(function, "null string pointer"));
    }
    let mut out = Vec::new();
    let mut at = address;
    while out.len() <= MAX_STRING {
        let remaining = (MAX_STRING + 1) - out.len();
        let size = remaining.min(64);
        let mut chunk = [0_u8; 64];
        match memory.read(at, &mut chunk[..size]) {
            Ok(()) => {
                if let Some(position) = chunk[..size].iter().position(|&byte| byte == 0) {
                    out.extend_from_slice(&chunk[..position]);
                    return Ok(out);
                }
                out.extend_from_slice(&chunk[..size]);
                at = at
                    .checked_add(size as u64)
                    .ok_or_else(|| host_error(function, "string address overflows"))?;
            }
            Err(_) => {
                let mut byte = [0_u8; 1];
                memory.read(at, &mut byte).map_err(|_| {
                    host_error(function, format!("unreadable guest memory at 0x{at:x}"))
                })?;
                if byte[0] == 0 {
                    return Ok(out);
                }
                out.push(byte[0]);
                at = at
                    .checked_add(1)
                    .ok_or_else(|| host_error(function, "string address overflows"))?;
            }
        }
    }
    Err(host_error(
        function,
        format!("string at 0x{address:x} exceeds {MAX_STRING} bytes without a terminator"),
    ))
}

/// Reads at most `limit` bytes, stopping before a NULL byte. Unlike `read_c_string` this does
/// not require a terminator inside the limit, which is the `strncpy` contract.
fn read_bounded_string(
    memory: &dyn Memory,
    address: u64,
    limit: usize,
    function: &str,
) -> Result<Vec<u8>, CpuError> {
    if address == 0 && limit != 0 {
        return Err(host_error(function, "null string pointer"));
    }
    let mut out = Vec::new();
    let mut at = address;
    while out.len() < limit {
        let size = (limit - out.len()).min(64);
        let mut chunk = [0_u8; 64];
        match memory.read(at, &mut chunk[..size]) {
            Ok(()) => {
                if let Some(position) = chunk[..size].iter().position(|&byte| byte == 0) {
                    out.extend_from_slice(&chunk[..position]);
                    return Ok(out);
                }
                out.extend_from_slice(&chunk[..size]);
                at = at
                    .checked_add(size as u64)
                    .ok_or_else(|| host_error(function, "string address overflows"))?;
            }
            Err(_) => {
                let mut byte = [0_u8; 1];
                memory.read(at, &mut byte).map_err(|_| {
                    host_error(function, format!("unreadable guest memory at 0x{at:x}"))
                })?;
                if byte[0] == 0 {
                    return Ok(out);
                }
                out.push(byte[0]);
                at = at
                    .checked_add(1)
                    .ok_or_else(|| host_error(function, "string address overflows"))?;
            }
        }
    }
    Ok(out)
}

fn signed_result(value: i32) -> u64 {
    u64::from(value as u32)
}

fn compare(a: &[u8], b: &[u8]) -> i32 {
    match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

enum LibcBuiltin {
    InitEnv,
    Atexit {
        cxa: bool,
        callbacks: Vec<(u64, u64)>,
    },
    GuardAcquire,
    GuardRelease,
    Exit,
    Rand {
        state: u64,
    },
    Strlen,
    Strcmp,
    Strncmp,
    Strcpy,
    Strncpy,
    Strstr,
    Bcmp,
    PthreadMutexLock {
        mutexes: SharedMutexTable,
    },
    PthreadMutexUnlock {
        mutexes: SharedMutexTable,
    },
    PthreadAttrInit {
        attrs: SharedAttrTable,
    },
    PthreadAttrSetdetachstate {
        attrs: SharedAttrTable,
    },
    PthreadAttrSetinheritsched {
        attrs: SharedAttrTable,
    },
}

impl LibcBuiltin {
    fn name(&self) -> &'static str {
        match self {
            Self::InitEnv => "_init_env",
            Self::Atexit { cxa: false, .. } => "atexit",
            Self::Atexit { cxa: true, .. } => "__cxa_atexit",
            Self::GuardAcquire => "__cxa_guard_acquire",
            Self::GuardRelease => "__cxa_guard_release",
            Self::Exit => "exit",
            Self::Rand { .. } => "rand",
            Self::Strlen => "strlen",
            Self::Strcmp => "strcmp",
            Self::Strncmp => "strncmp",
            Self::Strcpy => "strcpy",
            Self::Strncpy => "strncpy",
            Self::Strstr => "strstr",
            Self::Bcmp => "bcmp",
            Self::PthreadMutexLock { .. } => "scePthreadMutexLock",
            Self::PthreadMutexUnlock { .. } => "scePthreadMutexUnlock",
            Self::PthreadAttrInit { .. } => "scePthreadAttrInit",
            Self::PthreadAttrSetdetachstate { .. } => "scePthreadAttrSetdetachstate",
            Self::PthreadAttrSetinheritsched { .. } => "scePthreadAttrSetinheritsched",
        }
    }
}

impl HostCall for LibcBuiltin {
    fn call(&mut self, _token: u64, _state: &mut GuestState) -> Result<(), CpuError> {
        Err(host_error(self.name(), "needs guest memory"))
    }

    fn call_with_memory(
        &mut self,
        _token: u64,
        state: &mut GuestState,
        memory: &mut dyn Memory,
    ) -> Result<(), CpuError> {
        let function = self.name();
        match self {
            Self::InitEnv => {
                // The real title calls this CRT entry with no process-parameters pointer (null).
                // ARCANE has no guest environment to fill yet, so null is accepted as the
                // minimal environment entry; a non-null block is validated but not interpreted.
                let parameters = argument(state, 0);
                if parameters != 0 {
                    let mut probe = [0_u8; 8];
                    memory.read(parameters, &mut probe).map_err(|_| {
                        host_error(
                            function,
                            format!("unreadable process parameters at 0x{parameters:x}"),
                        )
                    })?;
                }
                set_result(state, 0);
            }
            Self::Atexit { cxa, callbacks } => {
                let callback = argument(state, 0);
                // The real entry calls atexit with a null termination pointer when the loader
                // supplies no runtime finalizer. A null callback registers nothing and is a
                // successful no-op; a real callback is stored below.
                if callback == 0 {
                    set_result(state, 0);
                    return Ok(());
                }
                if callbacks.len() >= MAX_ATEXIT {
                    return Err(host_error(
                        function,
                        format!("atexit registry already holds {MAX_ATEXIT} callbacks"),
                    ));
                }
                let object = if *cxa { argument(state, 1) } else { 0 };
                callbacks.push((callback, object));
                set_result(state, 0);
            }
            Self::GuardAcquire => {
                let guard = argument(state, 0);
                let bytes = readable_bytes(memory, guard, 8, function)?;
                set_result(state, u64::from(bytes[0] == 0));
            }
            Self::GuardRelease => {
                let guard = argument(state, 0);
                writeable_bytes(memory, guard, &[1], function)?;
                set_result(state, 0);
            }
            Self::Exit => {
                let code = argument(state, 0) as u32 as i32;
                return Err(CpuError::Host(format!(
                    "guest exit: exit({code}) requested"
                )));
            }
            Self::Rand { state: rng } => {
                *rng = rng
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let value = ((*rng >> 33) as u32) & 0x7fff_ffff;
                set_result(state, u64::from(value));
            }
            Self::Strlen => {
                let string = read_c_string(memory, argument(state, 0), function)?;
                set_result(state, string.len() as u64);
            }
            Self::Strcmp => {
                let left = read_c_string(memory, argument(state, 0), function)?;
                let right = read_c_string(memory, argument(state, 1), function)?;
                set_result(state, signed_result(compare(&left, &right)));
            }
            Self::Strncmp => {
                let left = read_c_string(memory, argument(state, 0), function)?;
                let right = read_c_string(memory, argument(state, 1), function)?;
                let limit = argument(state, 2).min(MAX_STRING as u64) as usize;
                let mut result = 0_i32;
                for index in 0..limit {
                    let a = left.get(index).copied().unwrap_or(0);
                    let b = right.get(index).copied().unwrap_or(0);
                    if a != b {
                        result = if a < b { -1 } else { 1 };
                        break;
                    }
                    if a == 0 {
                        break;
                    }
                }
                set_result(state, signed_result(result));
            }
            Self::Strcpy => {
                let destination = argument(state, 0);
                let source = read_c_string(memory, argument(state, 1), function)?;
                let mut output = source;
                output.push(0);
                writeable_bytes(memory, destination, &output, function)?;
                set_result(state, destination);
            }
            Self::Strncpy => {
                let destination = argument(state, 0);
                let count = argument(state, 2);
                if count > MAX_BOUNDED as u64 {
                    return Err(host_error(
                        function,
                        format!("copy length {count} exceeds {MAX_BOUNDED} bytes"),
                    ));
                }
                let count = count as usize;
                if count == 0 {
                    set_result(state, destination);
                    return Ok(());
                }
                let source = read_bounded_string(memory, argument(state, 1), count, function)?;
                let mut output = vec![0_u8; count];
                output[..source.len()].copy_from_slice(&source);
                writeable_bytes(memory, destination, &output, function)?;
                set_result(state, destination);
            }
            Self::Strstr => {
                let haystack_address = argument(state, 0);
                let haystack = read_c_string(memory, haystack_address, function)?;
                let needle = read_c_string(memory, argument(state, 1), function)?;
                if needle.is_empty() {
                    set_result(state, haystack_address);
                } else if let Some(position) = haystack
                    .windows(needle.len())
                    .position(|window| window == needle.as_slice())
                {
                    let pointer = haystack_address
                        .checked_add(position as u64)
                        .ok_or_else(|| host_error(function, "result address overflows"))?;
                    set_result(state, pointer);
                } else {
                    set_result(state, 0);
                }
            }
            Self::Bcmp => {
                let count = argument(state, 2);
                if count > MAX_BOUNDED as u64 {
                    return Err(host_error(
                        function,
                        format!("compare length {count} exceeds {MAX_BOUNDED} bytes"),
                    ));
                }
                let count = count as usize;
                if count == 0 {
                    set_result(state, 0);
                    return Ok(());
                }
                let left = readable_bytes(memory, argument(state, 0), count, function)?;
                let right = readable_bytes(memory, argument(state, 1), count, function)?;
                let difference = left
                    .iter()
                    .zip(&right)
                    .position(|(a, b)| a != b)
                    .map_or(0_i32, |index| {
                        i32::from(left[index]) - i32::from(right[index])
                    });
                set_result(state, signed_result(difference));
            }
            Self::PthreadMutexLock { mutexes } => {
                let address = argument(state, 0);
                if address == 0 {
                    set_result(state, PTHREAD_EINVAL);
                    return Ok(());
                }
                let mut probe = [0_u8; 4];
                memory.read(address, &mut probe).map_err(|_| {
                    host_error(function, format!("unreadable guest mutex at 0x{address:x}"))
                })?;
                let mut table = mutexes
                    .lock()
                    .map_err(|_| host_error(function, "mutex table is poisoned"))?;
                if !table.counts.contains_key(&address) && table.counts.len() >= MAX_MUTEXES {
                    set_result(state, PTHREAD_ENOMEM);
                    return Ok(());
                }
                let count = table.counts.entry(address).or_insert(0);
                if *count == u32::MAX {
                    set_result(state, PTHREAD_EAGAIN);
                    return Ok(());
                }
                *count += 1;
                set_result(state, 0);
            }
            Self::PthreadMutexUnlock { mutexes } => {
                let address = argument(state, 0);
                if address == 0 {
                    set_result(state, PTHREAD_EINVAL);
                    return Ok(());
                }
                let mut probe = [0_u8; 4];
                memory.read(address, &mut probe).map_err(|_| {
                    host_error(function, format!("unreadable guest mutex at 0x{address:x}"))
                })?;
                let mut table = mutexes
                    .lock()
                    .map_err(|_| host_error(function, "mutex table is poisoned"))?;
                let Some(count) = table.counts.get_mut(&address) else {
                    set_result(state, PTHREAD_EPERM);
                    return Ok(());
                };
                if *count == 0 {
                    table.counts.remove(&address);
                    set_result(state, PTHREAD_EPERM);
                    return Ok(());
                }
                *count -= 1;
                if *count == 0 {
                    table.counts.remove(&address);
                }
                set_result(state, 0);
            }
            Self::PthreadAttrInit { attrs } => {
                let attr = argument(state, 0);
                if attr == 0 {
                    set_result(state, PTHREAD_EINVAL);
                    return Ok(());
                }
                let mut table = attrs
                    .lock()
                    .map_err(|_| host_error(function, "attribute table is poisoned"))?;
                if table.attrs.len() >= MAX_PTHREAD_ATTRS {
                    set_result(state, PTHREAD_ENOMEM);
                    return Ok(());
                }
                let handle = table.next_handle;
                let Some(next) = handle.checked_add(8) else {
                    return Err(host_error(function, "attribute handle counter overflow"));
                };
                writeable_bytes(memory, attr, &handle.to_le_bytes(), function)?;
                table.next_handle = next;
                table.attrs.insert(handle, PthreadAttrState::default());
                set_result(state, 0);
            }
            Self::PthreadAttrSetdetachstate { attrs } => {
                let attr = argument(state, 0);
                if attr == 0 {
                    set_result(state, PTHREAD_EINVAL);
                    return Ok(());
                }
                let detach_state = match argument(state, 1) as u32 as i32 {
                    PTHREAD_CREATE_JOINABLE => PthreadDetachState::Joinable,
                    PTHREAD_CREATE_DETACHED => PthreadDetachState::Detached,
                    _ => {
                        set_result(state, PTHREAD_EINVAL);
                        return Ok(());
                    }
                };
                let handle = read_u64(memory, attr, function)?;
                let mut table = attrs
                    .lock()
                    .map_err(|_| host_error(function, "attribute table is poisoned"))?;
                let Some(current) = table.attrs.get_mut(&handle) else {
                    set_result(state, PTHREAD_EINVAL);
                    return Ok(());
                };
                current.detach = detach_state;
                set_result(state, 0);
            }
            Self::PthreadAttrSetinheritsched { attrs } => {
                let attr = argument(state, 0);
                if attr == 0 {
                    set_result(state, PTHREAD_EINVAL);
                    return Ok(());
                }
                let inherit_sched = match argument(state, 1) as u32 as i32 {
                    PTHREAD_INHERIT_SCHED => PthreadInheritSched::Inherit,
                    PTHREAD_EXPLICIT_SCHED => PthreadInheritSched::Explicit,
                    _ => {
                        set_result(state, PTHREAD_EINVAL);
                        return Ok(());
                    }
                };
                let handle = read_u64(memory, attr, function)?;
                let mut table = attrs
                    .lock()
                    .map_err(|_| host_error(function, "attribute table is poisoned"))?;
                let Some(current) = table.attrs.get_mut(&handle) else {
                    set_result(state, PTHREAD_EINVAL);
                    return Ok(());
                };
                current.inherit_sched = inherit_sched;
                set_result(state, 0);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_cpu::GuestState;
    use arcane_nid::Nid;

    #[derive(Default)]
    struct TestMemory {
        bytes: Vec<u8>,
    }

    impl TestMemory {
        fn with(data: &[u8]) -> Self {
            Self {
                bytes: data.to_vec(),
            }
        }

        fn write_at(&mut self, offset: usize, data: &[u8]) {
            if self.bytes.len() < offset + data.len() {
                self.bytes.resize(offset + data.len(), 0);
            }
            self.bytes[offset..offset + data.len()].copy_from_slice(data);
        }
    }

    impl Memory for TestMemory {
        fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
            let start = usize::try_from(address).map_err(|_| CpuError::Memory {
                rip: address,
                length: out.len(),
            })?;
            let end = start.checked_add(out.len()).ok_or(CpuError::Memory {
                rip: address,
                length: out.len(),
            })?;
            let source = self.bytes.get(start..end).ok_or(CpuError::Memory {
                rip: address,
                length: out.len(),
            })?;
            out.copy_from_slice(source);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
            let start = usize::try_from(address).map_err(|_| CpuError::Memory {
                rip: address,
                length: bytes.len(),
            })?;
            let end = start.checked_add(bytes.len()).ok_or(CpuError::Memory {
                rip: address,
                length: bytes.len(),
            })?;
            if end > self.bytes.len() {
                return Err(CpuError::Memory {
                    rip: address,
                    length: bytes.len(),
                });
            }
            self.bytes[start..end].copy_from_slice(bytes);
            Ok(())
        }
    }

    fn state_with(args: &[u64]) -> GuestState {
        let mut state = GuestState::at(0x1000);
        let registers = [
            GuestState::RDI,
            GuestState::RSI,
            GuestState::RDX,
            GuestState::RCX,
            GuestState::R8,
            GuestState::R9,
        ];
        for (register, value) in registers.into_iter().zip(args.iter().copied()) {
            state.registers[register] = value;
        }
        state
    }

    fn call(
        handler: &mut LibcBuiltin,
        state: &mut GuestState,
        memory: &mut TestMemory,
    ) -> Result<(), CpuError> {
        handler.call_with_memory(0, state, memory)
    }

    #[test]
    fn builtin_registration_uses_the_observed_clean_room_identities() {
        let mut hle = Hle::new();
        assert_eq!(register_builtins(&mut hle), 19);
        assert_eq!(Nid::for_name("_init_env").as_str(), "bzQExy189ZI");
        assert_eq!(Nid::for_name("atexit").as_str(), "8G2LB+A3rzg");
        assert_eq!(Nid::for_name("__cxa_atexit").as_str(), "tsvEmnenz48");
        assert_eq!(Nid::for_name("strlen").as_str(), "j4ViWNHEgww");
        assert_eq!(Nid::for_name("strcmp").as_str(), "Ovb2dSJOAuE");
        assert_eq!(Nid::for_name("__stack_chk_guard").as_str(), "f7uOxY9mM1U");
        assert_eq!(Nid::for_name("scePthreadAttrInit").as_str(), "nsYoNRywwNg");
        assert_eq!(
            Nid::for_name("scePthreadAttrSetdetachstate").as_str(),
            "-Wreprtu0Qs"
        );
        assert_eq!(
            Nid::for_name("scePthreadAttrSetinheritsched").as_str(),
            "eXbUSpEaTsA"
        );
        for name in [
            "scePthreadAttrInit",
            "scePthreadAttrSetdetachstate",
            "scePthreadAttrSetinheritsched",
        ] {
            assert!(hle
                .token(&crate::ImportName::new(
                    Nid::for_name(name),
                    LIBKERNEL_LIBRARY_CODE,
                    LIBKERNEL_MODULE_CODE
                ))
                .is_some());
        }
        assert_eq!(register_data_builtins(&mut hle, 0x80), 1);
        assert_eq!(
            hle.data_address(&crate::ImportName::new(
                Nid::for_name("__stack_chk_guard"),
                LIBKERNEL_LIBRARY_CODE,
                LIBKERNEL_MODULE_CODE
            )),
            Some(0x80)
        );
        assert!(hle
            .token(&crate::ImportName::new(
                Nid::for_name("strlen"),
                LIBC_LIBRARY_CODE,
                LIBC_MODULE_CODE
            ))
            .is_some());
    }

    #[test]
    fn string_handlers_work_and_report_bad_memory() {
        let mut memory = TestMemory::with(&[0_u8; 16]);
        memory.write_at(16, b"hello\0world\0\0");
        let mut state = state_with(&[16, 22]);
        call(&mut LibcBuiltin::Strlen, &mut state, &mut memory).expect("strlen");
        assert_eq!(state.rax(), 5);

        let mut state = state_with(&[16, 22]);
        call(&mut LibcBuiltin::Strcmp, &mut state, &mut memory).expect("strcmp");
        assert_eq!(state.rax(), u64::from((-1_i32) as u32));

        let mut state = state_with(&[16, 16, 4]);
        call(&mut LibcBuiltin::Strncmp, &mut state, &mut memory).expect("strncmp equal prefix");
        assert_eq!(state.rax(), 0);

        let mut state = state_with(&[16, 22, 0]);
        call(&mut LibcBuiltin::Strncmp, &mut state, &mut memory).expect("strncmp zero limit");
        assert_eq!(state.rax(), 0);

        let mut state = state_with(&[16, 22]);
        call(&mut LibcBuiltin::Strstr, &mut state, &mut memory).expect("strstr");
        assert_eq!(state.rax(), 0);

        let mut state = state_with(&[16, 28]);
        call(&mut LibcBuiltin::Strstr, &mut state, &mut memory).expect("strstr empty");
        assert_eq!(state.rax(), 16);

        let mut state = state_with(&[0xff, 16]);
        let error = call(&mut LibcBuiltin::Strlen, &mut state, &mut memory).unwrap_err();
        assert!(error.to_string().contains("unreadable guest memory"));
    }

    #[test]
    fn copy_and_compare_handlers_validate_buffers_and_bounds() {
        let mut memory = TestMemory::with(&[0_u8; 64]);
        memory.write_at(16, b"abc\0");
        let mut state = state_with(&[32, 16]);
        call(&mut LibcBuiltin::Strcpy, &mut state, &mut memory).expect("strcpy");
        assert_eq!(&memory.bytes[32..36], b"abc\0");

        let mut state = state_with(&[40, 16, 6]);
        call(&mut LibcBuiltin::Strncpy, &mut state, &mut memory).expect("strncpy pads");
        assert_eq!(&memory.bytes[40..46], b"abc\0\0\0");

        let mut state = state_with(&[32, 16, 4]);
        call(&mut LibcBuiltin::Bcmp, &mut state, &mut memory).expect("bcmp");
        assert_eq!(state.rax(), 0);

        let mut state = state_with(&[32, 16, u64::MAX]);
        let error = call(&mut LibcBuiltin::Bcmp, &mut state, &mut memory).unwrap_err();
        assert!(error.to_string().contains("exceeds"));
    }

    #[test]
    fn pthread_mutex_lock_and_unlock_use_observed_nids_and_bounded_state() {
        assert_eq!(Nid::for_name("scePthreadMutexLock").as_str(), "9UK1vLZQft4");
        assert_eq!(
            Nid::for_name("scePthreadMutexUnlock").as_str(),
            "tn3VlD0hG60"
        );
        let mut memory = TestMemory::with(&[0_u8; 64]);
        let table: SharedMutexTable = Arc::new(Mutex::new(PthreadMutexTable::default()));
        let mut lock = LibcBuiltin::PthreadMutexLock {
            mutexes: Arc::clone(&table),
        };
        let mut unlock = LibcBuiltin::PthreadMutexUnlock { mutexes: table };

        let mut state = state_with(&[16]);
        call(&mut lock, &mut state, &mut memory).expect("lock");
        assert_eq!(state.rax(), 0);
        let mut state = state_with(&[16]);
        call(&mut lock, &mut state, &mut memory).expect("nested lock");
        assert_eq!(state.rax(), 0);
        for _ in 0..2 {
            let mut state = state_with(&[16]);
            call(&mut unlock, &mut state, &mut memory).expect("unlock");
            assert_eq!(state.rax(), 0);
        }
        let mut state = state_with(&[16]);
        call(&mut unlock, &mut state, &mut memory).expect("unlock without lock");
        assert_eq!(state.rax(), PTHREAD_EPERM);
        let mut state = state_with(&[0]);
        call(&mut lock, &mut state, &mut memory).expect("null lock");
        assert_eq!(state.rax(), PTHREAD_EINVAL);
        let mut state = state_with(&[4096]);
        let error = call(&mut lock, &mut state, &mut memory).unwrap_err();
        assert!(error.to_string().contains("unreadable guest mutex"));
    }

    #[test]
    fn pthread_attr_init_writes_distinct_opaque_handles_and_rejects_bad_output() {
        let mut memory = TestMemory::with(&[0_u8; 64]);
        let attrs: SharedAttrTable = Arc::new(Mutex::new(PthreadAttrTable::default()));
        let mut init = LibcBuiltin::PthreadAttrInit {
            attrs: Arc::clone(&attrs),
        };
        let mut state = state_with(&[16]);
        call(&mut init, &mut state, &mut memory).expect("attr init");
        assert_eq!(state.rax(), 0);
        let first = u64::from_le_bytes(memory.bytes[16..24].try_into().expect("handle"));
        assert_ne!(first, 0);
        assert_eq!(first % 8, 0);
        assert_eq!(
            attrs.lock().expect("attrs").attrs.get(&first),
            Some(&PthreadAttrState::default())
        );

        let mut state = state_with(&[32]);
        call(&mut init, &mut state, &mut memory).expect("second attr init");
        assert_eq!(state.rax(), 0);
        let second = u64::from_le_bytes(memory.bytes[32..40].try_into().expect("handle"));
        assert_ne!(second, first);
        assert_eq!(second, first + 8);

        let mut state = state_with(&[0]);
        call(&mut init, &mut state, &mut memory).expect("null attr");
        assert_eq!(state.rax(), PTHREAD_EINVAL);

        let mut state = state_with(&[4096]);
        let error = call(&mut init, &mut state, &mut TestMemory::with(&[0_u8; 16])).unwrap_err();
        assert!(error.to_string().contains("unwritable guest memory"));

        let full: SharedAttrTable = Arc::new(Mutex::new(PthreadAttrTable {
            next_handle: PTHREAD_ATTR_HANDLE_BASE,
            attrs: (0..MAX_PTHREAD_ATTRS as u64)
                .map(|index| {
                    (
                        PTHREAD_ATTR_HANDLE_BASE + index * 8,
                        PthreadAttrState::default(),
                    )
                })
                .collect(),
        }));
        let mut full_init = LibcBuiltin::PthreadAttrInit { attrs: full };
        let mut memory = TestMemory::with(&[0_u8; 64]);
        let mut state = state_with(&[16]);
        call(&mut full_init, &mut state, &mut memory).expect("full table");
        assert_eq!(state.rax(), PTHREAD_ENOMEM);
        assert_eq!(&memory.bytes[16..24], &[0_u8; 8]);
    }

    #[test]
    fn pthread_attr_setdetachstate_updates_known_handles_and_validates_arguments() {
        let mut memory = TestMemory::with(&[0_u8; 64]);
        let attrs: SharedAttrTable = Arc::new(Mutex::new(PthreadAttrTable::default()));
        let mut init = LibcBuiltin::PthreadAttrInit {
            attrs: Arc::clone(&attrs),
        };
        let mut set = LibcBuiltin::PthreadAttrSetdetachstate {
            attrs: Arc::clone(&attrs),
        };
        let mut state = state_with(&[16]);
        call(&mut init, &mut state, &mut memory).expect("attr init");
        let handle = u64::from_le_bytes(memory.bytes[16..24].try_into().expect("handle"));

        let mut state = state_with(&[16, PTHREAD_CREATE_DETACHED as u64]);
        call(&mut set, &mut state, &mut memory).expect("set detached");
        assert_eq!(state.rax(), 0);
        assert_eq!(
            attrs.lock().expect("attrs").attrs.get(&handle),
            Some(&PthreadAttrState {
                detach: PthreadDetachState::Detached,
                ..PthreadAttrState::default()
            })
        );

        let mut state = state_with(&[16, 0xffff_ffff_0000_0000]);
        call(&mut set, &mut state, &mut memory).expect("set joinable");
        assert_eq!(state.rax(), 0);
        assert_eq!(
            attrs.lock().expect("attrs").attrs.get(&handle),
            Some(&PthreadAttrState::default())
        );

        // Only the low 32 bits of the int argument are part of the ABI.
        let mut state = state_with(&[16, 0xffff_ffff_0000_0001]);
        call(&mut set, &mut state, &mut memory).expect("set detached with upper bits");
        assert_eq!(state.rax(), 0);
        assert_eq!(
            attrs.lock().expect("attrs").attrs.get(&handle),
            Some(&PthreadAttrState {
                detach: PthreadDetachState::Detached,
                ..PthreadAttrState::default()
            })
        );

        for invalid in [2_u64, u64::MAX] {
            let mut state = state_with(&[16, invalid]);
            call(&mut set, &mut state, &mut memory).expect("invalid state");
            assert_eq!(state.rax(), PTHREAD_EINVAL);
            assert_eq!(
                attrs.lock().expect("attrs").attrs.get(&handle),
                Some(&PthreadAttrState {
                    detach: PthreadDetachState::Detached,
                    ..PthreadAttrState::default()
                })
            );
        }

        let mut state = state_with(&[0, 0]);
        call(&mut set, &mut state, &mut memory).expect("null attr");
        assert_eq!(state.rax(), PTHREAD_EINVAL);

        // Zeroed attribute memory holds handle 0, which `scePthreadAttrInit` never issued.
        let mut state = state_with(&[32, 1]);
        call(&mut set, &mut state, &mut memory).expect("unknown zero handle");
        assert_eq!(state.rax(), PTHREAD_EINVAL);

        // A nonzero handle is also unknown unless `scePthreadAttrInit` issued it.
        memory.write_at(40, &(handle + 8).to_le_bytes());
        let mut state = state_with(&[40, 1]);
        call(&mut set, &mut state, &mut memory).expect("unknown nonzero handle");
        assert_eq!(state.rax(), PTHREAD_EINVAL);

        let mut state = state_with(&[4096, 0]);
        let error = call(&mut set, &mut state, &mut TestMemory::with(&[0_u8; 16])).unwrap_err();
        assert!(error.to_string().contains("unreadable guest memory"));
    }

    #[test]
    fn pthread_attr_setinheritsched_updates_known_handles_and_validates_arguments() {
        let mut memory = TestMemory::with(&[0_u8; 64]);
        let attrs: SharedAttrTable = Arc::new(Mutex::new(PthreadAttrTable::default()));
        let mut init = LibcBuiltin::PthreadAttrInit {
            attrs: Arc::clone(&attrs),
        };
        let mut set = LibcBuiltin::PthreadAttrSetinheritsched {
            attrs: Arc::clone(&attrs),
        };
        let mut set_detach = LibcBuiltin::PthreadAttrSetdetachstate {
            attrs: Arc::clone(&attrs),
        };
        let mut state = state_with(&[16]);
        call(&mut init, &mut state, &mut memory).expect("attr init");
        let handle = u64::from_le_bytes(memory.bytes[16..24].try_into().expect("handle"));
        assert_eq!(
            attrs.lock().expect("attrs").attrs.get(&handle),
            Some(&PthreadAttrState::default())
        );

        // Setting one attribute field keeps the other field of the same handle.
        let mut state = state_with(&[16, PTHREAD_CREATE_DETACHED as u64]);
        call(&mut set_detach, &mut state, &mut memory).expect("set detached");
        assert_eq!(state.rax(), 0);
        let mut state = state_with(&[16, PTHREAD_EXPLICIT_SCHED as u64]);
        call(&mut set, &mut state, &mut memory).expect("set explicit");
        assert_eq!(state.rax(), 0);
        assert_eq!(
            attrs.lock().expect("attrs").attrs.get(&handle),
            Some(&PthreadAttrState {
                detach: PthreadDetachState::Detached,
                inherit_sched: PthreadInheritSched::Explicit,
            })
        );

        let mut state = state_with(&[16, PTHREAD_INHERIT_SCHED as u64]);
        call(&mut set, &mut state, &mut memory).expect("set inherit");
        assert_eq!(state.rax(), 0);
        assert_eq!(
            attrs.lock().expect("attrs").attrs.get(&handle),
            Some(&PthreadAttrState {
                detach: PthreadDetachState::Detached,
                inherit_sched: PthreadInheritSched::Inherit,
            })
        );

        // Only the low 32 bits of the int argument are part of the ABI.
        let mut state = state_with(&[16, 0xffff_ffff_0000_0001]);
        call(&mut set, &mut state, &mut memory).expect("set explicit with upper bits");
        assert_eq!(state.rax(), 0);
        assert_eq!(
            attrs
                .lock()
                .expect("attrs")
                .attrs
                .get(&handle)
                .map(|state| state.inherit_sched),
            Some(PthreadInheritSched::Explicit)
        );

        for invalid in [2_u64, u64::MAX] {
            let mut state = state_with(&[16, invalid]);
            call(&mut set, &mut state, &mut memory).expect("invalid state");
            assert_eq!(state.rax(), PTHREAD_EINVAL);
            assert_eq!(
                attrs
                    .lock()
                    .expect("attrs")
                    .attrs
                    .get(&handle)
                    .map(|state| state.inherit_sched),
                Some(PthreadInheritSched::Explicit)
            );
        }

        let mut state = state_with(&[0, 0]);
        call(&mut set, &mut state, &mut memory).expect("null attr");
        assert_eq!(state.rax(), PTHREAD_EINVAL);

        // Zeroed attribute memory holds handle 0, which `scePthreadAttrInit` never issued.
        let mut state = state_with(&[32, 1]);
        call(&mut set, &mut state, &mut memory).expect("unknown zero handle");
        assert_eq!(state.rax(), PTHREAD_EINVAL);

        // A nonzero handle is also unknown unless `scePthreadAttrInit` issued it.
        memory.write_at(40, &(handle + 8).to_le_bytes());
        let mut state = state_with(&[40, 1]);
        call(&mut set, &mut state, &mut memory).expect("unknown nonzero handle");
        assert_eq!(state.rax(), PTHREAD_EINVAL);

        let mut state = state_with(&[4096, 0]);
        let error = call(&mut set, &mut state, &mut TestMemory::with(&[0_u8; 16])).unwrap_err();
        assert!(error.to_string().contains("unreadable guest memory"));
    }

    #[test]
    fn guards_atexit_exit_rand_and_init_env_have_explicit_contracts() {
        let mut memory = TestMemory::with(&[0_u8; 64]);
        memory.write_at(16, b"abcdefgh");
        let mut state = state_with(&[0]);
        let mut init = LibcBuiltin::InitEnv;
        call(&mut init, &mut state, &mut memory).expect("_init_env with null parameters");
        let mut state = state_with(&[16]);
        call(&mut init, &mut state, &mut memory).expect("_init_env with parameters");
        let mut state = state_with(&[16]);
        let error = call(&mut init, &mut state, &mut TestMemory::default()).unwrap_err();
        assert!(error.to_string().contains("unreadable process parameters"));

        let mut guard = LibcBuiltin::GuardAcquire;
        let mut state = state_with(&[32]);
        call(&mut guard, &mut state, &mut memory).expect("guard acquire first");
        assert_eq!(state.rax(), 1);
        let mut release = LibcBuiltin::GuardRelease;
        call(&mut release, &mut state, &mut memory).expect("guard release");
        let mut state = state_with(&[32]);
        call(&mut guard, &mut state, &mut memory).expect("guard acquire second");
        assert_eq!(state.rax(), 0);

        let mut atexit = LibcBuiltin::Atexit {
            cxa: true,
            callbacks: Vec::new(),
        };
        let mut state = state_with(&[0x1234, 0x5678, 0]);
        call(&mut atexit, &mut state, &mut memory).expect("__cxa_atexit");
        assert_eq!(state.rax(), 0);
        let mut state = state_with(&[0, 0, 0]);
        call(&mut atexit, &mut state, &mut memory).expect("null atexit callback is a no-op");
        assert_eq!(state.rax(), 0);
        let mut state = state_with(&[0, 0, 0]);
        let mut plain = LibcBuiltin::Atexit {
            cxa: false,
            callbacks: Vec::new(),
        };
        call(&mut plain, &mut state, &mut memory).expect("null atexit callback");
        assert_eq!(state.rax(), 0);

        let mut exit = LibcBuiltin::Exit;
        let mut state = state_with(&[7]);
        let error = call(&mut exit, &mut state, &mut memory).unwrap_err();
        assert!(error.to_string().contains("exit(7)"));

        let mut first = LibcBuiltin::Rand { state: 1 };
        let mut second = LibcBuiltin::Rand { state: 1 };
        let mut one = state_with(&[]);
        let mut two = state_with(&[]);
        call(&mut first, &mut one, &mut memory).expect("rand");
        call(&mut second, &mut two, &mut memory).expect("rand");
        assert_eq!(one.rax(), two.rax());
        assert!(one.rax() <= 0x7fff_ffff);
    }
}
