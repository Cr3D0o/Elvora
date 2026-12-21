//! Host libraries for the Elvora runtime.
//!
//! The engine does not export NID names into a host dynamic linker. It owns a flat registry
//! keyed by the guest's exact `(module code, library code, NID)` identity, patches the guest GOT
//! with a token, and dispatches that token back to the native implementation. This keeps the
//! guest ABI independent of macOS's loader and makes missing imports explicit.

pub mod ps5;

use arcane_cpu::{CpuError, GuestState, HostCall, Interpreter};
use arcane_elf::SceImport;
use arcane_loader::{LoadError, LoadedImage};
use arcane_nid::Nid;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

/// The exact identity of an imported function.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImportName {
    pub nid: Nid,
    pub library_code: String,
    pub module_code: String,
}

impl ImportName {
    pub fn new(nid: Nid, library_code: impl Into<String>, module_code: impl Into<String>) -> Self {
        Self {
            nid,
            library_code: library_code.into(),
            module_code: module_code.into(),
        }
    }

    pub fn from_sce(import: &SceImport) -> Self {
        Self::new(
            import.nid,
            import.library_code.clone(),
            import.module_code.clone(),
        )
    }
}

impl fmt::Display for ImportName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}#{}", self.nid, self.library_code, self.module_code)
    }
}

#[derive(Debug)]
pub struct HleError(String);

impl fmt::Display for HleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HleError {}

impl From<LoadError> for HleError {
    fn from(error: LoadError) -> Self {
        Self(error.to_string())
    }
}

/// Handlers are shared by every execution that attaches the same registry. A guest import is
/// per-image; the native implementation is not.
type Handler = Arc<Mutex<Box<dyn HostCall>>>;

struct Export {
    token: u64,
    host: Handler,
}

/// The result of an HLE attach. `traps` are diagnostic token slots, never providers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttachReport {
    /// Import slots bound to a real registered host handler.
    pub bound: usize,
    /// Import slots bound to an explicit unresolved-import trap token.
    pub traps: usize,
}

/// A missing import reaches this handler instead of a silent zero: the call stops with the exact
/// guest import identity, syscall return address and the six System V argument registers.
struct UnresolvedTrap {
    identity: String,
}

impl HostCall for UnresolvedTrap {
    fn call(&mut self, _token: u64, state: &mut GuestState) -> Result<(), CpuError> {
        let r = &state.registers;
        Err(CpuError::Host(format!(
            "unresolved import trap: {} (guest return 0x{:x}) args=[0x{:x}, 0x{:x}, 0x{:x}, 0x{:x}, 0x{:x}, 0x{:x}]",
            self.identity,
            state.rip,
            r[GuestState::RDI],
            r[GuestState::RSI],
            r[GuestState::RDX],
            r[GuestState::RCX],
            r[GuestState::R8],
            r[GuestState::R9]
        )))
    }
}

struct SharedHost(Handler);

impl HostCall for SharedHost {
    fn call(&mut self, token: u64, state: &mut GuestState) -> Result<(), CpuError> {
        let mut host = self
            .0
            .lock()
            .map_err(|_| CpuError::Host(format!("handler for token {token:#x} is poisoned")))?;
        host.call(token, state)
    }

    fn call_with_memory(
        &mut self,
        token: u64,
        state: &mut GuestState,
        memory: &mut dyn arcane_cpu::Memory,
    ) -> Result<(), CpuError> {
        let mut host = self
            .0
            .lock()
            .map_err(|_| CpuError::Host(format!("handler for token {token:#x} is poisoned")))?;
        host.call_with_memory(token, state, memory)
    }
}

/// A registry of native implementations available to guest imports.
pub struct Hle {
    exports: HashMap<ImportName, Export>,
    /// Real data exports bound directly to a stable readable guest address, not a call token.
    /// These are counted as bound providers and never as traps.
    data: HashMap<ImportName, u64>,
    next_token: u64,
}

impl Default for Hle {
    fn default() -> Self {
        Self::new()
    }
}

