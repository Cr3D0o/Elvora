//! Export directories of loaded images, and name/ordinal resolution across them.
//!
//! An Xbox title does not only call the GDK: it also calls the DLLs shipped beside it
//! (`MSVCP140.dll`, `VCRUNTIME140.dll`, `Bink2Scarlett.dll`, `libHttpClient.GDK.dll`, ...). Those
//! calls are real guest code, so the only honest binding is the address of the export inside the
//! loaded image. This module reads the export table of a mapped PE and answers
//! `(module, name | ordinal) -> guest address`.
//!
//! Everything is bounded: the number of exports, the length of a name, and the length of a
//! forwarder chain. A malformed table is an error naming the field, never a silently empty
//! result, and a forwarded export is followed only through images that are actually loaded — an
//! unloaded target is reported, not guessed.
//!
//! Export names are matched case-sensitively, as Windows does. Module names are compared through
//! [`crate::gdk::normalize_module`], so `MSVCP140.dll` and `msvcp140` name the same image.

use crate::gdk;
use crate::pe_view::PeView;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fmt;

/// Export entries read from one image. A table longer than this is refused.
pub const MAX_EXPORTS: usize = 131_072;
/// Longest export or forwarder name read.
pub const MAX_NAME: usize = 512;
/// How many forwarded images may be followed before the chain is refused.
pub const MAX_FORWARD_DEPTH: usize = 8;

/// A symbol identity in an export or import table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolRef<'a> {
    Name(&'a str),
    Ordinal(u16),
}

impl SymbolRef<'_> {
    pub fn display(&self) -> String {
        match self {
            Self::Name(name) => (*name).to_owned(),
            Self::Ordinal(ordinal) => format!("#{ordinal}"),
        }
    }
}

/// Where an export entry points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportTarget {
    /// An RVA inside the exporting image.
    Rva(u32),
    /// `DllName.FunctionName` (or `DllName.#12`), resolved when the target image is loaded.
    Forwarder(String),
}

/// One export entry, in ordinal order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportEntry {
    /// The published name, or `None` for an ordinal-only export.
    pub name: Option<String>,
    pub ordinal: u16,
    pub target: ExportTarget,
}

/// The export table of one image.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportTable {
    /// The module name the export directory publishes, when it names one. A title image uses it
    /// to answer an import that points back at the executable.
    pub module_name: Option<String>,
    pub entries: Vec<ExportEntry>,
    pub named: usize,
    pub ordinal_only: usize,
    pub forwarders: usize,
    /// Additional names for an entry that already has a primary name (`ordinal, name`). The PE
    /// format allows several names to publish one function; both must resolve. The alias carries
    /// its **ordinal**, not its address-table index, because a zero-RVA hole is not published and
    /// `entries` is therefore compacted.
    pub aliases: Vec<(u16, String)>,
    /// Names published twice with the same spelling. The first is kept and the count is reported.
    pub duplicates: usize,
}

