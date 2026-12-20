//! Loading the title's shipped support DLLs into the same guest space.
//!
//! A real Xbox title is not a single image. It imports `MSVCP140.dll`, `VCRUNTIME140.dll`,
//! `Bink2Scarlett.dll`, `libHttpClient.GDK.dll` and a dozen more that ship beside it inside the
//! package. Those imports are guest code, so the honest answer is to map each DLL at a guest base,
//! apply its relocations, resolve its own imports, and record where its exports really are. After
//! this pass, [`crate::imports::bind`] can point the title's IAT at the DLL's code instead of at a
//! diagnostic probe.
//!
//! The loader is depth-first, like the Windows loader: a DLL's dependencies are mapped before its
//! own imports are bound. A cycle is safe because a module enters the export index as soon as it is
//! mapped. Every failure is per image and explicit: a file that cannot be found is `missing`, a
//! file that is not a loadable x64 DLL is `skipped` with the reason, and neither is ever reported
//! as loaded.
//!
//! Nothing here invents a module. A DLL is only loaded when a file with that name exists in one of
//! the configured search directories; GDK modules keep their existing host providers, and a module
//! with no image and no provider stays unresolved.

use crate::exports::{self, ExportIndex};
use crate::gdk;
use crate::imports::{self, ImportOptions, ImportReport};
use crate::pe_view::PeView;
use crate::relocations::{self, RelocationOptions};
use crate::section_stream::SectionStream;
use crate::tls::TlsRegistry;
use arcane_mem::{GuestSpace, Protection, RegionKind};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use xbox_detect::memory::{self, Protection as PlanProtection};
use xbox_detect::pe;

/// A support image is loaded at a 64 KiB boundary, the allocation granularity the package uses.
const IMAGE_ALIGN: u64 = 0x1_0000;
/// How many images one load may map, so a pathological import graph cannot exhaust the host.
pub const MAX_SUPPORT_IMAGES: usize = 64;
/// How deep the dependency walk may go.
pub const MAX_SUPPORT_DEPTH: usize = 8;
/// `IMAGE_FILE_DLL`.
const IMAGE_FILE_DLL: u16 = 0x2000;
/// Largest image this loader will map. The package's DLLs are all under 1 MiB; the cap stops a
/// malformed `SizeOfImage` from turning an import-table name into a multi-gigabyte allocation.
pub const MAX_SUPPORT_IMAGE: u64 = 256 * 1024 * 1024;

/// The guest window support images may occupy.
///
/// It is a dedicated reservation placed after the GPU virtual-memory reserve. Mapping a DLL at its
/// preferred base (`0x180000000` for every image in this package) would otherwise land inside the
/// 48 GiB the D3D12 startup contract reserves for two 24 GiB allocations and fragment it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SupportWindow {
    pub start: u64,
    pub end: u64,
}

impl SupportWindow {
    pub fn contains(&self, start: u64, len: u64) -> bool {
        start >= self.start && start.checked_add(len).is_some_and(|end| end <= self.end)
    }
}

/// Where to look for support images, and how many to load.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SupportOptions {
    /// Directories searched for a module by file name. Empty disables the support loader.
    pub search: Vec<PathBuf>,
    /// Maximum number of images; 0 means [`MAX_SUPPORT_IMAGES`].
    pub max_images: usize,
    /// The guest window images must be placed in. `None` uses the whole guest space, which is only
    /// appropriate for a test that owns the space.
    pub window: Option<SupportWindow>,
    /// Install each image's TLS directory. Off by default: installing TLS for two shipped images
    /// currently stops the retail title's CRT initialisation at instruction 155, and the cause is
    /// not yet isolated. The offline loader tests exercise the path explicitly.
    pub install_tls: bool,
}

impl SupportOptions {
    fn limit(&self) -> usize {
        if self.max_images == 0 {
            MAX_SUPPORT_IMAGES
        } else {
            self.max_images
        }
    }
}

/// One loaded support image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupportImage {
    pub module: String,
    pub file: String,
    pub guest_base: u64,
    pub preferred_base: u64,
    pub image_size: u64,
    /// True when the image was mapped away from its preferred base and its relocations applied.
    pub relocated: bool,
    pub exports: usize,
    pub forwarders: usize,
    /// True when the DLL declares a TLS directory.
    pub tls: bool,
    /// The process-wide TLS index this image owns, when its directory installed successfully.
    pub tls_index: Option<u32>,
    /// How many TLS callbacks the image registered.
    pub tls_callbacks: usize,
    /// The guest address of this image's TLS template, when installed.
    pub tls_template: Option<u64>,
    /// The guest address of the image's `AddressOfIndex` slot, when installed.
    pub tls_index_slot: Option<u64>,
    /// The module names this image imports, in table order. Dependencies load before it.
    pub dependencies: Vec<String>,
    /// False when the host refused execute permission for the image's code.
    pub execute_available: bool,
    /// The image's own imports, bound against the same providers as the title.
    pub imports: ImportReport,
}

