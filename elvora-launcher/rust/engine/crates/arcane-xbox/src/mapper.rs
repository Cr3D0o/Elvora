//! A real host mapper for an Xbox PE32+ image.
//!
//! The mapper takes the validated [`MemoryPlan`] and the image bytes or mapped file, reserves one
//! anonymous host arena, installs each section's file bytes, zero-fills the BSS tail, and applies
//! protections at the **host** page size. The guest page is 4 KiB while Apple silicon uses 16 KiB
//! host pages,
//! so a protection change is coalesced per host page and the coalescing is explicit:
//!
//! * Pages that agree keep their own protection.
//! * A host page that would need to be both writable and executable is a W^X violation. That is
//!   refused by default; [`MapOptions::allow_shared_wx`] instead keeps it writable and marks it
//!   non-executable for the host. The interpreter still enforces guest RX permissions per byte,
//!   so code in a relaxed page can be interpreted while data cannot be executed; a JIT may not
//!   use that page.
//! * If macOS refuses `PROT_EXEC` for the anonymous mapping (hardened runtime without a JIT
//!   entitlement) the image still maps and [`MappedImage::execute_available`] is false. The
//!   interpreter can still fetch guest RX code; host/JIT execution is not claimed.
//!
//! Guest addresses are translated by subtracting the image's preferred base, so the mapping
//! works whether or not the host could place the reservation at that exact address.

use crate::section_stream::{SectionStream, STREAM_COPY_CHUNK};
use arcane_cpu::{CpuError, Memory};
use arcane_mem::{GuestArena, MappedFile, Protection};
use std::fmt;
use xbox_detect::memory::{MemoryPlan, Region, GUEST_PAGE_SIZE};

/// How a conflict between guest protections on one host page is handled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapOptions {
    /// Keep a shared writable/executable host page writable and non-executable instead of
    /// refusing the image. The page is reported in [`MappedImage::conflicts`].
    pub allow_shared_wx: bool,
}

/// One guest region as it was actually mapped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedRegion {
    pub name: String,
    pub guest_start: u64,
    pub guest_end: u64,
    /// Guest protection the image asked for.
    pub requested: Protection,
    /// Protection the host page actually received. They differ only for a shared page or when
    /// the host refused execute permission.
    pub applied: Protection,
    pub file_offset: Option<u64>,
    pub file_size: u64,
    pub zero_fill: u64,
}

/// One committed host page range with a single protection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPage {
    pub guest_start: u64,
    pub length: usize,
    pub protection: Protection,
    pub writable: bool,
    pub executable: bool,
}

/// A host-page-granular conflict between guest regions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageConflict {
    pub guest_page: u64,
    /// The guest regions that disagree on this host page.
    pub regions: Vec<String>,
    /// True when the conflict was kept as a writable, non-executable page.
    pub relaxed: bool,
}

#[derive(Debug)]
pub enum MapError {
    Memory(String),
    OutOfRange {
        region: String,
    },
    ShortFile {
        region: String,
        need: u64,
        have: usize,
    },
    HostPageConflict {
        guest_page: u64,
        regions: Vec<String>,
    },
    Verification(String),
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(message) => f.write_str(message),
            Self::OutOfRange { region } => {
                write!(f, "region {region} lies outside the reserved image")
            }
            Self::ShortFile { region, need, have } => write!(
                f,
                "region {region} needs {need} file bytes but the image has {have}"
            ),
            Self::HostPageConflict {
                guest_page,
                regions,
            } => write!(
                f,
                "host page containing guest address 0x{guest_page:x} mixes writable and executable \
                 regions ({}); a 16 KiB host page cannot honour both",
                regions.join(", ")
            ),
            Self::Verification(message) => write!(f, "mapping verification failed: {message}"),
        }
    }
}

impl std::error::Error for MapError {}

impl From<std::io::Error> for MapError {
    fn from(error: std::io::Error) -> Self {
        Self::Memory(error.to_string())
    }
}

/// A mapped Xbox image. Dropping it returns the whole reservation to the host.
pub struct MappedImage {
    arena: GuestArena,
    image_base: u64,
    image_size: u64,
    entry: u64,
    reserved: u64,
    regions: Vec<MappedRegion>,
    pages: Vec<HostPage>,
    conflicts: Vec<PageConflict>,
    execute_available: bool,
    loaded_bytes: u64,
    zero_fill_bytes: u64,
}

impl fmt::Debug for MappedImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedImage")
            .field("image_base", &format_args!("0x{:x}", self.image_base))
            .field("entry", &format_args!("0x{:x}", self.entry))
            .field("reserved", &self.reserved)
            .field("pages", &self.pages.len())
            .field("execute_available", &self.execute_available)
            .finish()
    }
}