#[derive(Debug)]
pub enum ExportError {
    Malformed(String),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ExportError {}

/// Reads the export directory of a PE image.
///
/// An image with no export directory yields an empty table; an export directory that is present
/// but cannot be read is an error, because "present and broken" must not look like "not a
/// library".
pub fn parse(view: &PeView<'_>) -> Result<ExportTable, ExportError> {
    let mut table = ExportTable::default();
    let Some((directory_rva, directory_size)) = view.export_directory() else {
        return Ok(table);
    };
    if directory_size < 40 {
        return Err(ExportError::Malformed(format!(
            "the export directory is {directory_size} bytes, shorter than its 40-byte header"
        )));
    }
    let field = |offset: u32| {
        directory_rva
            .checked_add(offset)
            .and_then(|rva| view.u32(rva))
            .ok_or_else(|| {
                ExportError::Malformed(format!(
                    "the export directory at RVA 0x{directory_rva:x} is truncated at +0x{offset:x}"
                ))
            })
    };
    let module_name_rva = field(12)?;
    let module_name = if module_name_rva == 0 {
        None
    } else {
        view.name_at(module_name_rva, MAX_NAME)
    };
    let ordinal_base = field(16)?;
    let function_count = field(20)?;
    let name_count = field(24)?;
    let functions_rva = field(28)?;
    let names_rva = field(32)?;
    let ordinals_rva = field(36)?;

    let functions = usize::try_from(function_count)
        .map_err(|_| ExportError::Malformed("the export count is too large".to_owned()))?;
    if functions > MAX_EXPORTS {
        return Err(ExportError::Malformed(format!(
            "the image declares {functions} exports, over the {MAX_EXPORTS} limit"
        )));
    }
    let names = usize::try_from(name_count)
        .map_err(|_| ExportError::Malformed("the export name count is too large".to_owned()))?;
    if names > functions {
        return Err(ExportError::Malformed(format!(
            "the image publishes {names} names for {functions} export entries"
        )));
    }
    if functions > 0 {
        let bytes = functions
            .checked_mul(4)
            .ok_or_else(|| ExportError::Malformed("the export count overflows".to_owned()))?;
        if functions_rva == 0 || !view.image_range(functions_rva, bytes) {
            return Err(ExportError::Malformed(format!(
                "the export address table at RVA 0x{functions_rva:x} ({bytes} bytes) is outside the image"
            )));
        }
    }
    if names > 0 {
        if names_rva == 0 || !view.image_range(names_rva, names.saturating_mul(4)) {
            return Err(ExportError::Malformed(format!(
                "the export name table at RVA 0x{names_rva:x} is outside the image"
            )));
        }
        if ordinals_rva == 0 || !view.image_range(ordinals_rva, names.saturating_mul(2)) {
            return Err(ExportError::Malformed(format!(
                "the export ordinal table at RVA 0x{ordinals_rva:x} is outside the image"
            )));
        }
    }

    // Names are indexed by their function entry, so an unnamed slot stays ordinal-only. A second
    // name for the same entry is a legal alias, not a duplicate; only the same spelling twice is.
    let mut name_by_entry: HashMap<usize, String> = HashMap::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut aliases: Vec<(u16, String)> = Vec::new();
    for index in 0..names {
        let at = names_rva
            .checked_add((index * 4) as u32)
            .ok_or_else(|| ExportError::Malformed("the export name table overflows".to_owned()))?;
        let name_rva = view.u32(at).ok_or_else(|| {
            ExportError::Malformed(format!("export name {index} is truncated at RVA 0x{at:x}"))
        })?;
        let ordinal_at = ordinals_rva
            .checked_add((index * 2) as u32)
            .ok_or_else(|| {
                ExportError::Malformed("the export ordinal table overflows".to_owned())
            })?;
        let entry = usize::from(view.u16(ordinal_at).ok_or_else(|| {
            ExportError::Malformed(format!(
                "export ordinal {index} is truncated at RVA 0x{ordinal_at:x}"
            ))
        })?);
        if entry >= functions {
            return Err(ExportError::Malformed(format!(
                "export name {index} points at entry {entry}, past the {functions} entries"
            )));
        }
        let name = view.name_at(name_rva, MAX_NAME).ok_or_else(|| {
            ExportError::Malformed(format!(
                "export name {index} at RVA 0x{name_rva:x} is unreadable"
            ))
        })?;
        if !seen_names.insert(name.clone()) {
            table.duplicates += 1;
            continue;
        }
        match name_by_entry.entry(entry) {
            Entry::Vacant(slot) => {
                slot.insert(name);
            }
            Entry::Occupied(_) => {
                let ordinal = ordinal_base
                    .checked_add(entry as u32)
                    .and_then(|ordinal| u16::try_from(ordinal).ok())
                    .ok_or_else(|| {
                        ExportError::Malformed(format!(
                            "alias for export entry {entry} has an ordinal past 65535"
                        ))
                    })?;
                aliases.push((ordinal, name));
            }
        }
    }

    let directory_end = directory_rva.saturating_add(directory_size);
    for index in 0..functions {
        let at = functions_rva
            .checked_add((index * 4) as u32)
            .ok_or_else(|| {
                ExportError::Malformed("the export address table overflows".to_owned())
            })?;
        let rva = view.u32(at).ok_or_else(|| {
            ExportError::Malformed(format!("export entry {index} is truncated at RVA 0x{at:x}"))
        })?;
        if rva == 0 {
            // An unused slot. It still consumes an ordinal, but publishes nothing.
            continue;
        }
        let name = name_by_entry.remove(&index);
        let ordinal = ordinal_base
            .checked_add(index as u32)
            .and_then(|ordinal| u16::try_from(ordinal).ok())
            .ok_or_else(|| {
                ExportError::Malformed(format!("export entry {index} has an ordinal past 65535"))
            })?;
        let target = if rva >= directory_rva && rva < directory_end {
            let text = view.name_at(rva, MAX_NAME).ok_or_else(|| {
                ExportError::Malformed(format!(
                    "the forwarder for export entry {index} at RVA 0x{rva:x} is unreadable"
                ))
            })?;
            table.forwarders += 1;
            ExportTarget::Forwarder(text)
        } else {
            if !view.image_range(rva, 1) {
                return Err(ExportError::Malformed(format!(
                    "export entry {index} points at RVA 0x{rva:x}, outside the image"
                )));
            }
            ExportTarget::Rva(rva)
        };
        if name.is_some() {
            table.named += 1;
        } else {
            table.ordinal_only += 1;
        }
        table.entries.push(ExportEntry {
            name,
            ordinal,
            target,
        });
    }
    table.aliases = aliases;
    table.module_name = module_name;
    Ok(table)
}

/// A resolved export: a real guest address in a loaded image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedExport {
    pub address: u64,
    /// The image that actually holds the code, after following any forwarder.
    pub module: String,
    /// The export name at the final image, or `#ordinal`.
    pub symbol: String,
    /// True when at least one forwarder was followed.
    pub forwarded: bool,
}