/// A module that was requested but could not be loaded, with the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupportSkip {
    pub module: String,
    /// The lifecycle stage that failed: discovery, dependency, validate, map, relocate, exports,
    /// imports, protect or tls.
    pub stage: &'static str,
    pub reason: String,
}

/// The result of one support-loading pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SupportReport {
    pub images: Vec<SupportImage>,
    /// Modules with no image in any search directory. They are not failures by themselves: the
    /// title's own import report already counts their imports as unresolved or missing-module.
    pub missing: Vec<String>,
    pub skipped: Vec<SupportSkip>,
}

impl SupportReport {
    pub fn bound(&self) -> usize {
        self.images.iter().map(|image| image.imports.bound).sum()
    }

    pub fn partial(&self) -> usize {
        self.images.iter().map(|image| image.imports.partial).sum()
    }

    pub fn unresolved(&self) -> usize {
        self.images
            .iter()
            .map(|image| image.imports.unresolved)
            .sum()
    }

    /// Every loaded image has every import bound, and nothing was skipped.
    pub fn all_resolved(&self) -> bool {
        self.skipped.is_empty() && self.images.iter().all(|image| image.imports.all_resolved())
    }

    pub fn render(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "support images: {} loaded, {} import(s) bound, {} partial, {} unresolved, {} missing module(s), {} skipped",
            self.images.len(),
            self.bound(),
            self.partial(),
            self.unresolved(),
            self.missing.len(),
            self.skipped.len()
        );
        if !self.images.is_empty() {
            let order: Vec<&str> = self
                .images
                .iter()
                .map(|image| image.module.as_str())
                .collect();
            let _ = writeln!(out, "  support order: {}", order.join(" -> "));
        }
        for image in &self.images {
            let tls_note = match (image.tls_index, image.tls) {
                (Some(index), _) => format!(
                    ", TLS index {index} ({} callback(s), template {}, index slot {})",
                    image.tls_callbacks,
                    image
                        .tls_template
                        .map(|address| format!("0x{address:x}"))
                        .unwrap_or_else(|| "?".to_owned()),
                    image
                        .tls_index_slot
                        .map(|address| format!("0x{address:x}"))
                        .unwrap_or_else(|| "?".to_owned())
                ),
                (None, true) => {
                    ", TLS directory present, not initialised (pass --support-tls)".to_owned()
                }
                (None, false) => String::new(),
            };
            let dependency_note = if image.dependencies.is_empty() {
                String::new()
            } else {
                format!(", {} dependency module(s)", image.dependencies.len())
            };
            let _ = writeln!(
                out,
                "  {} <- {} base 0x{:x}{} image 0x{:x}, {} export(s){}{}; imports {} bound, {} unresolved{}",
                image.module,
                image.file,
                image.guest_base,
                if image.relocated { " (relocated)" } else { "" },
                image.image_size,
                image.exports,
                tls_note,
                dependency_note,
                image.imports.bound,
                image.imports.unresolved,
                if image.execute_available {
                    ""
                } else {
                    ", host execution unavailable"
                }
            );
        }
        if !self.skipped.is_empty() {
            let _ = writeln!(out, "  skipped:");
            for skip in &self.skipped {
                let _ = writeln!(out, "    {} [{}]: {}", skip.module, skip.stage, skip.reason);
            }
        }
        if !self.missing.is_empty() {
            let mut names = self.missing.clone();
            names.sort();
            names.dedup();
            let _ = writeln!(out, "  no image found for: {}", names.join(", "));
        }
        out
    }
}

struct Loader<'a> {
    space: &'a mut GuestSpace,
    index: &'a mut ExportIndex,
    options: &'a SupportOptions,
    probe: bool,
    report: SupportReport,
    /// Modules currently being loaded, so an import cycle does not recurse forever.
    loading: HashSet<String>,
    loaded: HashSet<String>,
    bump: Option<u64>,
    /// The process-wide TLS table. An image installs its template and index here after its
    /// sections are protected, so a failed image never leaves an index behind.
    tls: &'a mut TlsRegistry,
    /// The title loader's reusable section read buffer, shared across every loaded image.
    stream: &'a mut SectionStream,
}

/// Maps every support image the requested modules name, in dependency order.
///
/// `space` is the title's guest space: the images live in it, not in a second address model.
/// `index` receives each image's exports as soon as it is mapped, so a dependency cycle resolves.
pub fn load(
    space: &mut GuestSpace,
    index: &mut ExportIndex,
    requested: &[String],
    options: &SupportOptions,
    probe_unresolved: bool,
    tls: &mut TlsRegistry,
) -> SupportReport {
    let mut stream = SectionStream::new();
    load_with_stream(
        space,
        index,
        requested,
        options,
        probe_unresolved,
        tls,
        &mut stream,
    )
}

/// The loader-internal entry point, sharing the title loader's section stream buffer.
pub(crate) fn load_with_stream(
    space: &mut GuestSpace,
    index: &mut ExportIndex,
    requested: &[String],
    options: &SupportOptions,
    probe_unresolved: bool,
    tls: &mut TlsRegistry,
    stream: &mut SectionStream,
) -> SupportReport {
    if options.search.is_empty() {
        return SupportReport::default();
    }
    let mut loader = Loader {
        space,
        index,
        options,
        probe: probe_unresolved,
        report: SupportReport::default(),
        loading: HashSet::new(),
        loaded: HashSet::new(),
        bump: None,
        tls,
        stream,
    };
    for module in requested {
        loader.load_module(module, 0);
    }
    loader.report
}