impl Hle {
    /// Host tokens occupy a reserved high range. They are guest data, never host function
    /// pointers, so no guest can accidentally execute a Mach-O address.
    pub const TOKEN_BASE: u64 = 0xe1fa_0000_0000_0000;

    pub fn new() -> Self {
        Self {
            exports: HashMap::new(),
            data: HashMap::new(),
            next_token: 1,
        }
    }

    /// Registers a native implementation. A duplicate identity replaces the old implementation
    /// and keeps its token, so a runtime reload does not invalidate already-bound GOT slots.
    pub fn register(&mut self, name: ImportName, host: Box<dyn HostCall>) -> u64 {
        if let Some(export) = self.exports.get_mut(&name) {
            // Keep the shared slot, so interpreters attached to the old handler see the
            // replacement on their next call instead of holding a stale dispatch table.
            if let Ok(mut slot) = export.host.lock() {
                *slot = host;
                return export.token;
            }
            export.host = Arc::new(Mutex::new(host));
            return export.token;
        }
        let token = Self::TOKEN_BASE + self.next_token;
        self.next_token += 1;
        self.exports.insert(
            name,
            Export {
                token,
                host: Arc::new(Mutex::new(host)),
            },
        );
        token
    }

    /// Registers a named export by computing its NID from the public algorithm. This is the
    /// clean-room way to add an implementation without embedding a copied symbol table.
    pub fn register_named(
        &mut self,
        name: &str,
        library_code: impl Into<String>,
        module_code: impl Into<String>,
        host: Box<dyn HostCall>,
    ) -> u64 {
        self.register(
            ImportName::new(Nid::for_name(name), library_code, module_code),
            host,
        )
    }

    pub fn token(&self, name: &ImportName) -> Option<u64> {
        self.exports.get(name).map(|export| export.token)
    }

    /// Registers a data import whose GOT slot must hold a stable readable guest address rather
    /// than a host-call token. The guest reads the bytes at `guest_address` as the object value.
    pub fn register_data(&mut self, name: ImportName, guest_address: u64) {
        self.data.insert(name, guest_address);
    }

    pub fn data_address(&self, name: &ImportName) -> Option<u64> {
        self.data.get(name).copied()
    }

    /// True when `name` has a real provider, either a callable handler or a data export.
    pub fn has_provider(&self, name: &ImportName) -> bool {
        self.exports.contains_key(name) || self.data.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.exports.len()
    }

    pub fn is_empty(&self) -> bool {
        self.exports.is_empty()
    }

    /// Binds every relocation import in `image` and installs the matching handlers in the
    /// interpreter. Binding happens before installation so an unresolved import leaves the
    /// image untouched.
    pub fn attach(
        &mut self,
        image: &mut LoadedImage,
        interpreter: &mut Interpreter,
    ) -> Result<usize, HleError> {
        Ok(self.attach_internal(image, interpreter, false)?.bound)
    }

    /// Binds real handlers where present and gives every other import an explicit diagnostic
    /// trap token. A trap is not a provider and never counts as bound; it stops only if the guest
    /// calls that exact import, naming its identity and arguments. The strict `attach` path is
    /// unchanged.
    pub fn attach_with_traps(
        &mut self,
        image: &mut LoadedImage,
        interpreter: &mut Interpreter,
    ) -> Result<AttachReport, HleError> {
        self.attach_internal(image, interpreter, true)
    }