#[derive(Clone, Copy)]
enum ImageSource<'a> {
    Bytes(&'a [u8]),
    File(&'a MappedFile),
}

impl ImageSource<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::File(file) => file.len(),
        }
    }
}

/// Reserves, loads and protects `plan` from `image_bytes`.
pub fn map(
    image_bytes: &[u8],
    plan: &MemoryPlan,
    options: MapOptions,
) -> Result<MappedImage, MapError> {
    map_source(ImageSource::Bytes(image_bytes), plan, options)
}

/// Reserves, loads and protects `plan` by streaming section bytes from `file`.
///
/// Only the image headers and directory tables are touched through `file`'s read-only mapping.
/// File-backed sections and the verification pass use one bounded reusable buffer with positioned
/// reads, so their mapped pages do not become resident.
pub fn map_file(
    file: &MappedFile,
    plan: &MemoryPlan,
    options: MapOptions,
) -> Result<MappedImage, MapError> {
    map_source(ImageSource::File(file), plan, options)
}

fn map_source(
    source: ImageSource<'_>,
    plan: &MemoryPlan,
    options: MapOptions,
) -> Result<MappedImage, MapError> {
    let reserved = usize::try_from(plan.reservation_size)
        .map_err(|_| MapError::Memory("the reservation is larger than this host".to_owned()))?;
    let mut arena = GuestArena::reserve(reserved)?;
    let host_page = arena.page_size();
    let reservation_end = plan
        .image_base
        .checked_add(plan.reservation_size)
        .ok_or_else(|| MapError::Memory("the reservation address overflows".to_owned()))?;

    let offset_of = |guest: u64| -> Result<usize, MapError> {
        if guest < plan.image_base || guest >= reservation_end {
            return Err(MapError::OutOfRange {
                region: format!("0x{guest:x}"),
            });
        }
        usize::try_from(guest - plan.image_base)
            .map_err(|_| MapError::Memory("a guest offset is too large".to_owned()))
    };

    // Every region is made writable while its bytes are installed; the final protections are
    // applied once the whole image is present. Two guest sections can share one host page, so
    // the temporary range is rounded out to host pages here as well.
    for region in &plan.regions {
        let start = offset_of(region.start)?;
        let end = offset_of(region.end.saturating_sub(1)).map(|last| last + 1)?;
        if end > arena.len() {
            return Err(MapError::OutOfRange {
                region: region.name.clone(),
            });
        }
        let page_start = start & !(host_page - 1);
        let page_end = end
            .checked_add(host_page - 1)
            .map(|end| end & !(host_page - 1))
            .unwrap_or(arena.len())
            .min(arena.len());
        if page_end > page_start {
            arena.commit(page_start, page_end - page_start, true)?;
        }
    }

    let mut mapped = Vec::with_capacity(plan.regions.len());
    let mut loaded_bytes = 0_u64;
    let mut zero_fill_bytes = 0_u64;
    let mut stream = SectionStream::new();
    for region in &plan.regions {
        let start = offset_of(region.start)?;
        let size = usize::try_from(region.end - region.start)
            .map_err(|_| MapError::Memory("a region size is too large".to_owned()))?;
        if region.file_size > 0 {
            let file_offset = region.file_offset.unwrap_or(0);
            let file_start = usize::try_from(file_offset)
                .map_err(|_| MapError::Memory("a file offset is too large".to_owned()))?;
            let need = region.file_size;
            let available = file_start
                .checked_add(usize::try_from(need).unwrap_or(usize::MAX))
                .map(|end| end <= source.len())
                .unwrap_or(false);
            if !available {
                return Err(MapError::ShortFile {
                    region: region.name.clone(),
                    need: file_offset + need,
                    have: source.len(),
                });
            }
            let copy_len = size.min(usize::try_from(need).unwrap_or(usize::MAX));
            match source {
                ImageSource::Bytes(bytes) => {
                    let file_bytes = &bytes[file_start..file_start + copy_len];
                    arena.write(start, copy_len)?.copy_from_slice(file_bytes);
                }
                ImageSource::File(file) => {
                    copy_file_section(
                        &mut stream,
                        file,
                        file_start,
                        copy_len,
                        &mut arena,
                        start,
                        &region.name,
                    )?;
                }
            }
            loaded_bytes += copy_len as u64;
            let bss = size.saturating_sub(copy_len);
            if bss > 0 {
                arena.write(start + copy_len, bss)?.fill(0);
            }
            zero_fill_bytes += region.zero_fill;
        } else {
            arena.write(start, size)?.fill(0);
            zero_fill_bytes += region.zero_fill;
        }
        mapped.push(MappedRegion {
            name: region.name.clone(),
            guest_start: region.start,
            guest_end: region.end,
            requested: host_protection(region.protection),
            // Provisional: replaced after the host pages are computed.
            applied: host_protection(region.protection),
            file_offset: region.file_offset,
            file_size: region.file_size,
            zero_fill: region.zero_fill,
        });
    }

    let (pages, conflicts) = plan_host_pages(plan, &mapped, host_page, options)?;
    let mut execute_available = true;
    for page in &pages {
        if !page.executable {
            continue;
        }
        let offset = offset_of(page.guest_start)?;
        match arena.commit_protected(offset, page.length, Protection::ReadExecute) {
            Ok(()) => {}
            Err(error) => {
                // The OS refused host execute permission. Keep the page readable and say so.
                execute_available = false;
                arena.commit_protected(offset, page.length, Protection::Read)?;
                let _ = error;
            }
        }
    }
    for page in &pages {
        if page.executable {
            continue;
        }
        let offset = offset_of(page.guest_start)?;
        arena.commit_protected(offset, page.length, page.protection)?;
    }
    // A relaxed shared page keeps execution unavailable for the whole image: the guest asked
    // for code on a page the host could only make writable.
    if !conflicts.is_empty() {
        execute_available = false;
    }

    // The applied protection follows the host page that contains each region's first byte.
    for region in &mut mapped {
        region.applied = pages
            .iter()
            .find(|page| {
                let page_end = page.guest_start + page.length as u64;
                region.guest_start >= page.guest_start && region.guest_start < page_end
            })
            .map(|page| page.protection)
            .unwrap_or(region.requested);
    }

    let image = MappedImage {
        arena,
        image_base: plan.image_base,
        image_size: plan.image_size,
        entry: plan.entry,
        reserved: plan.reservation_size,
        regions: mapped,
        pages,
        conflicts,
        execute_available,
        loaded_bytes,
        zero_fill_bytes,
    };
    match source {
        ImageSource::Bytes(image_bytes) => image.verify(image_bytes)?,
        ImageSource::File(file) => image.verify_file(file, &mut stream)?,
    }
    Ok(image)
}