impl Loader<'_> {
    fn load_module(&mut self, module: &str, depth: usize) {
        let key = gdk::normalize_module(module);
        if key.is_empty() || self.loaded.contains(&key) || self.loading.contains(&key) {
            return;
        }
        // A GDK module with no shipped image is answered by the host providers. When the package
        // really ships the image (`MSVCP140.dll` and the rest of the CRT are both host-provided
        // names and real files), the image wins: its exports are the ABI the title was built
        // against, and the host table only models a subset.
        let found = self.find_module(module);
        if found.is_none() && gdk::is_gdk_module(module) {
            return;
        }
        if self.report.images.len() >= self.options.limit() {
            self.report.skipped.push(SupportSkip {
                module: module.to_owned(),
                stage: "discovery",
                reason: format!("the load already holds {} image(s)", self.options.limit()),
            });
            return;
        }
        if depth >= MAX_SUPPORT_DEPTH {
            self.report.skipped.push(SupportSkip {
                module: module.to_owned(),
                stage: "dependency",
                reason: format!("the dependency chain is deeper than {MAX_SUPPORT_DEPTH} image(s)"),
            });
            return;
        }
        let Some(path) = found else {
            // One entry per module, however many imports name it.
            if !self
                .report
                .missing
                .iter()
                .any(|missing| missing.eq_ignore_ascii_case(module))
            {
                self.report.missing.push(module.to_owned());
            }
            return;
        };
        self.loading.insert(key.clone());
        let outcome = self.load_image(module, &key, &path, depth);
        self.loading.remove(&key);
        match outcome {
            Ok(()) => {
                self.loaded.insert(key);
            }
            Err((stage, reason)) => self.report.skipped.push(SupportSkip {
                module: module.to_owned(),
                stage,
                reason,
            }),
        }
    }

    /// Finds a module's file by name in the search directories.
    ///
    /// Only a single path component is accepted. An import table is untrusted input, and a module
    /// name like `..\\..\\evil.dll` must not become a path.
    fn find_module(&self, module: &str) -> Option<PathBuf> {
        if module.is_empty()
            || module.contains('/')
            || module.contains('\\')
            || module.contains("..")
            || module.contains(':')
        {
            return None;
        }
        let mut candidates = vec![module.to_owned()];
        if !module.to_ascii_lowercase().ends_with(".dll") {
            candidates.push(format!("{module}.dll"));
        }
        for directory in &self.options.search {
            let Ok(entries) = std::fs::read_dir(directory) else {
                continue;
            };
            let mut files: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .map(|entry| entry.path())
                .collect();
            files.sort();
            for file in files {
                let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if candidates
                    .iter()
                    .any(|candidate| name.eq_ignore_ascii_case(candidate))
                {
                    return Some(file);
                }
            }
        }
        None
    }

    fn load_image(
        &mut self,
        module: &str,
        key: &str,
        path: &Path,
        depth: usize,
    ) -> Result<(), (&'static str, String)> {
        let file = arcane_mem::MappedFile::open(path).map_err(|error| {
            (
                "validate",
                format!("cannot read {}: {error}", path.display()),
            )
        })?;
        let bytes = file.as_slice();
        let image = pe::read_bytes(bytes)
            .map_err(|error| ("validate", error.to_string()))?
            .ok_or_else(|| ("validate", "the file is not a PE image".to_owned()))?;
        let view = PeView::new(bytes, &image);
        let characteristics = view
            .file_characteristics()
            .ok_or_else(|| ("validate", "the COFF header is not readable".to_owned()))?;
        if characteristics & IMAGE_FILE_DLL == 0 {
            return Err(("validate", "the file is not marked as a DLL".to_owned()));
        }
        if !image.is_x86_64() || !image.is_64_bit {
            return Err((
                "validate",
                format!("machine 0x{:x} is not an x86-64 PE32+ image", image.machine),
            ));
        }
        let plan = memory::plan(&image).map_err(|error| ("map", error.to_string()))?;
        if plan.image_size > MAX_SUPPORT_IMAGE {
            return Err((
                "map",
                format!(
                    "the image declares 0x{:x} bytes, over the 0x{MAX_SUPPORT_IMAGE:x} limit",
                    plan.image_size
                ),
            ));
        }
        let size = plan.reservation_size.max(plan.image_size);
        let base = self.choose_base(plan.image_base, size).ok_or_else(|| {
            (
                "map",
                "no free guest range is large enough for the image".to_owned(),
            )
        })?;

        // The guest range and the extent actually mapped for it. `map` rounds a section up to a
        // guest page, and `protect` requires an exact region match, so the mapped extent is what
        // the protection pass must use.
        let mut mapped: Vec<(u64, u64)> = Vec::with_capacity(plan.regions.len());
        for region in &plan.regions {
            let len = region.end - region.start;
            let guest = base
                .checked_add(region.start - plan.image_base)
                .ok_or_else(|| ("map", format!("region {} overflows the guest", region.name)))?;
            let label = format!("{key} {}", region.name);
            // The section is mapped zero-filled and its file bytes are streamed into it through
            // the shared bounded buffer, so the mapped file's section pages never become resident.
            // A host buffer the size of the declared virtual section would let an untrusted image
            // ask for a multi-gigabyte allocation before anything is validated.
            let mapped_region = match self.space.map(
                guest,
                len,
                Protection::ReadWrite,
                RegionKind::Image,
                &label,
                None,
            ) {
                Ok(mapped_region) => mapped_region,
                Err(error) => {
                    self.unmap(&mapped);
                    return Err(("map", format!("cannot map {}: {error}", region.name)));
                }
            };
            mapped.push((mapped_region.start, mapped_region.len));
            if region.file_size > 0 {
                let start = usize::try_from(region.file_offset.unwrap_or(0)).map_err(|_| {
                    (
                        "map",
                        format!("region {} has an unreadable file offset", region.name),
                    )
                })?;
                let take = usize::try_from(region.file_size)
                    .unwrap_or(usize::MAX)
                    .min(usize::try_from(mapped_region.len).unwrap_or(usize::MAX));
                let end = start
                    .checked_add(take)
                    .filter(|end| *end <= bytes.len())
                    .ok_or_else(|| {
                        (
                            "map",
                            format!("region {} reads past the image file", region.name),
                        )
                    })?;
                if let Err(error) =
                    self.stream
                        .copy(&file, start, end - start, self.space, mapped_region.start)
                {
                    self.unmap(&mapped);
                    return Err(("map", format!("cannot install {}: {error}", region.name)));
                }
            }
        }

        // The image is mapped writable above, so relocation and IAT writes are legal here; the
        // planned protections are applied after binding, exactly as for the title image.
        if let Err(error) = relocations::apply(
            &view,
            base,
            plan.image_base,
            self.space,
            RelocationOptions {
                allow_unsupported: false,
            },
        ) {
            self.unmap(&mapped);
            return Err(("relocate", format!("relocations: {error}")));
        }
        let table = match exports::parse(&view) {
            Ok(table) => table,
            Err(error) => {
                self.unmap(&mapped);
                return Err(("exports", format!("exports: {error}")));
            }
        };
        let export_count = table.entries.len();
        let forwarders = table.forwarders;
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(key)
            .to_owned();
        if !self.index.insert(module, &file, base, table) {
            // Two files claiming one module name would make every later lookup ambiguous.
            self.unmap(&mapped);
            return Err((
                "exports",
                format!(
                    "{} is already indexed from another file",
                    gdk::normalize_module(module)
                ),
            ));
        }

        // Depth first: every dependency is mapped before this image's IAT is bound. The edges are
        // kept on the image record so the module graph can be inspected after the load.
        let dependencies = image.imports.clone();
        for dependency in &dependencies {
            self.load_module(dependency, depth + 1);
        }

        let stub_len = match imports::stub_bytes(&view) {
            Ok(bytes) => bytes.max(0x1000),
            Err(error) => {
                // The image is already in the export index; `abandon` removes it before the
                // guest ranges go away, so nothing can bind to an address that no longer exists.
                self.abandon(module, &mapped);
                return Err(("imports", format!("imports: {error}")));
            }
        };
        let stubs = match self.space.allocate(
            stub_len,
            0x1000,
            Protection::Read,
            RegionKind::Stub,
            &format!("{key} import stubs"),
        ) {
            Ok(region) => region,
            Err(error) => {
                self.abandon(module, &mapped);
                return Err(("imports", format!("import stubs: {error}")));
            }
        };
        let imports = match imports::bind(
            &view,
            base,
            stubs.start,
            stubs.len,
            self.space,
            ImportOptions {
                probe_unresolved: self.probe,
            },
            Some(&*self.index),
        ) {
            Ok(report) => report,
            Err(error) => {
                let _ = self.space.unmap(stubs.start);
                self.abandon(module, &mapped);
                return Err(("imports", format!("imports: {error}")));
            }
        };

        let mut execute_available = true;
        for ((guest, len), planned) in mapped.iter().zip(plan.regions.iter()) {
            let protection = plan_protection(planned.protection);
            if let Err(error) = self.space.protect(*guest, *len, protection) {
                if protection == Protection::ReadExecute {
                    // macOS can refuse PROT_EXEC. Keep the image readable and say so.
                    if self.space.protect(*guest, *len, Protection::Read).is_err() {
                        let _ = self.space.unmap(stubs.start);
                        self.abandon(module, &mapped);
                        return Err((
                            "protect",
                            format!("cannot protect {}: {error}", planned.name),
                        ));
                    }
                    execute_available = false;
                } else {
                    let _ = self.space.unmap(stubs.start);
                    self.abandon(module, &mapped);
                    return Err((
                        "protect",
                        format!("cannot protect {}: {error}", planned.name),
                    ));
                }
            }
        }

        // TLS is the last lifecycle step: the image is mapped, relocated, indexed, bound and
        // protected, so a template/index failure can abandon it without leaving an index behind.
        let tls_index = match if !self.options.install_tls {
            Ok(None)
        } else {
            self.tls
                .install(&view, plan.image_base, base, self.space, module)
        } {
            Ok(index) => index,
            Err(error) => {
                let _ = self.space.unmap(stubs.start);
                self.abandon(module, &mapped);
                return Err(("tls", format!("tls: {error}")));
            }
        };
        let tls_layout = tls_index.and_then(|index| self.tls.layout(index));
        let tls_callbacks = tls_layout.map(|layout| layout.callbacks.len()).unwrap_or(0);
        self.report.images.push(SupportImage {
            module: gdk::normalize_module(module),
            file,
            guest_base: base,
            preferred_base: plan.image_base,
            image_size: plan.image_size,
            relocated: base != plan.image_base,
            exports: export_count,
            forwarders,
            tls: image.tls_directory.is_some(),
            tls_index: tls_index.map(|index| index as u32),
            tls_callbacks,
            tls_template: tls_layout.map(|layout| layout.template.start),
            tls_index_slot: tls_layout.map(|layout| layout.index_slot),
            dependencies,
            execute_available,
            imports,
        });
        Ok(())
    }

    fn unmap(&mut self, mapped: &[(u64, u64)]) {
        for (start, _) in mapped {
            let _ = self.space.unmap(*start);
        }
    }

    /// Rolls a partially loaded image back: its exports leave the index **before** the guest
    /// ranges are unmapped, so no import can ever bind to an address that no longer exists.
    fn abandon(&mut self, module: &str, mapped: &[(u64, u64)]) {
        self.index.remove(module);
        self.unmap(mapped);
    }

    /// Prefers the image's own base **inside the configured window**, and otherwise takes the next
    /// free 64 KiB run in that window, so support images never interleave or leave the window.
    fn choose_base(&mut self, preferred: u64, len: u64) -> Option<u64> {
        let len = align_up(len, IMAGE_ALIGN)?;
        let (floor, ceiling) = match self.options.window {
            Some(window) => (window.start, window.end),
            None => (self.space.base(), self.space.end()),
        };
        if preferred.is_multiple_of(IMAGE_ALIGN)
            && preferred >= floor
            && preferred.checked_add(len).is_some_and(|end| end <= ceiling)
            && self.is_free(preferred, len)
        {
            return Some(preferred);
        }
        let mut cursor = match self.bump {
            Some(cursor) => cursor.max(align_up(floor, IMAGE_ALIGN)?),
            None => align_up(floor, IMAGE_ALIGN)?,
        };
        loop {
            let start = align_up(cursor, IMAGE_ALIGN)?;
            let end = start.checked_add(len)?;
            if end > ceiling {
                return None;
            }
            match self
                .space
                .regions()
                .iter()
                .find(|region| start < region.end() && region.start < end)
            {
                Some(region) => cursor = region.end(),
                None => {
                    self.bump = Some(end);
                    return Some(start);
                }
            }
        }
    }

    fn is_free(&self, start: u64, len: u64) -> bool {
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        start >= self.space.base()
            && end <= self.space.end()
            && !self
                .space
                .regions()
                .iter()
                .any(|region| start < region.end() && region.start < end)
    }
}