    fn attach_internal(
        &mut self,
        image: &mut LoadedImage,
        interpreter: &mut Interpreter,
        allow_traps: bool,
    ) -> Result<AttachReport, HleError> {
        let tokens: HashMap<ImportName, u64> = self
            .exports
            .iter()
            .map(|(name, export)| (name.clone(), export.token))
            .collect();
        if !allow_traps {
            if let Some(missing) = image
                .imports
                .iter()
                .map(|entry| ImportName::from_sce(&entry.import))
                .find(|name| !tokens.contains_key(name) && !self.data.contains_key(name))
            {
                return Err(HleError(format!("no host implementation for {missing}")));
            }
        }

        let mut traps: HashMap<ImportName, u64> = HashMap::new();
        if allow_traps {
            let mut missing = Vec::new();
            for entry in &image.imports {
                let name = ImportName::from_sce(&entry.import);
                if !tokens.contains_key(&name)
                    && !self.data.contains_key(&name)
                    && !traps.contains_key(&name)
                {
                    missing.push(name);
                }
            }
            for name in missing {
                let token = Self::TOKEN_BASE + self.next_token;
                self.next_token += 1;
                traps.insert(name, token);
            }
        }

        let mut real_bound = 0_usize;
        let mut trap_slots = 0_usize;
        let bound = image.bind_imports(|import| {
            let name = ImportName::from_sce(import);
            if let Some(token) = tokens.get(&name) {
                real_bound += 1;
                Some(*token)
            } else if let Some(address) = self.data.get(&name) {
                real_bound += 1;
                Some(*address)
            } else if let Some(token) = traps.get(&name) {
                trap_slots += 1;
                Some(*token)
            } else {
                None
            }
        })?;
        debug_assert_eq!(bound, real_bound + trap_slots);

        let routes: Vec<(u64, Handler)> = self
            .exports
            .values()
            .map(|export| (export.token, export.host.clone()))
            .collect();
        for (token, host) in routes {
            interpreter.register_host(token, Box::new(SharedHost(host)));
        }
        for (name, token) in traps {
            let trap: Handler = Arc::new(Mutex::new(Box::new(UnresolvedTrap {
                identity: name.to_string(),
            })));
            interpreter.register_host(token, Box::new(SharedHost(trap)));
        }
        Ok(AttachReport {
            bound: real_bound,
            traps: trap_slots,
        })
    }
}

/// A deterministic host implementation for fixtures and diagnostics.
pub struct ReturnValue(pub u64);