fn copy_file_section(
    stream: &mut SectionStream,
    file: &MappedFile,
    file_start: usize,
    copy_len: usize,
    arena: &mut GuestArena,
    start: usize,
    region: &str,
) -> Result<(), MapError> {
    let mut done = 0_usize;
    while done < copy_len {
        let take = (copy_len - done).min(STREAM_COPY_CHUNK);
        let at = file_start
            .checked_add(done)
            .and_then(|at| u64::try_from(at).ok())
            .ok_or_else(|| MapError::Memory(format!("region {region} file offset is too large")))?;
        let chunk = stream
            .read_chunk(file, at, take)
            .map_err(|error| MapError::Memory(format!("cannot read region {region}: {error}")))?;
        arena.write(start + done, take)?.copy_from_slice(chunk);
        done += take;
    }
    Ok(())
}

/// Groups guest 4 KiB pages into host pages and decides each host page's protection.
/// Maps the plan's protection vocabulary onto the arena's.
fn host_protection(requested: xbox_detect::memory::Protection) -> Protection {
    match requested {
        xbox_detect::memory::Protection::ReadOnly => Protection::Read,
        xbox_detect::memory::Protection::ReadWrite => Protection::ReadWrite,
        xbox_detect::memory::Protection::ReadExecute => Protection::ReadExecute,
    }
}