fn align_up(value: u64, align: u64) -> Option<u64> {
    debug_assert!(align.is_power_of_two());
    value
        .checked_add(align - 1)
        .map(|value| value & !(align - 1))
}

fn plan_protection(planned: PlanProtection) -> Protection {
    match planned {
        PlanProtection::ReadOnly => Protection::Read,
        PlanProtection::ReadWrite => Protection::ReadWrite,
        PlanProtection::ReadExecute => Protection::ReadExecute,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exports::{Lookup, SymbolRef};
    use arcane_mem::GuestSpace;

    const BASE: u64 = 0x1_4000_0000;
    const SPACE_LEN: u64 = 0x40_0000;

    fn put16(bytes: &mut [u8], at: usize, value: u16) {
        bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    /// A small x64 DLL: one `.text` at RVA 0x1000, one `.rdata` at RVA 0x2000 holding the export
    /// table (one export `FixtureExport` at RVA 0x1010) and the import table (one
    /// `xmem.dll!XMemAlloc` import and one `tiny.dll!FixtureExport` import).
    fn dll_fixture() -> Vec<u8> {
        let mut bytes = vec![0_u8; 0xa00];
        put(&mut bytes, 0, b"MZ");
        put32(&mut bytes, 0x3C, 0x80);
        put(&mut bytes, 0x80, b"PE\0\0");
        put16(&mut bytes, 0x84, 0x8664);
        put16(&mut bytes, 0x86, 2);
        put16(&mut bytes, 0x94, 0xF0);
        put16(&mut bytes, 0x96, IMAGE_FILE_DLL);
        let optional = 0x98;
        put16(&mut bytes, optional, 0x20B);
        put32(&mut bytes, optional + 16, 0x1010);
        put64(&mut bytes, optional + 24, BASE);
        put32(&mut bytes, optional + 56, 0x4000);
        put32(&mut bytes, optional + 60, 0x200);
        put16(&mut bytes, optional + 68, 2);
        put32(&mut bytes, optional + 108, 16);
        put32(&mut bytes, optional + 112, 0x2000); // export directory
        put32(&mut bytes, optional + 116, 0x100);
        put32(&mut bytes, optional + 120, 0x2100); // import directory
        put32(&mut bytes, optional + 124, 0x80);

        let section = optional + 0xF0;
        put(&mut bytes, section, b".text");
        put32(&mut bytes, section + 8, 0x1000);
        put32(&mut bytes, section + 12, 0x1000);
        put32(&mut bytes, section + 16, 0x400);
        put32(&mut bytes, section + 20, 0x200);
        put32(&mut bytes, section + 36, 0x6000_0020);
        let section = section + 40;
        put(&mut bytes, section, b".rdata");
        put32(&mut bytes, section + 8, 0x2000);
        put32(&mut bytes, section + 12, 0x2000);
        put32(&mut bytes, section + 16, 0x400);
        put32(&mut bytes, section + 20, 0x600);
        put32(&mut bytes, section + 36, 0x4000_0040);

        // RVA 0x1010 is code; `.text` file bytes start at 0x200.
        bytes[0x210] = 0xc3;
        // `.rdata` file bytes start at 0x600, so RVA 0x2000 maps to file offset 0x600.
        let rva = |value: u32| 0x600 + (value as usize - 0x2000);
        put32(&mut bytes, rva(0x2000) + 12, 0x2080); // image name
        put32(&mut bytes, rva(0x2000) + 16, 1); // ordinal base
        put32(&mut bytes, rva(0x2000) + 20, 1); // functions
        put32(&mut bytes, rva(0x2000) + 24, 1); // names
        put32(&mut bytes, rva(0x2000) + 28, 0x2040);
        put32(&mut bytes, rva(0x2000) + 32, 0x2044);
        put32(&mut bytes, rva(0x2000) + 36, 0x2048);
        put32(&mut bytes, rva(0x2040), 0x1010);
        put32(&mut bytes, rva(0x2044), 0x20a0);
        put16(&mut bytes, rva(0x2048), 0);
        put(&mut bytes, rva(0x2080), b"fixture.dll\0");
        put(&mut bytes, rva(0x20a0), b"FixtureExport\0");

        // Import descriptors at RVA 0x2100, thunk tables after them.
        put32(&mut bytes, rva(0x2100), 0x2160); // xmem lookup
        put32(&mut bytes, rva(0x2104), 0);
        put32(&mut bytes, rva(0x2108), 0);
        put32(&mut bytes, rva(0x210c), 0x2180); // name
        put32(&mut bytes, rva(0x2110), 0x21a0); // IAT
        put32(&mut bytes, rva(0x2114), 0x2170); // tiny lookup
        put32(&mut bytes, rva(0x2118), 0);
        put32(&mut bytes, rva(0x211c), 0);
        put32(&mut bytes, rva(0x2120), 0x2190); // name
        put32(&mut bytes, rva(0x2124), 0x21a8); // IAT
        put32(&mut bytes, rva(0x2128), 0);
        put32(&mut bytes, rva(0x212c), 0);
        put32(&mut bytes, rva(0x2130), 0);
        put32(&mut bytes, rva(0x2134), 0);
        // Each thunk entry is itself the hint/name RVA, as the PE format defines it. Every table
        // needs its own zero terminator before the next one starts.
        put64(&mut bytes, rva(0x2160), 0x21e0);
        put64(&mut bytes, rva(0x2168), 0);
        put64(&mut bytes, rva(0x2170), 0x21f0);
        put64(&mut bytes, rva(0x2178), 0);
        put(&mut bytes, rva(0x2180), b"xmem.dll\0");
        put(&mut bytes, rva(0x2190), b"tiny.dll\0");
        put(&mut bytes, rva(0x21e0), b"\0\0XMemAlloc\0");
        put(&mut bytes, rva(0x21f0), b"\0\0FixtureExport\0");
        bytes
    }

    /// The same DLL, plus a TLS directory. `.rdata` is made writable so the TLS index slot has the
    /// writable home the PE contract requires; the export and import tables do not care.
    fn dll_fixture_with_tls() -> Vec<u8> {
        let mut bytes = dll_fixture();
        let optional = 0x98;
        // Data directory 9 is TLS: optional header + 112 for PE32+, then 9 * 8.
        put32(&mut bytes, optional + 112 + 9 * 8, 0x2200);
        put32(&mut bytes, optional + 112 + 9 * 8 + 4, 40);
        let rva = |value: u32| 0x600 + (value as usize - 0x2000);
        put64(&mut bytes, rva(0x2200), BASE + 0x2260); // StartAddressOfRawData
        put64(&mut bytes, rva(0x2200) + 8, BASE + 0x2268); // EndAddressOfRawData
        put64(&mut bytes, rva(0x2200) + 16, BASE + 0x2280); // AddressOfIndex
        put64(&mut bytes, rva(0x2200) + 24, 0); // AddressOfCallBacks
        put32(&mut bytes, rva(0x2200) + 32, 4); // SizeOfZeroFill
        put(&mut bytes, rva(0x2260), b"TLSFIX!!");
        // `.rdata` becomes read-write so the index slot is legal.
        let second_section = optional + 0xF0 + 40;
        put32(&mut bytes, second_section + 36, 0xC000_0040);
        bytes
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "arcane-support-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("fixture directory");
        dir
    }

    #[test]
    fn a_shipped_dll_is_mapped_and_its_exports_are_indexed() {
        let dir = temp_dir("map");
        std::fs::write(dir.join("fixture.dll"), dll_fixture()).expect("fixture");
        let mut space = GuestSpace::reserve(BASE, SPACE_LEN).expect("space");
        let mut index = ExportIndex::default();
        let options = SupportOptions {
            search: vec![dir.clone()],
            max_images: 0,
            window: None,
            install_tls: false,
        };
        let mut stream = SectionStream::new();
        let buffer = stream.chunk_pointer();
        let report = load_with_stream(
            &mut space,
            &mut index,
            &["FIXTURE.DLL".to_owned()],
            &options,
            false,
            &mut TlsRegistry::new(),
            &mut stream,
        );
        assert_eq!(
            stream.chunk_pointer(),
            buffer,
            "support loading reuses the caller's stream buffer"
        );
        assert_eq!(report.images.len(), 1, "{}", report.render());
        let image = &report.images[0];
        assert_eq!(image.module, "fixture");
        assert_eq!(image.exports, 1);
        assert_eq!(image.imports.bound, 0, "XMemAlloc is deliberately partial");
        assert_eq!(image.imports.partial, 1, "xmem is a GDK provider");
        assert_eq!(image.imports.unresolved, 1, "tiny.dll was not shipped");
        assert!(image.imports.symbols.iter().any(|symbol| {
            symbol.module.eq_ignore_ascii_case("tiny.dll")
                && symbol.status == crate::imports::ImportStatus::MissingModule
        }));
        assert!(!report.all_resolved());

        // The export resolves to the image's own guest address.
        match index.lookup("fixture.dll", SymbolRef::Name("FixtureExport")) {
            Lookup::Found(found) => assert_eq!(found.address, image.guest_base + 0x1010),
            other => panic!("expected a guest export, got {other:?}"),
        }
        // The code page really holds the fixture byte and is executable.
        let code = space.read(image.guest_base + 0x1010, 1).expect("code");
        assert_eq!(code, &[0xc3]);
        let region = space
            .regions()
            .iter()
            .find(|region| region.start == image.guest_base + 0x1000)
            .expect(".text region");
        // macOS may refuse PROT_EXEC; the report must then say so instead of claiming RX.
        assert_eq!(
            region.protection,
            if image.execute_available {
                Protection::ReadExecute
            } else {
                Protection::Read
            }
        );
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn an_image_is_placed_inside_the_configured_window() {
        let dir = temp_dir("window");
        std::fs::write(dir.join("fixture.dll"), dll_fixture()).expect("fixture");
        let mut space = GuestSpace::reserve(BASE, 0x100_0000).expect("space");
        let mut index = ExportIndex::default();
        // The fixture prefers BASE, which is outside the window, so it must be relocated into it.
        let window = SupportWindow {
            start: BASE + 0x80_0000,
            end: BASE + 0xc0_0000,
        };
        let report = load(
            &mut space,
            &mut index,
            &["fixture.dll".to_owned()],
            &SupportOptions {
                search: vec![dir.clone()],
                max_images: 0,
                window: Some(window),
                install_tls: false,
            },
            false,
            &mut TlsRegistry::new(),
        );
        assert_eq!(report.images.len(), 1, "{}", report.render());
        let image = &report.images[0];
        assert!(
            window.contains(image.guest_base, image.image_size),
            "0x{:x} leaves the window",
            image.guest_base
        );
        assert!(image.relocated, "the preferred base is outside the window");
        // No image bytes were mapped at the preferred base; the import stub page is unrelated.
        assert!(!space
            .regions()
            .iter()
            .any(|region| region.start == BASE && region.kind == RegionKind::Image));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_support_image_with_tls_gets_a_process_index() {
        let dir = temp_dir("tls");
        std::fs::write(dir.join("fixture.dll"), dll_fixture_with_tls()).expect("fixture");
        std::fs::write(dir.join("second.dll"), dll_fixture_with_tls()).expect("second");
        let mut space = GuestSpace::reserve(BASE, SPACE_LEN).expect("space");
        let mut index = ExportIndex::default();
        let mut tls = TlsRegistry::new();
        let report = load(
            &mut space,
            &mut index,
            &["fixture.dll".to_owned(), "second.dll".to_owned()],
            &SupportOptions {
                search: vec![dir.clone()],
                max_images: 0,
                window: None,
                install_tls: true,
            },
            false,
            &mut tls,
        );
        assert_eq!(report.images.len(), 2, "{}", report.render());
        assert_eq!(report.images[0].tls_index, Some(0));
        assert_eq!(report.images[1].tls_index, Some(1));
        assert_eq!(report.images[0].tls_callbacks, 0);
        assert_eq!(tls.len(), 2, "one process TLS index per module");
        // The loader wrote each module's own index into its image, not a shared zero.
        assert_eq!(
            space
                .read_u32(report.images[0].guest_base + 0x2280)
                .expect("first index slot"),
            0
        );
        assert_eq!(
            space
                .read_u32(report.images[1].guest_base + 0x2280)
                .expect("second index slot"),
            1
        );
        assert!(report.render().contains("TLS index 1"));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_failed_image_leaves_no_exports_behind() {
        let dir = temp_dir("rollback");
        let mut bytes = dll_fixture();
        // The import directory's size field (optional header + 124) is set to one byte, so sizing
        // the stub page fails *after* the image has been mapped and indexed.
        put32(&mut bytes, 0x98 + 124, 1);
        std::fs::write(dir.join("fixture.dll"), bytes).expect("fixture");
        let mut space = GuestSpace::reserve(BASE, SPACE_LEN).expect("space");
        let mut index = ExportIndex::default();
        let report = load(
            &mut space,
            &mut index,
            &["fixture.dll".to_owned()],
            &SupportOptions {
                search: vec![dir.clone()],
                max_images: 0,
                window: None,
                install_tls: false,
            },
            false,
            &mut TlsRegistry::new(),
        );
        assert!(report.images.is_empty(), "{}", report.render());
        assert_eq!(report.skipped.len(), 1, "{}", report.render());
        assert!(
            report.skipped[0].reason.contains("import directory"),
            "{}",
            report.skipped[0].reason
        );
        // A rolled-back image must not leave export addresses behind.
        assert!(!index.contains_module("fixture.dll"));
        assert!(index.is_empty());
        assert_eq!(
            index.lookup("fixture.dll", SymbolRef::Name("FixtureExport")),
            Lookup::ModuleAbsent
        );
        // Its bytes are unmapped too, so the range cannot be read.
        assert!(!space
            .regions()
            .iter()
            .any(|region| region.kind == RegionKind::Image));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_missing_module_is_reported_and_never_invented() {
        let dir = temp_dir("missing");
        let mut space = GuestSpace::reserve(BASE, SPACE_LEN).expect("space");
        let mut index = ExportIndex::default();
        let options = SupportOptions {
            search: vec![dir.clone()],
            max_images: 0,
            window: None,
            install_tls: false,
        };
        let report = load(
            &mut space,
            &mut index,
            &["absent.dll".to_owned()],
            &options,
            false,
            &mut TlsRegistry::new(),
        );
        assert!(report.images.is_empty());
        assert_eq!(report.missing, vec!["absent.dll".to_owned()]);
        assert!(index.is_empty());
        assert!(report.render().contains("no image found for: absent.dll"));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn an_executable_is_not_accepted_as_a_support_image() {
        let dir = temp_dir("exe");
        let mut fixture = dll_fixture();
        fixture[0x96] &= !(IMAGE_FILE_DLL as u8);
        fixture[0x97] &= !(IMAGE_FILE_DLL >> 8) as u8;
        std::fs::write(dir.join("plain.dll"), fixture).expect("fixture");
        let mut space = GuestSpace::reserve(BASE, SPACE_LEN).expect("space");
        let mut index = ExportIndex::default();
        let report = load(
            &mut space,
            &mut index,
            &["plain.dll".to_owned()],
            &SupportOptions {
                search: vec![dir.clone()],
                max_images: 0,
                window: None,
                install_tls: false,
            },
            false,
            &mut TlsRegistry::new(),
        );
        assert!(report.images.is_empty());
        assert_eq!(report.skipped.len(), 1);
        assert!(report.skipped[0].reason.contains("not marked as a DLL"));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_module_name_cannot_escape_the_search_directory() {
        let dir = temp_dir("escape");
        let mut space = GuestSpace::reserve(BASE, SPACE_LEN).expect("space");
        let mut index = ExportIndex::default();
        let report = load(
            &mut space,
            &mut index,
            &["../../etc/passwd".to_owned()],
            &SupportOptions {
                search: vec![dir.clone()],
                max_images: 0,
                window: None,
                install_tls: false,
            },
            false,
            &mut TlsRegistry::new(),
        );
        assert!(report.images.is_empty());
        assert_eq!(report.missing, vec!["../../etc/passwd".to_owned()]);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn an_empty_search_list_disables_the_loader() {
        let mut space = GuestSpace::reserve(BASE, SPACE_LEN).expect("space");
        let mut index = ExportIndex::default();
        let report = load(
            &mut space,
            &mut index,
            &["fixture.dll".to_owned()],
            &SupportOptions::default(),
            false,
            &mut TlsRegistry::new(),
        );
        assert!(report.images.is_empty());
        assert!(report.missing.is_empty());
    }
}