/// The answer to an export lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    Found(ResolvedExport),
    /// The module is loaded but does not publish that symbol.
    Missing,
    /// No image with that module name was loaded.
    ModuleAbsent,
    /// The export is a forwarder whose target cannot be resolved, with the reason.
    Forwarder(String),
}

#[derive(Clone, Debug)]
struct ModuleExports {
    module: String,
    file: String,
    image_base: u64,
    entries: Vec<ExportEntry>,
    by_name: HashMap<String, usize>,
    by_ordinal: HashMap<u16, usize>,
}

/// The export tables of every loaded image, keyed by module name.
#[derive(Clone, Debug, Default)]
pub struct ExportIndex {
    modules: Vec<ModuleExports>,
    by_module: HashMap<String, usize>,
}

impl ExportIndex {
    /// Adds one image's exports. Returns false when a module with that name is already indexed.
    pub fn insert(
        &mut self,
        module: &str,
        file: &str,
        image_base: u64,
        table: ExportTable,
    ) -> bool {
        let key = gdk::normalize_module(module);
        if key.is_empty() || self.by_module.contains_key(&key) {
            return false;
        }
        let mut by_name = HashMap::with_capacity(table.named);
        let mut by_ordinal = HashMap::with_capacity(table.entries.len());
        for (index, entry) in table.entries.iter().enumerate() {
            // The first entry wins a duplicate ordinal; `parse` reports duplicate names.
            if let Some(name) = &entry.name {
                by_name.entry(name.clone()).or_insert(index);
            }
            by_ordinal.entry(entry.ordinal).or_insert(index);
        }
        // An alias publishes the same function under a second name. Resolving it through the
        // ordinal map keeps the compaction of `entries` (zero-RVA slots are dropped) irrelevant.
        for (ordinal, name) in table.aliases.iter() {
            if let Some(index) = by_ordinal.get(ordinal) {
                by_name.entry(name.clone()).or_insert(*index);
            }
        }
        self.by_module.insert(key, self.modules.len());
        self.modules.push(ModuleExports {
            module: gdk::normalize_module(module),
            file: file.to_owned(),
            image_base,
            entries: table.entries,
            by_name,
            by_ordinal,
        });
        true
    }

    pub fn contains_module(&self, module: &str) -> bool {
        self.by_module.contains_key(&gdk::normalize_module(module))
    }

    /// Removes one image's exports. A support image that fails after it was indexed must not leave
    /// addresses behind that point into guest memory that has since been unmapped.
    pub fn remove(&mut self, module: &str) -> bool {
        let key = gdk::normalize_module(module);
        let Some(index) = self.by_module.remove(&key) else {
            return false;
        };
        self.modules.remove(index);
        self.by_module.clear();
        for (position, image) in self.modules.iter().enumerate() {
            self.by_module.insert(image.module.clone(), position);
        }
        true
    }