fn plan_host_pages(
    plan: &MemoryPlan,
    regions: &[MappedRegion],
    host_page: usize,
    options: MapOptions,
) -> Result<(Vec<HostPage>, Vec<PageConflict>), MapError> {
    let host_page_u64 = host_page as u64;
    let image_end = plan.image_base + plan.reservation_size;
    // The plan rejects a base that is not 64 KiB aligned, so the image base is also host-page
    // aligned and every host-page offset below is a multiple of the host page size.
    let mut pages = Vec::new();
    let mut conflicts = Vec::new();
    let mut cursor = plan.image_base;
    while cursor < image_end {
        let page_end = (cursor + host_page_u64).min(image_end);
        // Which guest regions overlap this host page?
        let mut overlapping: Vec<&MappedRegion> = regions
            .iter()
            .filter(|region| region.guest_start < page_end && region.guest_end > cursor)
            .collect();
        overlapping.sort_by_key(|region| region.guest_start);
        if overlapping.is_empty() {
            cursor = page_end;
            continue;
        }
        let mut writable = false;
        let mut executable = false;
        for region in &overlapping {
            writable |= region.requested == Protection::ReadWrite;
            executable |= region.requested == Protection::ReadExecute;
        }
        let conflict = writable && executable;
        if conflict {
            let names: Vec<String> = overlapping
                .iter()
                .map(|region| region.name.clone())
                .collect();
            if !options.allow_shared_wx {
                return Err(MapError::HostPageConflict {
                    guest_page: cursor,
                    regions: names,
                });
            }
            conflicts.push(PageConflict {
                guest_page: cursor,
                regions: names,
                relaxed: true,
            });
        }
        // Never create a writable+executable host page. A relaxed conflict stays writable, so
        // any code on it is reported as non-executable.
        let (protection, executable) = if executable && !writable {
            (Protection::ReadExecute, true)
        } else if writable {
            (Protection::ReadWrite, false)
        } else {
            (Protection::Read, false)
        };
        pages.push(HostPage {
            guest_start: cursor,
            length: (page_end - cursor) as usize,
            protection,
            writable,
            executable,
        });
        cursor = page_end;
    }
    Ok((pages, conflicts))
}

impl MappedImage {
    pub fn entry(&self) -> u64 {
        self.entry
    }

    pub fn image_base(&self) -> u64 {
        self.image_base
    }

    pub fn image_size(&self) -> u64 {
        self.image_size
    }

    pub fn reservation(&self) -> u64 {
        self.reserved
    }

    pub fn regions(&self) -> &[MappedRegion] {
        &self.regions
    }

    pub fn pages(&self) -> &[HostPage] {
        &self.pages
    }

    pub fn conflicts(&self) -> &[PageConflict] {
        &self.conflicts
    }

    pub fn loaded_bytes(&self) -> u64 {
        self.loaded_bytes
    }

    pub fn zero_fill_bytes(&self) -> u64 {
        self.zero_fill_bytes
    }

    /// False when the host refused execute permission for the mapped image, or when a shared
    /// host page had to stay writable. A JIT must not be attempted in that case; the interpreter
    /// uses [`Self::entry_executable`] instead.
    pub fn execute_available(&self) -> bool {
        self.execute_available
    }

    /// Whether the entry lies in a guest region requested as read/execute. The interpreter reads
    /// code through [`Memory::fetch`], so a host page that stayed writable for a data neighbour
    /// does not prevent interpretation even though it prevents host execution.
    pub fn entry_executable(&self) -> bool {
        self.regions
            .iter()
            .find(|region| region.guest_start <= self.entry && self.entry < region.guest_end)
            .is_some_and(|region| region.requested == Protection::ReadExecute)
    }

    pub fn arena(&self) -> &GuestArena {
        &self.arena
    }

    /// Translates a guest address into a host-arena offset.
    pub fn translate(&self, guest: u64) -> Option<usize> {
        let offset = guest.checked_sub(self.image_base)?;
        if offset >= self.reserved {
            return None;
        }
        usize::try_from(offset).ok()
    }

    pub fn entry_offset(&self) -> Option<usize> {
        self.translate(self.entry)
    }

    pub fn read(&self, guest: u64, length: usize) -> Result<&[u8], MapError> {
        let offset = self.translate(guest).ok_or(MapError::OutOfRange {
            region: format!("0x{guest:x}"),
        })?;
        self.arena
            .read(offset, length)
            .map_err(|error| MapError::Memory(error.to_string()))
    }

    /// Re-reads every region and compares it with the source, checking the BSS tail is zero.
    fn verify_with(
        &self,
        source_len: usize,
        mut matches: impl FnMut(&MappedRegion, usize, &[u8]) -> Result<bool, MapError>,
    ) -> Result<(), MapError> {
        for region in &self.regions {
            let offset = self
                .translate(region.guest_start)
                .ok_or_else(|| MapError::Verification(format!("{} is unmapped", region.name)))?;
            let size = usize::try_from(region.guest_end - region.guest_start)
                .map_err(|_| MapError::Verification("a region is too large".to_owned()))?;
            let mapped = self
                .arena
                .read(offset, size)
                .map_err(|error| MapError::Verification(error.to_string()))?;
            let backed = usize::try_from(region.file_size)
                .unwrap_or(usize::MAX)
                .min(size);
            if backed > 0 {
                let file_start = usize::try_from(region.file_offset.unwrap_or(0))
                    .map_err(|_| MapError::Verification("a file offset is too large".to_owned()))?;
                file_start
                    .checked_add(backed)
                    .filter(|end| *end <= source_len)
                    .ok_or_else(|| {
                        MapError::Verification(format!("{} reads past the image", region.name))
                    })?;
                if !matches(region, file_start, &mapped[..backed])? {
                    return Err(MapError::Verification(format!(
                        "{} does not match the image bytes",
                        region.name
                    )));
                }
            }
            if mapped[backed..].iter().any(|byte| *byte != 0) {
                return Err(MapError::Verification(format!(
                    "{} has non-zero bytes past its file data",
                    region.name
                )));
            }
        }
        Ok(())
    }