impl HostCall for ReturnValue {
    fn call(
        &mut self,
        _token: u64,
        state: &mut arcane_cpu::GuestState,
    ) -> Result<(), arcane_cpu::CpuError> {
        state.registers[0] = self.0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_loader::LoadedImport;

    fn image_with_import() -> LoadedImage {
        let bytes = fixture();
        let mut image = arcane_loader::load(&bytes).expect("load");
        image.imports.push(LoadedImport {
            offset: 0x1000,
            import: SceImport {
                symbol_index: 1,
                nid: "GtuZGmN-tKw".parse().expect("NID"),
                library_code: "A".to_owned(),
                module_code: "B".to_owned(),
            },
        });
        image
    }

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x200];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&0xfe10_u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&0x3e_u16.to_le_bytes());
        bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
        bytes[24..32].copy_from_slice(&0x1000_u64.to_le_bytes());
        bytes[32..40].copy_from_slice(&0x40_u64.to_le_bytes());
        bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
        bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&1_u16.to_le_bytes());
        let header = 0x40;
        bytes[header..header + 4].copy_from_slice(&1_u32.to_le_bytes());
        bytes[header + 4..header + 8].copy_from_slice(&7_u32.to_le_bytes());
        bytes[header + 8..header + 16].copy_from_slice(&0x100_u64.to_le_bytes());
        bytes[header + 16..header + 24].copy_from_slice(&0x1000_u64.to_le_bytes());
        bytes[header + 32..header + 40].copy_from_slice(&1_u64.to_le_bytes());
        bytes[header + 40..header + 48].copy_from_slice(&1_u64.to_le_bytes());
        bytes[0x100] = 0xf4;
        bytes
    }

    #[test]
    fn binds_and_installs_a_named_import() {
        let mut image = image_with_import();
        let name = ImportName::new("GtuZGmN-tKw".parse().expect("NID"), "A", "B");
        let mut hle = Hle::new();
        let token = hle.register(name.clone(), Box::new(ReturnValue(7)));
        let mut interpreter = Interpreter::new();
        assert_eq!(hle.attach(&mut image, &mut interpreter).expect("attach"), 1);
        assert_eq!(hle.token(&name), Some(token));
        assert!(!hle.is_empty());
        assert_eq!(token, Hle::TOKEN_BASE + 1);
        assert_eq!(
            image.arena.read(0x1000, 8).expect("bound slot"),
            &token.to_le_bytes()
        );

        // The registry is reusable for a second module/interpreter.
        let mut second = image_with_import();
        let mut second_interpreter = Interpreter::new();
        assert_eq!(
            hle.attach(&mut second, &mut second_interpreter)
                .expect("second attach"),
            1
        );
    }

    #[test]
    fn missing_import_is_an_error() {
        let mut image = image_with_import();
        let mut hle = Hle::new();
        let mut interpreter = Interpreter::new();
        let error = hle.attach(&mut image, &mut interpreter).unwrap_err();
        assert!(error.to_string().contains("no host implementation"));
    }

    #[test]
    fn traps_bind_missing_imports_without_counting_them_as_providers() {
        let mut image = image_with_import();
        let name = ImportName::new("GtuZGmN-tKw".parse().expect("NID"), "A", "B");
        let mut hle = Hle::new();
        let real = hle.register_named(
            "sceNpSessionSignalingCreateContext",
            "A",
            "B",
            Box::new(ReturnValue(7)),
        );
        let mut interpreter = Interpreter::new();
        let report = hle
            .attach_with_traps(&mut image, &mut interpreter)
            .expect("attach");
        assert_eq!(report.bound, 1);
        assert_eq!(report.traps, 0);
        let token = image.arena.read(0x1000, 8).expect("bound slot");
        assert_eq!(token, &real.to_le_bytes());

        // A second image import with no handler becomes one trap slot, not a real provider.
        let mut missing = image_with_import();
        let other = SceImport {
            symbol_index: 2,
            nid: Nid::for_name("notProvided"),
            library_code: "A".to_owned(),
            module_code: "B".to_owned(),
        };
        missing.imports.push(LoadedImport {
            offset: 0x1008,
            import: other,
        });
        let mut hle = Hle::new();
        let mut interpreter = Interpreter::new();
        let report = hle
            .attach_with_traps(&mut missing, &mut interpreter)
            .expect("traps");
        assert_eq!(report.bound, 0);
        assert_eq!(report.traps, 2);
        assert!(hle.token(&name).is_none());
        let slot = missing.arena.read(0x1000, 8).expect("trap slot");
        assert_ne!(slot, &0_u64.to_le_bytes());
        assert_ne!(missing.arena.read(0x1008, 8).expect("trap slot"), slot);
    }

    #[test]
    fn a_data_export_binds_its_guest_address_and_counts_as_a_provider() {
        let mut image = image_with_import();
        let name = ImportName::new("GtuZGmN-tKw".parse().expect("NID"), "A", "B");
        let mut hle = Hle::new();
        hle.register_data(name.clone(), 0x80);
        assert!(hle.has_provider(&name));
        let mut interpreter = Interpreter::new();
        let report = hle
            .attach_with_traps(&mut image, &mut interpreter)
            .expect("data attach");
        assert_eq!(report.bound, 1);
        assert_eq!(report.traps, 0);
        assert_eq!(
            image.arena.read(0x1000, 8).expect("data slot"),
            &0x80_u64.to_le_bytes()
        );
    }

    #[test]
    fn an_unresolved_trap_names_identity_return_and_arguments() {
        let mut trap = UnresolvedTrap {
            identity: "abc#B#C".to_owned(),
        };
        let mut state = GuestState::at(0x1234);
        state.registers[GuestState::RDI] = 1;
        state.registers[GuestState::RSI] = 2;
        state.registers[GuestState::RDX] = 3;
        state.registers[GuestState::RCX] = 4;
        state.registers[GuestState::R8] = 5;
        state.registers[GuestState::R9] = 6;
        let error = trap.call(0, &mut state).unwrap_err();
        let CpuError::Host(message) = error else {
            panic!("trap must be a host error");
        };
        assert!(message.starts_with("unresolved import trap: abc#B#C"));
        assert!(message.contains("guest return 0x1234"));
        assert!(message.contains("args=[0x1, 0x2, 0x3, 0x4, 0x5, 0x6]"));
    }
}