    /// The number of loaded images with an export table.
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Resolves a named export in the image mapped at `image_base`, if that image publishes
    /// it. Used for data exports of the title itself, whose module name is not known to the
    /// runtime.
    pub fn lookup_in_image(&self, image_base: u64, name: &str) -> Option<u64> {
        for image in &self.modules {
            if image.image_base != image_base {
                continue;
            }
            let index = *image.by_name.get(name)?;
            if let ExportTarget::Rva(rva) = &image.entries[index].target {
                return image.image_base.checked_add(u64::from(*rva));
            }
        }
        None
    }

    /// Resolves a symbol, following forwarded exports through loaded images.
    pub fn lookup(&self, module: &str, symbol: SymbolRef<'_>) -> Lookup {
        let mut visited: Vec<String> = Vec::new();
        self.lookup_chain(module, symbol, 0, &mut visited)
    }

    fn lookup_chain(
        &self,
        module: &str,
        symbol: SymbolRef<'_>,
        depth: usize,
        visited: &mut Vec<String>,
    ) -> Lookup {
        if depth > MAX_FORWARD_DEPTH {
            return Lookup::Forwarder(format!(
                "the forwarder chain is deeper than {MAX_FORWARD_DEPTH} image(s)"
            ));
        }
        let key = gdk::normalize_module(module);
        let Some(index) = self.by_module.get(&key) else {
            return Lookup::ModuleAbsent;
        };
        let image = &self.modules[*index];
        let entry = match symbol {
            SymbolRef::Name(name) => image.by_name.get(name).copied(),
            SymbolRef::Ordinal(ordinal) => image.by_ordinal.get(&ordinal).copied(),
        };
        let Some(entry) = entry else {
            return Lookup::Missing;
        };
        let export = &image.entries[entry];
        match &export.target {
            ExportTarget::Rva(rva) => {
                let Some(address) = image.image_base.checked_add(u64::from(*rva)) else {
                    return Lookup::Forwarder(format!(
                        "the export {}!{} address overflows the guest",
                        image.file,
                        symbol.display()
                    ));
                };
                Lookup::Found(ResolvedExport {
                    address,
                    module: image.module.clone(),
                    symbol: symbol.display(),
                    forwarded: depth > 0,
                })
            }
            ExportTarget::Forwarder(text) => {
                let Some((target_module, target_symbol)) = parse_forwarder(text) else {
                    return Lookup::Forwarder(format!(
                        "the export {}!{} forwards to an unreadable target {text:?}",
                        image.file,
                        symbol.display()
                    ));
                };
                let visit = format!("{key}!{}", symbol.display());
                if visited.iter().any(|seen| seen == &visit) || visited.len() >= MAX_FORWARD_DEPTH {
                    return Lookup::Forwarder(format!(
                        "the forwarder chain from {}!{} forms a cycle",
                        image.file,
                        symbol.display()
                    ));
                }
                visited.push(visit);
                self.lookup_chain(target_module, target_symbol, depth + 1, visited)
            }
        }
    }

    /// A compact listing used by the loader report.
    pub fn render(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for image in &self.modules {
            let _ = writeln!(
                out,
                "  {} <- {} at 0x{:x} ({} export(s))",
                image.module,
                image.file,
                image.image_base,
                image.entries.len()
            );
        }
        out
    }
}