    /// Re-reads every region and checks the image is exactly what was copied: file bytes for the
    /// backed part, zeros for the BSS tail.
    fn verify(&self, image_bytes: &[u8]) -> Result<(), MapError> {
        self.verify_with(image_bytes.len(), |_, file_start, mapped| {
            Ok(mapped == &image_bytes[file_start..file_start + mapped.len()])
        })
    }

    /// Re-reads every region and checks it against the file, streaming through the same bounded
    /// buffer as loading so verification does not fault the mapped sections back into RSS.
    fn verify_file(&self, file: &MappedFile, stream: &mut SectionStream) -> Result<(), MapError> {
        self.verify_with(file.len(), |region, file_start, mapped| {
            let mut done = 0_usize;
            while done < mapped.len() {
                let take = (mapped.len() - done).min(STREAM_COPY_CHUNK);
                let at = file_start
                    .checked_add(done)
                    .and_then(|at| u64::try_from(at).ok())
                    .ok_or_else(|| {
                        MapError::Verification("a file offset is too large".to_owned())
                    })?;
                let chunk = stream
                    .read_chunk(file, at, take)
                    .map_err(|error| MapError::Verification(format!("{}: {error}", region.name)))?;
                if &mapped[done..done + take] != chunk {
                    return Ok(false);
                }
                done += take;
            }
            Ok(true)
        })
    }

    /// A short, deterministic report of the mapping. It names guest and host protections and
    /// refuses to claim execution when the host did not grant it.
    pub fn report(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "mapped image: base 0x{:x}, entry 0x{:x} (offset 0x{:x}), image 0x{:x}, reserved 0x{:x}",
            self.image_base,
            self.entry,
            self.entry.wrapping_sub(self.image_base),
            self.image_size,
            self.reserved
        );
        let _ = writeln!(
            out,
            "loaded {} file byte(s), zero-filled {} byte(s), {} host page(s)",
            self.loaded_bytes,
            self.zero_fill_bytes,
            self.pages.len()
        );
        for region in &self.regions {
            let _ = writeln!(
                out,
                "  {} 0x{:x}-0x{:x} guest {} -> host {} ({} file, {} zero)",
                region.name,
                region.guest_start,
                region.guest_end,
                region.requested.label(),
                region.applied.label(),
                region.file_size,
                region.zero_fill
            );
        }
        for conflict in &self.conflicts {
            let _ = writeln!(
                out,
                "  host page conflict at guest 0x{:x}: {}; kept writable and non-executable",
                conflict.guest_page,
                conflict.regions.join(", ")
            );
        }
        let _ = writeln!(
            out,
            "host execution: {}",
            if self.execute_available() {
                "granted"
            } else {
                "UNAVAILABLE (the host refused PROT_EXEC or a shared page had to stay writable)"
            }
        );
        out
    }
}

impl Memory for MappedImage {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let length = out.len();
        let offset = self.translate(address).ok_or(CpuError::Memory {
            rip: address,
            length,
        })?;
        let bytes = self
            .arena
            .read(offset, length)
            .map_err(|_| CpuError::Memory {
                rip: address,
                length,
            })?;
        out.copy_from_slice(bytes);
        Ok(())
    }

    fn fetch(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let length = out.len();
        let end = address.checked_add(length as u64).ok_or(CpuError::Memory {
            rip: address,
            length,
        })?;
        // The range must be fully covered by guest RX regions. This rejects execution from data,
        // heap or a gap, including an instruction whose tail crosses out of an RX section.
        let mut covered = address;
        let mut overlapping: Vec<&MappedRegion> = self
            .regions
            .iter()
            .filter(|region| region.guest_start < end && region.guest_end > address)
            .collect();
        overlapping.sort_by_key(|region| region.guest_start);
        for region in overlapping {
            if region.requested != Protection::ReadExecute || region.guest_start > covered {
                return Err(CpuError::Memory {
                    rip: address,
                    length,
                });
            }
            covered = covered.max(region.guest_end);
        }
        if covered < end {
            return Err(CpuError::Memory {
                rip: address,
                length,
            });
        }
        <Self as Memory>::read(self, address, out)
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        let length = bytes.len();
        let offset = self.translate(address).ok_or(CpuError::Memory {
            rip: address,
            length,
        })?;
        self.arena
            .write(offset, length)
            .map_err(|_| CpuError::Memory {
                rip: address,
                length,
            })?
            .copy_from_slice(bytes);
        Ok(())
    }
}