/// Splits `DllName.FunctionName` at the last dot, which is how Windows reads a forwarder.
///
/// The last dot matters: `api-ms-win-crt-runtime-l1-1-0.dll.exit` names the module
/// `api-ms-win-crt-runtime-l1-1-0.dll` and the export `exit`.
fn parse_forwarder(text: &str) -> Option<(&str, SymbolRef<'_>)> {
    let (module, symbol) = text.rsplit_once('.')?;
    if module.is_empty() || symbol.is_empty() {
        return None;
    }
    let symbol = match symbol.strip_prefix('#') {
        Some(ordinal) => SymbolRef::Ordinal(ordinal.parse().ok()?),
        None => SymbolRef::Name(symbol),
    };
    Some((module, symbol))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xbox_detect::pe;

    const BASE: u64 = 0x1_8000_0000;

    fn put16(bytes: &mut [u8], at: usize, value: u16) {
        bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    /// A PE32+ image with a 0x1000-byte `.rdata` at RVA 0x1000 holding a small export table:
    ///
    /// * name `ExportedA`, ordinal 7, function RVA 0x11f0
    /// * name `Forwarded`, ordinal 8, forwarder `other.dll.Target`
    /// * an unused function slot at ordinal 9
    ///
    /// Setting `override_forwarder` replaces the forwarder text.
    fn fixture_image(forwarder: &str) -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x1200];
        put(&mut bytes, 0, b"MZ");
        put32(&mut bytes, 0x3C, 0x80);
        put(&mut bytes, 0x80, b"PE\0\0");
        put16(&mut bytes, 0x84, 0x8664);
        put16(&mut bytes, 0x86, 1);
        put16(&mut bytes, 0x94, 0xF0);
        put16(&mut bytes, 0x96, 0x2000); // IMAGE_FILE_DLL
        let optional = 0x98;
        put16(&mut bytes, optional, 0x20B);
        put32(&mut bytes, optional + 16, 0x1010);
        put32(&mut bytes, optional + 24, BASE as u32);
        put32(&mut bytes, optional + 28, (BASE >> 32) as u32);
        put32(&mut bytes, optional + 56, 0x3000);
        put32(&mut bytes, optional + 60, 0x200);
        put16(&mut bytes, optional + 68, 2);
        put32(&mut bytes, optional + 108, 16);
        // Export directory: RVA 0x1000, size 0x100.
        put32(&mut bytes, optional + 112, 0x1000);
        put32(&mut bytes, optional + 116, 0x100);

        let section = optional + 0xF0;
        put(&mut bytes, section, b".rdata");
        put32(&mut bytes, section + 8, 0x1000);
        put32(&mut bytes, section + 12, 0x1000);
        put32(&mut bytes, section + 16, 0x1000);
        put32(&mut bytes, section + 20, 0x200);
        put32(&mut bytes, section + 36, 0x4000_0040);

        // Section bytes start at file offset 0x200 == RVA 0x1000.
        let rva = |value: u32| 0x200 + (value as usize - 0x1000);
        // Export directory header.
        put32(&mut bytes, rva(0x1000) + 12, 0x1120); // image name RVA
        put32(&mut bytes, rva(0x1000) + 16, 7); // ordinal base
        put32(&mut bytes, rva(0x1000) + 20, 3); // functions
        put32(&mut bytes, rva(0x1000) + 24, 3); // names (one is an alias of entry 0)
        put32(&mut bytes, rva(0x1000) + 28, 0x1040); // address table
        put32(&mut bytes, rva(0x1000) + 32, 0x1050); // name pointers
        put32(&mut bytes, rva(0x1000) + 36, 0x1060); // ordinals
        put32(&mut bytes, rva(0x1040), 0x11f0); // ExportedA
        put32(&mut bytes, rva(0x1044), 0x10c0); // Forwarded
        put32(&mut bytes, rva(0x1048), 0); // unused
        put32(&mut bytes, rva(0x1050), 0x1080); // "ExportedA"
        put32(&mut bytes, rva(0x1054), 0x10a0); // "Forwarded"
        put32(&mut bytes, rva(0x1058), 0x1140); // "ExportedAlias" -> entry 0 as well
        put16(&mut bytes, rva(0x1060), 0);
        put16(&mut bytes, rva(0x1062), 1);
        put16(&mut bytes, rva(0x1064), 0);
        put(&mut bytes, rva(0x1080), b"ExportedA\0");
        put(&mut bytes, rva(0x10a0), b"Forwarded\0");
        put(&mut bytes, rva(0x1140), b"ExportedAlias\0");
        put(&mut bytes, rva(0x10c0), forwarder.as_bytes());
        bytes[rva(0x10c0) + forwarder.len()] = 0;
        put(&mut bytes, rva(0x1120), b"fixture.dll\0");
        bytes[rva(0x11f0)] = 0xc3;
        bytes
    }

    fn table(forwarder: &str) -> ExportTable {
        let bytes = fixture_image(forwarder);
        let image = pe::read_bytes(&bytes).expect("parse").expect("PE");
        let view = PeView::new(&bytes, &image);
        parse(&view).expect("export table")
    }

    #[test]
    fn reads_named_and_unnamed_exports_with_their_ordinals() {
        let table = table("other.dll.Target");
        assert_eq!(table.entries.len(), 2, "the unused slot publishes nothing");
        assert_eq!(table.named, 2);
        assert_eq!(table.ordinal_only, 0);
        assert_eq!(table.forwarders, 1);
        assert_eq!(table.module_name.as_deref(), Some("fixture.dll"));
        assert_eq!(
            table.aliases,
            vec![(7, "ExportedAlias".to_owned())],
            "a second name for one entry is a legal alias, carried by ordinal"
        );
        assert_eq!(table.duplicates, 0);
        assert_eq!(
            table.entries[0],
            ExportEntry {
                name: Some("ExportedA".to_owned()),
                ordinal: 7,
                target: ExportTarget::Rva(0x11f0),
            }
        );
        assert_eq!(
            table.entries[1],
            ExportEntry {
                name: Some("Forwarded".to_owned()),
                ordinal: 8,
                target: ExportTarget::Forwarder("other.dll.Target".to_owned()),
            }
        );
    }

    #[test]
    fn the_coff_dll_flag_is_visible() {
        let bytes = fixture_image("other.dll.Target");
        let image = pe::read_bytes(&bytes).expect("parse").expect("PE");
        let view = PeView::new(&bytes, &image);
        assert_eq!(
            view.file_characteristics().map(|f| f & 0x2000),
            Some(0x2000)
        );
    }

    #[test]
    fn an_index_resolves_a_name_and_an_ordinal_to_a_guest_address() {
        let mut index = ExportIndex::default();
        assert!(index.insert(
            "fixture.dll",
            "fixture.dll",
            BASE,
            table("other.dll.Target")
        ));
        assert!(!index.insert(
            "fixture.dll",
            "fixture.dll",
            BASE,
            table("other.dll.Target")
        ));
        assert_eq!(
            index.lookup("FIXTURE.DLL", SymbolRef::Name("ExportedA")),
            Lookup::Found(ResolvedExport {
                address: BASE + 0x11f0,
                module: "fixture".to_owned(),
                symbol: "ExportedA".to_owned(),
                forwarded: false,
            })
        );
        assert_eq!(
            index.lookup("fixture", SymbolRef::Ordinal(7)),
            Lookup::Found(ResolvedExport {
                address: BASE + 0x11f0,
                module: "fixture".to_owned(),
                symbol: "#7".to_owned(),
                forwarded: false,
            })
        );
        // The alias name resolves to the same function as the primary name, and the answer keeps
        // the name the caller asked for.
        assert_eq!(
            index.lookup("fixture", SymbolRef::Name("ExportedAlias")),
            Lookup::Found(ResolvedExport {
                address: BASE + 0x11f0,
                module: "fixture".to_owned(),
                symbol: "ExportedAlias".to_owned(),
                forwarded: false,
            })
        );
        assert_eq!(
            index.lookup("fixture", SymbolRef::Ordinal(9)),
            Lookup::Missing,
            "the unused slot is not an export"
        );
        assert_eq!(
            index.lookup("not-loaded.dll", SymbolRef::Name("ExportedA")),
            Lookup::ModuleAbsent
        );
    }

    #[test]
    fn an_alias_still_resolves_when_the_address_table_has_a_hole() {
        // Entries 7 and 9 are published; 8 is a zero-RVA hole and is therefore absent from the
        // compacted `entries` vector. An alias carried by ordinal must still find entry 9.
        let table = ExportTable {
            entries: vec![
                ExportEntry {
                    name: Some("First".to_owned()),
                    ordinal: 7,
                    target: ExportTarget::Rva(0x1000),
                },
                ExportEntry {
                    name: Some("Third".to_owned()),
                    ordinal: 9,
                    target: ExportTarget::Rva(0x2000),
                },
            ],
            named: 2,
            aliases: vec![(9, "ThirdAlias".to_owned())],
            ..ExportTable::default()
        };
        let mut index = ExportIndex::default();
        index.insert("holes.dll", "holes.dll", BASE, table);
        assert_eq!(
            index.lookup("holes", SymbolRef::Name("ThirdAlias")),
            Lookup::Found(ResolvedExport {
                address: BASE + 0x2000,
                module: "holes".to_owned(),
                symbol: "ThirdAlias".to_owned(),
                forwarded: false,
            })
        );
        assert_eq!(
            index.lookup("holes", SymbolRef::Ordinal(8)),
            Lookup::Missing
        );
    }

    #[test]
    fn removing_an_image_drops_its_exports_and_reindexes_the_rest() {
        let mut index = ExportIndex::default();
        index.insert(
            "fixture.dll",
            "fixture.dll",
            BASE,
            table("other.dll.ExportedA"),
        );
        index.insert(
            "other.dll",
            "other.dll",
            0x1_9000_0000,
            table("nowhere.Thing"),
        );
        assert!(index.remove("FIXTURE.DLL"));
        assert!(!index.remove("fixture.dll"));
        assert_eq!(
            index.lookup("fixture.dll", SymbolRef::Name("ExportedA")),
            Lookup::ModuleAbsent
        );
        assert_eq!(index.len(), 1);
        assert_eq!(
            index.lookup("other.dll", SymbolRef::Name("ExportedA")),
            Lookup::Found(ResolvedExport {
                address: 0x1_9000_11f0,
                module: "other".to_owned(),
                symbol: "ExportedA".to_owned(),
                forwarded: false,
            })
        );
    }

    #[test]
    fn a_forwarder_is_followed_into_the_target_image() {
        let mut index = ExportIndex::default();
        index.insert(
            "fixture.dll",
            "fixture.dll",
            BASE,
            table("other.dll.ExportedA"),
        );
        index.insert(
            "other.dll",
            "other.dll",
            0x1_9000_0000,
            table("nowhere.Thing"),
        );
        assert_eq!(
            index.lookup("fixture", SymbolRef::Name("Forwarded")),
            Lookup::Found(ResolvedExport {
                address: 0x1_9000_11f0,
                module: "other".to_owned(),
                symbol: "ExportedA".to_owned(),
                forwarded: true,
            }),
            "ExportedA is the first entry of the second image: ordinal 7 -> RVA 0x11f0"
        );
    }

    #[test]
    fn an_unloaded_forwarder_target_is_reported_not_guessed() {
        let mut index = ExportIndex::default();
        index.insert(
            "fixture.dll",
            "fixture.dll",
            BASE,
            table("missing.dll.ExportedA"),
        );
        assert_eq!(
            index.lookup("fixture", SymbolRef::Name("Forwarded")),
            Lookup::ModuleAbsent
        );
    }

    #[test]
    fn a_forwarder_cycle_is_refused() {
        let mut index = ExportIndex::default();
        index.insert(
            "fixture.dll",
            "fixture.dll",
            BASE,
            table("other.dll.Forwarded"),
        );
        index.insert(
            "other.dll",
            "other.dll",
            0x1_9000_0000,
            table("fixture.dll.Forwarded"),
        );
        match index.lookup("fixture", SymbolRef::Name("Forwarded")) {
            Lookup::Forwarder(reason) => assert!(reason.contains("cycle"), "{reason}"),
            other => panic!("expected a refused cycle, got {other:?}"),
        }
    }

    #[test]
    fn an_export_table_outside_the_image_is_refused() {
        let mut bytes = fixture_image("other.dll.Target");
        // Point the name table at an RVA past SizeOfImage.
        put32(&mut bytes, 0x200 + 32, 0x9000);
        let image = pe::read_bytes(&bytes).expect("parse").expect("PE");
        let view = PeView::new(&bytes, &image);
        let error = parse(&view).expect_err("an out-of-image name table must be refused");
        assert!(error.to_string().contains("name table"), "{error}");
    }

    #[test]
    fn a_forwarder_text_is_split_at_the_last_dot() {
        assert_eq!(
            parse_forwarder("api-ms-win-crt-runtime-l1-1-0.dll.exit"),
            Some(("api-ms-win-crt-runtime-l1-1-0.dll", SymbolRef::Name("exit")))
        );
        assert_eq!(
            parse_forwarder("WS2_32.#23"),
            Some(("WS2_32", SymbolRef::Ordinal(23)))
        );
        assert_eq!(parse_forwarder("nodot"), None);
        assert_eq!(parse_forwarder(".leading"), None);
    }
}