/// The guest page size the plan uses, re-exported for callers that report it.
pub const MAPPED_GUEST_PAGE: u64 = GUEST_PAGE_SIZE;

/// Convenience: the regions of a plan, unnamed, for diagnostics.
pub fn describe(plan: &MemoryPlan) -> String {
    plan.regions
        .iter()
        .map(|region: &Region| {
            format!(
                "{} 0x{:x}-0x{:x} {}",
                region.name,
                region.start,
                region.end,
                region.protection.label()
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_cpu::Interpreter;
    use xbox_detect::memory::Protection as PlanProtection;

    const BASE: u64 = 0x1_4000_0000;
    const ENTRY_RVA: u64 = 0x1000;

    fn section(
        name: &str,
        offset: u64,
        size: u64,
        protection: PlanProtection,
        file: Option<(u64, u64)>,
        zero_fill: u64,
    ) -> Region {
        Region {
            name: name.to_owned(),
            start: BASE + offset,
            end: BASE + offset + size,
            protection,
            file_offset: file.map(|(offset, _)| offset),
            file_size: file.map(|(_, size)| size).unwrap_or(0),
            zero_fill,
        }
    }

    fn plan(regions: Vec<Region>) -> MemoryPlan {
        MemoryPlan {
            image_base: BASE,
            entry: BASE + ENTRY_RVA,
            image_size: 0x4000,
            reservation_size: 0x1_0000,
            guest_page_size: xbox_detect::memory::GUEST_PAGE_SIZE,
            allocation_granularity: xbox_detect::memory::ALLOCATION_GRANULARITY,
            tls_directory: None,
            relocation_directory: None,
            regions,
        }
    }

    fn image_bytes() -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x1000];
        bytes[..0x200].fill(0xcc);
        bytes[0x200..0x600].fill(0xaa);
        bytes[0x600..0x800].fill(0xbb);
        bytes
    }

    fn three_sections() -> MemoryPlan {
        plan(vec![
            section(
                "headers",
                0,
                0x1000,
                PlanProtection::ReadOnly,
                Some((0, 0x200)),
                0,
            ),
            section(
                ".text",
                0x1000,
                0x1000,
                PlanProtection::ReadExecute,
                Some((0x200, 0x400)),
                0x600,
            ),
            section(
                ".data",
                0x4000,
                0x1000,
                PlanProtection::ReadWrite,
                Some((0x600, 0x200)),
                0xe00,
            ),
        ])
    }

    #[test]
    fn loads_sections_zero_fills_and_protects_them() {
        let bytes = image_bytes();
        let image = map(&bytes, &three_sections(), MapOptions::default()).expect("map");
        assert_eq!(image.image_base(), BASE);
        assert_eq!(image.entry(), BASE + ENTRY_RVA);
        assert_eq!(image.translate(BASE + ENTRY_RVA), Some(0x1000));
        assert_eq!(image.translate(BASE - 1), None);

        // File bytes are where the plan says they are.
        assert_eq!(image.read(BASE, 4).expect("headers"), &bytes[..4]);
        assert_eq!(
            image.read(BASE + ENTRY_RVA, 4).expect("text"),
            &bytes[0x200..0x204]
        );
        assert_eq!(
            image.read(BASE + 0x4000, 4).expect("data"),
            &bytes[0x600..0x604]
        );

        // The BSS tail is zero, not file data and not stale memory.
        assert!(image
            .read(BASE + 0x1400, 0x600)
            .expect("bss")
            .iter()
            .all(|byte| *byte == 0));
        assert_eq!(image.zero_fill_bytes(), 0x600 + 0xe00);
        assert_eq!(image.loaded_bytes(), 0x200 + 0x400 + 0x200);

        // Data is writable, headers are not, and no host page is both writable and executable.
        let data = image
            .pages()
            .iter()
            .find(|page| page.guest_start == BASE + 0x4000)
            .expect("data page");
        assert_eq!(data.protection, Protection::ReadWrite);
        assert!(data.writable && !data.executable);
        assert!(image
            .pages()
            .iter()
            .all(|page| !(page.writable && page.executable)));
        assert!(image.conflicts().is_empty());

        assert_eq!(image.regions()[0].requested, Protection::Read);
        assert_eq!(image.regions()[2].requested, Protection::ReadWrite);
        // The headers and .text share one 16 KiB host page, so both report its protection.
        assert_eq!(image.regions()[0].applied, image.regions()[1].applied);
        assert_eq!(image.regions()[2].applied, Protection::ReadWrite);
        // The text page is RX unless this host refused PROT_EXEC.
        let text = if image.execute_available() {
            Protection::ReadExecute
        } else {
            Protection::Read
        };
        assert_eq!(image.regions()[1].applied, text);
        assert!(!image.report().is_empty());
    }

    #[test]
    fn refuses_a_host_page_that_would_be_writable_and_executable() {
        let mut bytes = vec![0_u8; 0x1000];
        bytes[0x200] = 0xb8;
        let shared = plan(vec![
            section(
                ".text",
                0x1000,
                0x1000,
                PlanProtection::ReadExecute,
                Some((0x200, 0x100)),
                0xf00,
            ),
            section(
                ".data",
                0x2000,
                0x1000,
                PlanProtection::ReadWrite,
                Some((0x300, 0x100)),
                0xf00,
            ),
        ]);
        let error = map(&bytes, &shared, MapOptions::default()).unwrap_err();
        assert!(
            matches!(error, MapError::HostPageConflict { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("16 KiB"), "{error}");

        let relaxed = map(
            &bytes,
            &shared,
            MapOptions {
                allow_shared_wx: true,
            },
        )
        .expect("relaxed map");
        assert_eq!(relaxed.conflicts().len(), 1);
        assert!(
            !relaxed.execute_available(),
            "relaxed W^X must not claim execution"
        );
        let page = &relaxed.pages()[0];
        assert_eq!(page.protection, Protection::ReadWrite);
        assert!(!page.executable);
        assert!(relaxed.report().contains("host page conflict"));
        // The interpreter can fetch guest RX code even though a JIT cannot use this host page;
        // data in the same relaxed page remains non-executable.
        let entry = relaxed.entry();
        assert!(relaxed.entry_executable());
        let mut byte = [0_u8; 1];
        assert!(relaxed.fetch(entry, &mut byte).is_ok());
        assert!(relaxed.fetch(BASE + 0x2000, &mut byte).is_err());
    }

    #[test]
    fn rejects_a_region_larger_than_the_image_file() {
        let bytes = vec![0_u8; 0x800];
        let short = plan(vec![section(
            ".text",
            0x1000,
            0x1000,
            PlanProtection::ReadExecute,
            Some((0x600, 0x400)),
            0xc00,
        )]);
        let error = map(&bytes, &short, MapOptions::default()).unwrap_err();
        assert!(matches!(error, MapError::ShortFile { .. }), "{error}");
    }

    #[test]
    fn map_file_streams_a_section_larger_than_one_chunk() {
        let len = STREAM_COPY_CHUNK * 2 + 123;
        let mapped_len = (len as u64 + 0xfff) & !0xfff;
        let data: Vec<u8> = (0..len)
            .map(|index| ((index * 13 + 7) % 251) as u8)
            .collect();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "arcane-mapper-large-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&folder).expect("fixture");
        let path = folder.join("large.bin");
        std::fs::write(&path, &data).expect("write");
        let file = MappedFile::open(&path).expect("map fixture");
        let large_plan = MemoryPlan {
            image_base: BASE,
            entry: BASE,
            image_size: mapped_len,
            reservation_size: 0x40_0000,
            guest_page_size: xbox_detect::memory::GUEST_PAGE_SIZE,
            allocation_granularity: xbox_detect::memory::ALLOCATION_GRANULARITY,
            tls_directory: None,
            relocation_directory: None,
            regions: vec![Region {
                name: "large".to_owned(),
                start: BASE,
                end: BASE + mapped_len,
                protection: PlanProtection::ReadOnly,
                file_offset: Some(0),
                file_size: len as u64,
                zero_fill: mapped_len - len as u64,
            }],
        };

        let image = map_file(&file, &large_plan, MapOptions::default()).expect("map file");
        assert_eq!(image.loaded_bytes(), len as u64);
        assert_eq!(image.zero_fill_bytes(), mapped_len - len as u64);
        assert_eq!(image.read(BASE, len).expect("file bytes"), data.as_slice());
        let zero_tail = image
            .read(BASE + len as u64, (mapped_len - len as u64) as usize)
            .expect("zero tail");
        assert!(zero_tail.iter().all(|byte| *byte == 0));
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn map_file_verification_detects_a_changed_image() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "arcane-mapper-verify-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&folder).expect("fixture");
        let path = folder.join("fixture.bin");
        std::fs::write(&path, image_bytes()).expect("write");
        let file = MappedFile::open(&path).expect("map fixture");
        let mut image =
            map_file(&file, &three_sections(), MapOptions::default()).expect("map file");
        let changed = image.translate(BASE + 0x4000).expect("translate data");
        image.arena.write(changed, 1).expect("tamper data")[0] ^= 0xff;

        let mut stream = SectionStream::new();
        let error = image.verify_file(&file, &mut stream).unwrap_err();
        assert!(matches!(error, MapError::Verification(_)), "{error}");
        assert!(error.to_string().contains(".data"), "{error}");
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn map_file_rejects_a_region_larger_than_the_file() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "arcane-mapper-short-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&folder).expect("fixture");
        let path = folder.join("short.bin");
        std::fs::write(&path, vec![0_u8; 0x800]).expect("write");
        let file = MappedFile::open(&path).expect("map fixture");
        let short = plan(vec![section(
            ".text",
            0x1000,
            0x1000,
            PlanProtection::ReadExecute,
            Some((0x600, 0x400)),
            0xc00,
        )]);
        let error = map_file(&file, &short, MapOptions::default()).unwrap_err();
        assert!(matches!(error, MapError::ShortFile { .. }), "{error}");
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn guest_code_runs_from_the_mapped_image() {
        // mov eax, 42; hlt at the mapped entry.
        let mut bytes = image_bytes();
        bytes[0x200..0x206].copy_from_slice(&[0xb8, 42, 0, 0, 0, 0xf4]);
        let mut image = map(&bytes, &three_sections(), MapOptions::default()).expect("map");
        let entry = image.entry();
        let mut interpreter = Interpreter::new();
        let run = interpreter.execute(&mut image, entry).expect("run");
        assert_eq!(run.state.rax(), 42);
        assert_eq!(run.instructions, 2);
    }

    fn synthetic_pe() -> Vec<u8> {
        fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
            bytes[offset..offset + value.len()].copy_from_slice(value);
        }
        let mut bytes = vec![0_u8; 0x400];
        put(&mut bytes, 0, b"MZ");
        put(&mut bytes, 0x3c, &0x80_u32.to_le_bytes());
        let pe = 0x80;
        put(&mut bytes, pe, b"PE\0\0");
        put(&mut bytes, pe + 4, &0x8664_u16.to_le_bytes());
        put(&mut bytes, pe + 6, &1_u16.to_le_bytes());
        put(&mut bytes, pe + 20, &240_u16.to_le_bytes());
        let optional = pe + 24;
        put(&mut bytes, optional, &0x20b_u16.to_le_bytes());
        put(&mut bytes, optional + 16, &0x1000_u32.to_le_bytes());
        put(&mut bytes, optional + 24, &BASE.to_le_bytes());
        put(&mut bytes, optional + 56, &0x2000_u32.to_le_bytes());
        put(&mut bytes, optional + 60, &0x200_u32.to_le_bytes());
        put(&mut bytes, optional + 68, &3_u16.to_le_bytes());
        let section = optional + 240;
        put(&mut bytes, section, b".text");
        put(&mut bytes, section + 8, &0x100_u32.to_le_bytes());
        put(&mut bytes, section + 12, &0x1000_u32.to_le_bytes());
        put(&mut bytes, section + 16, &0x200_u32.to_le_bytes());
        put(&mut bytes, section + 20, &0x200_u32.to_le_bytes());
        put(&mut bytes, section + 36, &0x6000_0020_u32.to_le_bytes());
        put(&mut bytes, 0x200, &[0xb8, 7, 0, 0, 0, 0xf4]);
        bytes
    }

    #[test]
    fn maps_a_pe_parsed_from_disk_end_to_end() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder =
            std::env::temp_dir().join(format!("arcane-mapper-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("fixture");
        let path = folder.join("game_scarlett_master.exe");
        let bytes = synthetic_pe();
        std::fs::write(&path, &bytes).expect("write");

        let parsed = xbox_detect::pe::read_path(&path)
            .expect("read")
            .expect("pe");
        let plan = xbox_detect::memory::plan(&parsed).expect("plan");
        let file = MappedFile::open(&path).expect("map file");
        let mut image = map_file(&file, &plan, MapOptions::default()).expect("map");
        assert_eq!(image.entry(), BASE + 0x1000);
        assert_eq!(
            image.read(BASE + 0x1000, 3).expect("entry"),
            &bytes[0x200..0x203]
        );
        let entry = image.entry();
        let run = Interpreter::new()
            .execute(&mut image, entry)
            .expect("execute");
        assert_eq!(run.state.rax(), 7);
        std::fs::remove_dir_all(folder).expect("cleanup");
    }
}
