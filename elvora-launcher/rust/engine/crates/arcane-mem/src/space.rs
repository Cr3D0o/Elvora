//! One guest address space for every subsystem that needs memory.
//!
//! [`GuestSpace`] owns a single host reservation and records which guest ranges are mapped, with
//! what protection and for whom. The loader maps image sections into it, TLS is allocated from it,
//! thread stacks come from it, the GDK heap lives in it and the CPU reads and writes it through
//! guest addresses. No subsystem keeps a second address model.
//!
//! Guest pages are 4 KiB; host pages are whatever the machine uses (16 KiB on Apple silicon). A
//! host page that contains one writable and one executable region cannot honour both: the page is
//! kept writable and non-executable and the conflict is recorded in [`GuestSpace::conflicts`],
//! never silently executed.

use crate::{GuestArena, Protection};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The guest page every region is aligned to.
pub const GUEST_PAGE: u64 = 0x1000;

/// What a region is for. Diagnostics only; the protection is what the CPU enforces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    /// Bytes of a loaded image: headers or a section.
    Image,
    /// Allocated by the guest through `xmem`.
    Heap,
    /// A guest thread's stack.
    Stack,
    /// A thread's TLS block, or the image's TLS template.
    Tls,
    /// The import stub page: guest `call`s land here and dispatch to a host token.
    Stub,
    /// Anything else a subsystem reserves.
    Custom,
}

impl RegionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Heap => "heap",
            Self::Stack => "stack",
            Self::Tls => "tls",
            Self::Stub => "stub",
            Self::Custom => "custom",
        }
    }
}

/// One mapped guest range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub label: String,
    pub start: u64,
    pub len: u64,
    pub protection: Protection,
    pub kind: RegionKind,
    /// True for a virtual reservation whose host pages become committed on first access.
    pub lazy: bool,
}

impl Region {
    pub fn end(&self) -> u64 {
        self.start + self.len
    }

    pub fn contains(&self, address: u64) -> bool {
        address >= self.start && address < self.end()
    }
}

/// Two regions that share a host page and disagree about execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedPage {
    pub host_page: u64,
    pub regions: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceError {
    OutOfRange,
    Overlap,
    /// The range is mapped, but not with the permission the access needs.
    NotReadable,
    NotWritable,
    NotExecutable,
    NoRegion,
    /// The address space is valid but has no free run large enough for the request.
    OutOfMemory,
    TooLarge,
    /// The host refused a mapping operation; the kind is kept so a report can say which.
    Host(io::ErrorKind),
}

impl std::fmt::Display for SpaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OutOfRange => "the guest range lies outside the address space",
            Self::Overlap => "the guest range overlaps an existing region",
            Self::NotReadable => "the guest range is not mapped readable",
            Self::NotWritable => "the guest range is not mapped writable",
            Self::NotExecutable => "the guest range is not mapped executable",
            Self::NoRegion => "no region starts at that address",
            Self::OutOfMemory => "the guest address space has no free run for the request",
            Self::TooLarge => "the guest range is too large",
            Self::Host(_) => "the host refused the memory operation",
        })
    }
}

impl std::error::Error for SpaceError {}

impl From<io::Error> for SpaceError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::InvalidInput => Self::OutOfRange,
            kind => Self::Host(kind),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct FreeRun {
    start: u64,
    len: u64,
}

/// A diagnostic snapshot of a [`GuestSpace`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpaceDiagnostics {
    pub memory: crate::MemoryStats,
    pub regions: usize,
    pub free_runs: usize,
    pub free_bytes: u64,
    pub largest_free: u64,
    pub fragmentation_basis_points: u32,
    pub conflicts: usize,
}

/// A reserved guest address space with mapped regions and a first-fit allocator.
#[derive(Debug)]
pub struct GuestSpace {
    arena: GuestArena,
    base: u64,
    len: u64,
    host_page: u64,
    host_shift: u32,
    /// Coarse extent of all lazy regions; most guest accesses lie outside it and skip the
    /// lazy-page check entirely.
    lazy_start: u64,
    lazy_end: u64,
    /// One bit per host page in the reservation: set while a lazy region page still needs
    /// committing. Allocated only when the first lazy region exists.
    lazy_pending: Vec<u64>,
    regions: Vec<Region>,
    free: Vec<FreeRun>,
    conflicts: Vec<SharedPage>,
    /// Incremented after any change that can alter executable guest bytes. The main-thread
    /// instruction cache reads this without taking the space mutex; guest-thread writes go
    /// through the same `GuestSpace`, so they invalidate it too.
    epoch: Arc<AtomicU64>,
}

impl GuestSpace {
    /// Reserves `len` bytes of guest address space at `base`.
    ///
    /// `base` must be host-page aligned so that a guest page is never split across two host
    /// pages. Nothing is committed until a region is mapped or allocated.
    pub fn reserve(base: u64, len: u64) -> io::Result<Self> {
        let host_page = host_page_size() as u64;
        if !base.is_multiple_of(host_page) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("guest base 0x{base:x} is not {host_page:#x} aligned"),
            ));
        }
        let len = len
            .checked_add(host_page - 1)
            .map(|len| len & !(host_page - 1))
            .filter(|len| *len > 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "space length overflows"))?;
        base.checked_add(len).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the guest address space wraps around",
            )
        })?;
        let arena = GuestArena::reserve(usize::try_from(len).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "space is larger than this host",
            )
        })?)?;
        let len = arena.len() as u64;
        let host_page = arena.page_size() as u64;
        let host_shift = host_page.trailing_zeros();
        Ok(Self {
            arena,
            base,
            len,
            host_page,
            host_shift,
            lazy_start: u64::MAX,
            lazy_end: 0,
            lazy_pending: Vec::new(),
            regions: Vec::new(),
            free: vec![FreeRun { start: base, len }],
            conflicts: Vec::new(),
            epoch: Arc::new(AtomicU64::new(0)),
        })
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn end(&self) -> u64 {
        self.base + self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn host_page_size(&self) -> usize {
        self.arena.page_size()
    }

    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    pub fn conflicts(&self) -> &[SharedPage] {
        &self.conflicts
    }

    pub fn region_at(&self, address: u64) -> Option<&Region> {
        // `regions` is kept sorted by start by every mutation. Find the last region whose start
        // is at or below the address, then confirm that address is still inside its half-open
        // range; the next region starts above it, so no linear scan is needed.
        let index = self
            .regions
            .partition_point(|region| region.start <= address);
        index
            .checked_sub(1)
            .and_then(|index| self.regions.get(index))
            .filter(|region| region.contains(address))
    }

    pub fn region_named(&self, label: &str) -> Option<&Region> {
        self.regions.iter().find(|region| region.label == label)
    }

    /// Maps an exact guest range, copying `bytes` into it when given.
    ///
    /// The range is rounded out to guest pages; `len` is the rounded length. A later mapping
    /// must not overlap it, and the range must lie inside the reservation.
    pub fn map(
        &mut self,
        start: u64,
        len: u64,
        protection: Protection,
        kind: RegionKind,
        label: &str,
        bytes: Option<&[u8]>,
    ) -> Result<Region, SpaceError> {
        self.map_inner(start, len, protection, kind, label, bytes, false)
    }

    /// Allocates a fresh guest range whose host pages are committed on first access.
    ///
    /// The guest-visible region has `protection` immediately, but the host mapping stays
    /// uncommitted until a read, fetch or write touches a host page. This is used for large
    /// virtual reservations (GPU windows) that are mostly empty. Alignment and length are
    /// rounded to host pages so a lazy host page is never shared with a neighbour.
    pub fn allocate_lazy(
        &mut self,
        len: u64,
        align: u64,
        protection: Protection,
        kind: RegionKind,
        label: &str,
    ) -> Result<Region, SpaceError> {
        let host = self.host_page;
        let align = if align == 0 { host } else { align };
        if !align.is_power_of_two() {
            return Err(SpaceError::TooLarge);
        }
        self.allocate_lazy_aligned(len, align.max(host), protection, kind, label)
    }

    fn allocate_lazy_aligned(
        &mut self,
        len: u64,
        align: u64,
        protection: Protection,
        kind: RegionKind,
        label: &str,
    ) -> Result<Region, SpaceError> {
        let host = self.host_page;
        let len = align_up(len, host).ok_or(SpaceError::TooLarge)?;
        if len == 0 {
            return Err(SpaceError::TooLarge);
        }
        let start = self
            .free
            .iter()
            .find_map(|run| {
                let start = align_up(run.start, align)?;
                (start.checked_add(len)? <= run.start + run.len).then_some(start)
            })
            .ok_or(SpaceError::OutOfMemory)?;
        self.map_inner(start, len, protection, kind, label, None, true)
    }

    /// Allocates a fresh guest range, first fit, with `align` (default: guest page).
    pub fn allocate(
        &mut self,
        len: u64,
        align: u64,
        protection: Protection,
        kind: RegionKind,
        label: &str,
    ) -> Result<Region, SpaceError> {
        let align = if align == 0 { GUEST_PAGE } else { align };
        if !align.is_power_of_two() {
            return Err(SpaceError::TooLarge);
        }
        let len = align_up(len, GUEST_PAGE).ok_or(SpaceError::TooLarge)?;
        if len == 0 {
            return Err(SpaceError::TooLarge);
        }
        let start = self
            .free
            .iter()
            .find_map(|run| {
                let start = align_up(run.start, align)?;
                (start.checked_add(len)? <= run.start + run.len).then_some(start)
            })
            .ok_or(SpaceError::OutOfMemory)?;
        self.map(start, len, protection, kind, label, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn map_inner(
        &mut self,
        start: u64,
        len: u64,
        protection: Protection,
        kind: RegionKind,
        label: &str,
        bytes: Option<&[u8]>,
        lazy: bool,
    ) -> Result<Region, SpaceError> {
        let page = if lazy { self.host_page } else { GUEST_PAGE };
        let len = align_up(len, page).ok_or(SpaceError::TooLarge)?;
        if len == 0 {
            return Err(SpaceError::TooLarge);
        }
        let end = start.checked_add(len).ok_or(SpaceError::TooLarge)?;
        if start < self.base || end > self.end() {
            return Err(SpaceError::OutOfRange);
        }
        if lazy
            && (!(start - self.base).is_multiple_of(self.host_page)
                || !len.is_multiple_of(self.host_page))
        {
            return Err(SpaceError::TooLarge);
        }
        if self
            .regions
            .iter()
            .any(|region| start < region.end() && region.start < end)
        {
            return Err(SpaceError::Overlap);
        }
        if let Some(bytes) = bytes {
            if lazy {
                return Err(SpaceError::TooLarge);
            }
            if bytes.len() as u64 > len {
                return Err(SpaceError::TooLarge);
            }
        }
        if lazy && self.lazy_pending.is_empty() {
            let pages =
                usize::try_from(self.len >> self.host_shift).map_err(|_| SpaceError::TooLarge)?;
            let words = pages.div_ceil(64);
            let mut bits = Vec::new();
            bits.try_reserve_exact(words)
                .map_err(|_| SpaceError::OutOfMemory)?;
            bits.resize(words, 0_u64);
            self.lazy_pending = bits;
        }
        let previous_free = self.free.clone();
        if let Err(error) = self.take_free(start, len) {
            self.free = previous_free;
            return Err(error);
        }
        let region = Region {
            label: label.to_owned(),
            start,
            len,
            protection,
            kind,
            lazy,
        };
        // Bump before the first guest-visible mutation. If the host refuses a page and the
        // rollback is partial, the epoch must already be ahead of every cached window.
        self.bump_epoch();
        self.regions.push(region.clone());
        self.regions.sort_by_key(|region| region.start);
        if lazy {
            self.lazy_start = self.lazy_start.min(region.start);
            self.lazy_end = self.lazy_end.max(region.end());
            let first = ((region.start - self.base) >> self.host_shift) as usize;
            let last = ((region.end() - 1 - self.base) >> self.host_shift) as usize;
            set_bits(&mut self.lazy_pending, first, last);
            return Ok(region);
        }
        // The bytes are installed while the range is writable; the region's own protection is
        // applied afterwards, so a read-only or executable mapping still receives its contents.
        // A host refusal must not leave a region that is mapped in bookkeeping but not in the
        // host, so every step after `take_free` is rolled back on error.
        let installed = (|| -> Result<(), SpaceError> {
            self.apply_protections(start, end, Some(Protection::ReadWrite))?;
            if let Some(bytes) = bytes {
                self.arena
                    .write(offset_of(self.base, start)?, bytes.len())?
                    .copy_from_slice(bytes);
            }
            self.apply_protections(start, end, None)
        })();
        if let Err(error) = installed {
            self.regions.retain(|mapped| mapped.start != start);
            self.free = previous_free;
            // Restore the pages that still belong to neighbours after the partially applied
            // mapping; a best-effort restore is better than leaving a writable code page.
            let _ = self.apply_protections(start, end, None);
            return Err(error);
        }
        Ok(region)
    }

    /// Maps a page-aligned guest range from a shared file, so another guest range mapped from
    /// the same file shares its physical pages. The range must lie in a writable mapped region.
    pub fn map_shared_file(
        &mut self,
        start: u64,
        len: u64,
        file: &std::fs::File,
        file_offset: u64,
    ) -> Result<(), SpaceError> {
        if len == 0 {
            return Err(SpaceError::TooLarge);
        }
        self.check(start, len, Protection::ReadWrite)?;
        let host = self.host_page;
        if !start.is_multiple_of(host)
            || !len.is_multiple_of(host)
            || !file_offset.is_multiple_of(host)
        {
            return Err(SpaceError::TooLarge);
        }
        let end = start.checked_add(len).ok_or(SpaceError::TooLarge)?;
        let offset = offset_of(self.base, start)?;
        let len = usize::try_from(len).map_err(|_| SpaceError::TooLarge)?;
        self.arena.map_shared_file(offset, len, file, file_offset)?;
        if !self.lazy_pending.is_empty() {
            let first = ((start - self.base) >> self.host_shift) as usize;
            let last = ((end - 1 - self.base) >> self.host_shift) as usize;
            clear_bits(&mut self.lazy_pending, first, last);
        }
        self.bump_epoch();
        Ok(())
    }

    /// Commits zeroed host pages for a writable guest range inside a lazy reservation. This is
    /// used when a native GPU resource aliases the range before the CPU touches it.
    pub fn commit_lazy_range(&mut self, address: u64, len: u64) -> Result<(), SpaceError> {
        if len == 0 {
            return Err(SpaceError::TooLarge);
        }
        self.check(address, len, Protection::ReadWrite)?;
        self.materialize_lazy(address, len)
    }

    /// Returns the host address of a fully mapped, writable, host-page-aligned guest range. A
    /// lazy page that was never materialized or was detached from its shared file is refused, so
    /// a caller cannot hand Metal a pointer to an uncommitted zero page. Callers must keep the
    /// mapping alive while a native GPU object uses the pointer.
    pub fn host_pointer(&self, address: u64, len: u64) -> Result<*mut u8, SpaceError> {
        if len == 0 {
            return Err(SpaceError::TooLarge);
        }
        self.check(address, len, Protection::ReadWrite)?;
        let host = self.host_page;
        if !(address - self.base).is_multiple_of(host) || !len.is_multiple_of(host) {
            return Err(SpaceError::TooLarge);
        }
        let offset = offset_of(self.base, address)?;
        let len = usize::try_from(len).map_err(|_| SpaceError::TooLarge)?;
        if !self.lazy_pending.is_empty() {
            let first = offset >> self.host_shift;
            let last = (offset + len - 1) >> self.host_shift;
            if any_bit(&self.lazy_pending, first, last) {
                return Err(SpaceError::NotReadable);
            }
        }
        self.arena.host_pointer(offset, len).map_err(Into::into)
    }

    /// Detaches a page-aligned range from its shared file and leaves it uncommitted inside its
    /// lazy region. A later access faults in fresh zero pages.
    pub fn decommit_physical_range(&mut self, start: u64, len: u64) -> Result<(), SpaceError> {
        if len == 0 {
            return Ok(());
        }
        let end = start.checked_add(len).ok_or(SpaceError::TooLarge)?;
        let Some(region) = self.region_at(start).cloned() else {
            return Err(SpaceError::NoRegion);
        };
        if !region.lazy || start < region.start || end > region.end() {
            return Err(SpaceError::NoRegion);
        }
        self.check(start, len, Protection::Read)?;
        let host = self.host_page;
        if !start.is_multiple_of(host) || !len.is_multiple_of(host) {
            return Err(SpaceError::TooLarge);
        }
        let offset = offset_of(self.base, start)?;
        let len = usize::try_from(len).map_err(|_| SpaceError::TooLarge)?;
        self.arena.decommit(offset, len)?;
        if self.lazy_pending.is_empty() {
            let pages =
                usize::try_from(self.len >> self.host_shift).map_err(|_| SpaceError::TooLarge)?;
            let words = pages.div_ceil(64);
            let mut bits = Vec::new();
            bits.try_reserve_exact(words)
                .map_err(|_| SpaceError::OutOfMemory)?;
            bits.resize(words, 0_u64);
            self.lazy_pending = bits;
        }
        let first = ((start - self.base) >> self.host_shift) as usize;
        let last = ((end - 1 - self.base) >> self.host_shift) as usize;
        set_bits(&mut self.lazy_pending, first, last);
        self.recompute_lazy_bounds();
        self.bump_epoch();
        Ok(())
    }

    /// Unmaps the region that starts at `start` and returns its pages to the allocator.
    pub fn unmap(&mut self, start: u64) -> Result<Region, SpaceError> {
        let index = self
            .regions
            .iter()
            .position(|region| region.start == start)
            .ok_or(SpaceError::NoRegion)?;
        let previous_free = self.free.clone();
        // Bump before touching the mapping, so a failed host decommit cannot leave a cached
        // window ahead of the rollback.
        self.bump_epoch();
        let previous_lazy = (self.lazy_start, self.lazy_end);
        let region = self.regions.remove(index);
        if region.lazy {
            self.recompute_lazy_bounds();
        }
        self.free.push(FreeRun {
            start: region.start,
            len: region.len,
        });
        self.coalesce_free();
        // Release only the host pages no other region still uses. If the host refuses, put the
        // region and the allocator back exactly as they were; a partial host decommit is
        // repaired by re-applying the still-live neighbours' protections.
        if let Err(error) = self.apply_protections(region.start, region.end(), None) {
            self.free = previous_free;
            self.regions.push(region.clone());
            self.regions.sort_by_key(|region| region.start);
            (self.lazy_start, self.lazy_end) = previous_lazy;
            let _ = self.apply_protections(region.start, region.end(), None);
            return Err(error);
        }
        if region.lazy {
            let first = ((region.start - self.base) >> self.host_shift) as usize;
            let last = ((region.end() - 1 - self.base) >> self.host_shift) as usize;
            clear_bits(&mut self.lazy_pending, first, last);
            if self.lazy_start == u64::MAX {
                self.lazy_pending = Vec::new();
            }
        }
        Ok(region)
    }

    /// Changes the protection of an already mapped range.
    pub fn protect(
        &mut self,
        start: u64,
        len: u64,
        protection: Protection,
    ) -> Result<(), SpaceError> {
        let end = start.checked_add(len).ok_or(SpaceError::TooLarge)?;
        let mut covered = 0_u64;
        let mut targets = Vec::new();
        for (index, region) in self.regions.iter().enumerate() {
            if region.start < end && start < region.end() {
                let from = region.start.max(start);
                let to = region.end().min(end);
                covered += to - from;
                if from == region.start && to == region.end() {
                    targets.push(index);
                    continue;
                }
                return Err(SpaceError::Overlap);
            }
        }
        if covered != end.saturating_sub(start) {
            return Err(SpaceError::NoRegion);
        }
        let previous: Vec<Protection> = targets
            .iter()
            .map(|index| self.regions[*index].protection)
            .collect();
        // Bump before changing guest protections; a failed host mprotect must not leave the
        // instruction window valid against a partially changed mapping.
        self.bump_epoch();
        for index in &targets {
            self.regions[*index].protection = protection;
        }
        // Lazy regions change only the host pages they already materialized. Their untouched
        // pages stay uncommitted and will use the new protection when first touched.
        let mut ranges: Vec<(u64, u64)> = Vec::with_capacity(targets.len());
        for index in &targets {
            let region = &self.regions[*index];
            if region.lazy {
                let offset = offset_of(self.base, region.start)?;
                let len = usize::try_from(region.len).map_err(|_| SpaceError::TooLarge)?;
                for (chunk_start, chunk_end) in self.arena.committed_ranges_in(offset, len) {
                    ranges.push((self.base + chunk_start as u64, self.base + chunk_end as u64));
                }
            } else {
                ranges.push((region.start, region.end()));
            }
        }
        let applied = ranges.iter().try_for_each(|(range_start, range_end)| {
            self.apply_protections(*range_start, *range_end, None)
        });
        if let Err(error) = applied {
            for (index, old) in targets.iter().zip(previous) {
                self.regions[*index].protection = old;
            }
            for (range_start, range_end) in &ranges {
                let _ = self.apply_protections(*range_start, *range_end, None);
            }
            return Err(error);
        }
        Ok(())
    }

    /// A diagnostic snapshot of the address space and its allocator.
    ///
    /// `fragmentation_basis_points` is `(free - largest_free) / free` in hundredths of a
    /// percent. It is zero when there is no free memory. These counters are cheap to compute
    /// and are intended for loader/runtime reports, not the interpreter's hot path.
    pub fn diagnostics(&self) -> SpaceDiagnostics {
        let free_bytes: u64 = self.free.iter().map(|run| run.len).sum();
        let largest_free = self.free.iter().map(|run| run.len).max().unwrap_or(0);
        let fragmentation_basis_points = if free_bytes == 0 {
            0
        } else {
            let fragmented = free_bytes.saturating_sub(largest_free);
            u32::try_from(fragmented.saturating_mul(10_000) / free_bytes).unwrap_or(u32::MAX)
        };
        SpaceDiagnostics {
            memory: self.arena.stats(),
            regions: self.regions.len(),
            free_runs: self.free.len(),
            free_bytes,
            largest_free,
            fragmentation_basis_points,
            conflicts: self.conflicts.len(),
        }
    }

    /// Reads guest memory, enforcing every region the range touches.
    pub fn read(&mut self, address: u64, len: usize) -> Result<&[u8], SpaceError> {
        let length = len as u64;
        self.check(address, length, Protection::Read)?;
        self.materialize_lazy(address, length)?;
        self.arena
            .read(offset_of(self.base, address)?, len)
            .map_err(Into::into)
    }

    /// Reads instruction bytes from an executable region. This is deliberately separate from
    /// [`Self::read`]: heap, stack and data regions are readable but must not become code merely
    /// because the interpreter can fetch bytes through the same host mapping.
    pub fn fetch(&mut self, address: u64, len: usize) -> Result<&[u8], SpaceError> {
        let length = len as u64;
        self.check(address, length, Protection::ReadExecute)?;
        self.materialize_lazy(address, length)?;
        self.arena
            .read(offset_of(self.base, address)?, len)
            .map_err(Into::into)
    }

    /// Writes guest memory, enforcing every region the range touches.
    pub fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), SpaceError> {
        let length = bytes.len() as u64;
        self.check(address, length, Protection::ReadWrite)?;
        self.materialize_lazy(address, length)?;
        self.arena
            .write(offset_of(self.base, address)?, bytes.len())?
            .copy_from_slice(bytes);
        // A cached instruction window cannot cheaply prove which guest page a write reached —
        // aliases and mixed-protection host pages make that unsafe. Invalidate on every
        // successful write; the fetch window is only an optimisation, never a coherence claim.
        self.bump_epoch();
        Ok(())
    }

    /// Fast path: skip the lazy check unless the access can overlap a lazy window.
    #[inline]
    fn materialize_lazy(&mut self, address: u64, len: u64) -> Result<(), SpaceError> {
        if len == 0
            || self.lazy_pending.is_empty()
            || address >= self.lazy_end
            || address.saturating_add(len) <= self.lazy_start
        {
            return Ok(());
        }
        let end = address.checked_add(len).ok_or(SpaceError::TooLarge)?;
        let first = ((address - self.base) >> self.host_shift) as usize;
        let last = ((end - 1 - self.base) >> self.host_shift) as usize;
        if !any_bit(&self.lazy_pending, first, last) {
            return Ok(());
        }
        self.materialize(address, end)
    }

    /// Keeps the coarse lazy extent tight after a lazy window is unmapped.
    fn recompute_lazy_bounds(&mut self) {
        let mut start = u64::MAX;
        let mut end = 0_u64;
        for region in &self.regions {
            if region.lazy {
                start = start.min(region.start);
                end = end.max(region.end());
            }
        }
        self.lazy_start = start;
        self.lazy_end = end;
    }

    /// Commits the host pages that cover a first access to a lazy region.
    fn materialize(&mut self, start: u64, end: u64) -> Result<(), SpaceError> {
        let host = self.host_page;
        let first = self.base + ((start - self.base) & !(host - 1));
        let last = self.base + align_up(end - self.base, host).ok_or(SpaceError::TooLarge)?;
        if first >= last {
            return Ok(());
        }
        self.apply_protections(first, last, None)?;
        let first_page = ((first - self.base) >> self.host_shift) as usize;
        let last_page = ((last - 1 - self.base) >> self.host_shift) as usize;
        clear_bits(&mut self.lazy_pending, first_page, last_page);
        Ok(())
    }

    /// The shared executable-memory revision. It is exposed separately so an adapter can check
    /// its instruction window without taking the guest-space mutex.
    pub fn epoch_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.epoch)
    }

    fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::Release);
    }

    pub fn read_u32(&mut self, address: u64) -> Result<u32, SpaceError> {
        let bytes = self.read(address, 4)?;
        Ok(u32::from_le_bytes(bytes.try_into().expect("four bytes")))
    }

    pub fn read_u64(&mut self, address: u64) -> Result<u64, SpaceError> {
        let bytes = self.read(address, 8)?;
        Ok(u64::from_le_bytes(bytes.try_into().expect("eight bytes")))
    }

    pub fn write_u32(&mut self, address: u64, value: u32) -> Result<(), SpaceError> {
        self.write(address, &value.to_le_bytes())
    }

    pub fn write_u64(&mut self, address: u64, value: u64) -> Result<(), SpaceError> {
        self.write(address, &value.to_le_bytes())
    }

    /// The host-arena offset of a guest address inside the reservation.
    pub fn translate(&self, address: u64) -> Option<usize> {
        let offset = address.checked_sub(self.base)?;
        if offset >= self.len {
            return None;
        }
        usize::try_from(offset).ok()
    }

    pub fn stats(&self) -> crate::MemoryStats {
        self.arena.stats()
    }

    /// Every event that needs a host page to be both writable and executable is recorded here.
    /// Recomputes each host page's protection from the regions that cover it.
    ///
    /// `forced` commits the window with one protection first; mapping uses it to make a
    /// read-only region writable long enough to install its bytes.
    fn apply_protections(
        &mut self,
        start: u64,
        end: u64,
        forced: Option<Protection>,
    ) -> Result<(), SpaceError> {
        let host = self.arena.page_size() as u64;
        let first = self.base + ((start - self.base) & !(host - 1));
        let last = self.base + align_up(end - self.base, host).ok_or(SpaceError::TooLarge)?;
        let mut page = first;
        while page < last {
            let page_end = (page + host).min(self.end());
            let overlapping: Vec<&Region> = self
                .regions
                .iter()
                .filter(|region| region.start < page_end && region.end() > page)
                .collect();
            if overlapping.is_empty() {
                // Nothing there any more: return the whole hole to the reservation in one call.
                // Regions are sorted, so the next region start bounds the hole directly instead of
                // scanning every host page (a busy 16 GiB virtual window has a million host
                // pages on Apple silicon).
                let next_index = self
                    .regions
                    .partition_point(|region| region.start < page_end);
                let next_start = self
                    .regions
                    .get(next_index)
                    .map(|region| region.start)
                    .unwrap_or_else(|| self.end());
                let next_page = self.base + ((next_start - self.base) & !(host - 1));
                let run_end = next_page.max(page_end).min(last);
                let offset = offset_of(self.base, page)?;
                let len = (run_end - page) as usize;
                if self.arena.has_committed_in(offset, len) {
                    self.arena.decommit(offset, len)?;
                }
                page = run_end;
                continue;
            }
            // The conflict is a property of the regions, not of the protection the page ends
            // up with: a page with code and data on it is reported even though it is kept
            // writable.
            let wants_execute = overlapping
                .iter()
                .any(|region| region.protection == Protection::ReadExecute);
            let wants_write = overlapping
                .iter()
                .any(|region| region.protection == Protection::ReadWrite);
            if wants_execute && wants_write {
                let names = overlapping
                    .iter()
                    .map(|region| region.label.clone())
                    .collect();
                if !self
                    .conflicts
                    .iter()
                    .any(|conflict| conflict.host_page == page)
                {
                    self.conflicts.push(SharedPage {
                        host_page: page,
                        regions: names,
                    });
                }
            }
            let protection = forced.unwrap_or_else(|| union(&overlapping));
            // Coalesce adjacent pages with the same effective protection. A 16 GiB anonymous
            // reservation is one mprotect, not a million separate VM mappings; macOS otherwise
            // runs out of map entries long before the guest address space is full.
            let mut run_end = page_end;
            while run_end < last {
                let next_end = (run_end + host).min(self.end());
                let next_overlapping: Vec<&Region> = self
                    .regions
                    .iter()
                    .filter(|region| region.start < next_end && region.end() > run_end)
                    .collect();
                if next_overlapping.is_empty() {
                    break;
                }
                let next_execute = next_overlapping
                    .iter()
                    .any(|region| region.protection == Protection::ReadExecute);
                let next_write = next_overlapping
                    .iter()
                    .any(|region| region.protection == Protection::ReadWrite);
                if next_execute && next_write {
                    let names = next_overlapping
                        .iter()
                        .map(|region| region.label.clone())
                        .collect();
                    if !self
                        .conflicts
                        .iter()
                        .any(|conflict| conflict.host_page == run_end)
                    {
                        self.conflicts.push(SharedPage {
                            host_page: run_end,
                            regions: names,
                        });
                    }
                }
                if forced.unwrap_or_else(|| union(&next_overlapping)) != protection {
                    break;
                }
                run_end = next_end;
            }
            let offset = offset_of(self.base, page)?;
            self.arena
                .commit_protected(offset, (run_end - page) as usize, protection)
                .map_err(SpaceError::from)?;
            page = run_end;
        }
        Ok(())
    }

    fn check(&self, address: u64, len: u64, access: Protection) -> Result<(), SpaceError> {
        let end = address
            .checked_add(len.max(1))
            .ok_or(SpaceError::TooLarge)?;
        if address < self.base || end > self.end() {
            return Err(SpaceError::OutOfRange);
        }
        if len == 0 {
            return Ok(());
        }
        let mut cursor = address;
        while cursor < end {
            let region = self.region_at(cursor).ok_or(SpaceError::NotReadable)?;
            let accessible = match access {
                Protection::Read => true,
                Protection::ReadWrite => region.protection.is_writable(),
                Protection::ReadExecute => region.protection == Protection::ReadExecute,
            };
            if !accessible {
                return Err(match access {
                    Protection::Read => SpaceError::NotReadable,
                    Protection::ReadWrite => SpaceError::NotWritable,
                    Protection::ReadExecute => SpaceError::NotExecutable,
                });
            }
            cursor = region.end().min(end);
        }
        Ok(())
    }

    fn take_free(&mut self, start: u64, len: u64) -> Result<(), SpaceError> {
        let end = start + len;
        let mut next = Vec::with_capacity(self.free.len() + 1);
        let mut covered = 0_u64;
        for run in self.free.drain(..) {
            let run_end = run.start + run.len;
            if run_end <= start || run.start >= end {
                next.push(run);
                continue;
            }
            covered += run_end.min(end) - run.start.max(start);
            if run.start < start {
                next.push(FreeRun {
                    start: run.start,
                    len: start - run.start,
                });
            }
            if run_end > end {
                next.push(FreeRun {
                    start: end,
                    len: run_end - end,
                });
            }
        }
        self.free = next;
        self.coalesce_free();
        if covered != len {
            return Err(SpaceError::Overlap);
        }
        Ok(())
    }

    fn coalesce_free(&mut self) {
        self.free.sort_by_key(|run| run.start);
        let mut merged: Vec<FreeRun> = Vec::with_capacity(self.free.len());
        for run in self.free.drain(..) {
            if let Some(last) = merged.last_mut() {
                if last.start + last.len == run.start {
                    last.len += run.len;
                    continue;
                }
            }
            merged.push(run);
        }
        self.free = merged;
    }
}

/// The union of overlapping regions' protections. Writable wins over executable so the host page
/// never becomes W^X; the conflict is reported by the caller.
fn union(regions: &[&Region]) -> Protection {
    if regions
        .iter()
        .any(|region| region.protection == Protection::ReadWrite)
    {
        Protection::ReadWrite
    } else if regions
        .iter()
        .any(|region| region.protection == Protection::ReadExecute)
    {
        Protection::ReadExecute
    } else {
        Protection::Read
    }
}

fn offset_of(base: u64, address: u64) -> Result<usize, SpaceError> {
    usize::try_from(address.checked_sub(base).ok_or(SpaceError::OutOfRange)?)
        .map_err(|_| SpaceError::TooLarge)
}

/// The mask of bits in `word` that fall inside the inclusive page range `first..=last`.
#[inline]
fn bit_range_mask(word: usize, first: usize, last: usize) -> u64 {
    let first_word = first / 64;
    let last_word = last / 64;
    let low = if word == first_word { first % 64 } else { 0 };
    let high = if word == last_word { last % 64 } else { 63 };
    let high_mask = if high == 63 {
        u64::MAX
    } else {
        (1_u64 << (high + 1)) - 1
    };
    high_mask & (u64::MAX << low)
}

/// Tests whether any bit in the inclusive page range is set.
#[inline]
fn any_bit(bits: &[u64], first: usize, last: usize) -> bool {
    let first_word = first / 64;
    let last_word = last / 64;
    if last_word >= bits.len() {
        return false;
    }
    for (offset, word) in bits[first_word..=last_word].iter().enumerate() {
        if word & bit_range_mask(first_word + offset, first, last) != 0 {
            return true;
        }
    }
    false
}

/// Sets every bit in the inclusive page range.
fn set_bits(bits: &mut [u64], first: usize, last: usize) {
    let first_word = first / 64;
    let last_word = last / 64;
    if last_word >= bits.len() {
        return;
    }
    for (offset, word) in bits[first_word..=last_word].iter_mut().enumerate() {
        *word |= bit_range_mask(first_word + offset, first, last);
    }
}

/// Clears every bit in the inclusive page range.
fn clear_bits(bits: &mut [u64], first: usize, last: usize) {
    let first_word = first / 64;
    let last_word = last / 64;
    if last_word >= bits.len() {
        return;
    }
    for (offset, word) in bits[first_word..=last_word].iter_mut().enumerate() {
        *word &= !bit_range_mask(first_word + offset, first, last);
    }
}

fn align_up(value: u64, align: u64) -> Option<u64> {
    if align == 0 {
        return None;
    }
    value.checked_add(align - 1).map(|sum| sum & !(align - 1))
}

fn host_page_size() -> usize {
    // SAFETY: sysconf is safe to call; a failure returns -1.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size > 0 {
        size as usize
    } else {
        0x4000
    }
}

/// A [`GuestSpace`] that can be shared by guest threads.
///
/// Every host thread that touches guest memory locks it for the duration of one access. The
/// interpreter's `Memory` implementation for this type does exactly that, so two guest threads
/// can never observe a half-written cell and no subsystem keeps a second mapping.
#[derive(Debug)]
pub struct SharedSpace(pub Mutex<GuestSpace>);

impl SharedSpace {
    pub fn new(space: GuestSpace) -> Self {
        Self(Mutex::new(space))
    }

    /// Clones the executable-memory revision handle so an interpreter can check for code writes
    /// without taking the guest-space mutex on every instruction.
    pub fn epoch_handle(&self) -> Option<Arc<AtomicU64>> {
        self.with(|space| space.epoch_handle()).ok()
    }

    /// Host address for a fully mapped writable guest range, if every page is backed.
    pub fn host_pointer(&self, address: u64, len: u64) -> Option<*mut u8> {
        self.with(|space| space.host_pointer(address, len).ok())
            .ok()
            .flatten()
    }

    /// Runs `body` with the space locked. A poisoned lock is a fatal engine bug, so it is
    /// reported as an I/O error rather than silently ignored.
    pub fn with<R>(&self, body: impl FnOnce(&mut GuestSpace) -> R) -> io::Result<R> {
        let mut space = self
            .0
            .lock()
            .map_err(|_| io::Error::other("the guest address space lock is poisoned"))?;
        Ok(body(&mut space))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1_0000_0000;

    fn space() -> GuestSpace {
        GuestSpace::reserve(BASE, 0x4_0000).expect("reserve")
    }

    #[test]
    fn commit_lazy_range_materializes_zeroed_host_pages() {
        let mut space = space();
        let host = space.host_page_size() as u64;
        let region = space
            .allocate_lazy(
                host * 2,
                host,
                Protection::ReadWrite,
                RegionKind::Heap,
                "lazy commit test",
            )
            .expect("allocate lazy");
        assert!(
            space.host_pointer(region.start, host).is_err(),
            "uncommitted lazy pages must not yield a host pointer"
        );
        space
            .commit_lazy_range(region.start, host)
            .expect("commit lazy range");
        let pointer = space
            .host_pointer(region.start, host)
            .expect("materialized pointer");
        let bytes = unsafe { std::slice::from_raw_parts(pointer, host as usize) };
        assert!(bytes.iter().all(|byte| *byte == 0));
        assert!(
            space.host_pointer(region.start + host, host).is_err(),
            "only the requested lazy pages are materialized"
        );
    }

    #[test]
    fn writes_and_layout_changes_advance_the_epoch() {
        let mut space = space();
        let epoch = Arc::clone(&space.epoch);
        assert!(epoch.load(Ordering::Acquire) == 0);

        space
            .map(
                BASE,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Image,
                "data",
                Some(b"data"),
            )
            .expect("map data");
        let after_map = epoch.load(Ordering::Acquire);
        assert!(after_map > 0, "mapping changes executable layout");

        space.write(BASE, b"text").expect("write data");
        let after_write = epoch.load(Ordering::Acquire);
        assert!(
            after_write > after_map,
            "a guest write invalidates the window"
        );

        space
            .protect(BASE, 0x1000, Protection::Read)
            .expect("protect data");
        let after_protect = epoch.load(Ordering::Acquire);
        assert!(after_protect > after_write, "protection changes invalidate");

        space.unmap(BASE).expect("unmap data");
        assert!(
            epoch.load(Ordering::Acquire) > after_protect,
            "unmapping invalidates"
        );
    }

    #[test]
    fn maps_and_reads_bytes_at_guest_addresses() {
        let mut space = space();
        let region = space
            .map(
                BASE,
                0x3000,
                Protection::ReadWrite,
                RegionKind::Image,
                "image",
                Some(b"hello"),
            )
            .expect("map");
        assert_eq!(region.len, 0x3000);
        assert_eq!(space.read(BASE, 5).expect("read"), b"hello");
        space.write(BASE + 0x1000, b"world").expect("write");
        assert_eq!(space.read(BASE + 0x1000, 5).expect("read"), b"world");
        assert_eq!(space.translate(BASE + 0x1000), Some(0x1000));
        assert_eq!(space.translate(BASE + 0x4_0000), None);
    }

    #[test]
    fn unmapping_a_neighbour_does_not_decommit_a_shared_host_page() {
        let mut space = space();
        space
            .map(
                BASE,
                0x1000,
                Protection::ReadExecute,
                RegionKind::Image,
                "code",
                Some(b"\xc3"),
            )
            .expect("map code");
        space
            .map(
                BASE + 0x1000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Image,
                "data",
                Some(b"data"),
            )
            .expect("map data");
        let stack = space
            .allocate(
                0x1_0000,
                GUEST_PAGE,
                Protection::ReadWrite,
                RegionKind::Stack,
                "stack",
            )
            .expect("stack");
        assert_eq!(space.read(BASE + 0x1000, 4).expect("data"), b"data");
        space.unmap(stack.start).expect("unmap");
        assert_eq!(
            space
                .read(BASE + 0x1000, 4)
                .expect("data survives its neighbour"),
            b"data"
        );
    }

    #[test]
    fn enforces_read_only_and_unmapped_ranges() {
        let mut space = space();
        space
            .map(
                BASE,
                0x1000,
                Protection::Read,
                RegionKind::Image,
                "ro",
                Some(b"x"),
            )
            .expect("map");
        assert_eq!(space.read(BASE, 1).expect("read"), b"x");
        assert!(matches!(
            space.write(BASE, b"y"),
            Err(SpaceError::NotWritable)
        ));
        assert!(space.read(BASE + 0x1000, 1).is_err(), "unmapped page");
        assert!(space.read(BASE - 1, 1).is_err(), "outside the space");
    }

    #[test]
    fn region_lookup_handles_gaps_neighbours_and_the_final_region() {
        let mut space = space();
        space
            .map(
                BASE,
                0x1000,
                Protection::Read,
                RegionKind::Custom,
                "first",
                None,
            )
            .expect("first");
        space
            .map(
                BASE + 0x1000,
                0x2000,
                Protection::ReadWrite,
                RegionKind::Custom,
                "second",
                None,
            )
            .expect("second");
        space
            .map(
                BASE + 0x3f000,
                0x1000,
                Protection::ReadExecute,
                RegionKind::Image,
                "final",
                None,
            )
            .expect("final");
        assert_eq!(space.region_at(BASE - 1), None);
        assert_eq!(
            space.region_at(BASE).map(|r| r.label.as_str()),
            Some("first")
        );
        assert_eq!(
            space.region_at(BASE + 0xfff).map(|r| r.label.as_str()),
            Some("first")
        );
        assert_eq!(
            space.region_at(BASE + 0x1000).map(|r| r.label.as_str()),
            Some("second"),
            "an adjacent region starts exactly at its own boundary"
        );
        assert_eq!(
            space.region_at(BASE + 0x2fff).map(|r| r.label.as_str()),
            Some("second")
        );
        assert_eq!(space.region_at(BASE + 0x3000), None, "gap between regions");
        assert_eq!(
            space.region_at(BASE + 0x3f000).map(|r| r.label.as_str()),
            Some("final")
        );
        assert_eq!(space.region_at(BASE + 0x40000), None);
    }

    #[test]
    fn spanning_range_checks_each_region_permission() {
        let mut space = space();
        space
            .map(
                BASE,
                0x1000,
                Protection::ReadExecute,
                RegionKind::Image,
                "code",
                Some(&[0x90]),
            )
            .expect("code");
        space
            .map(
                BASE + 0x1000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Custom,
                "data",
                Some(b"data"),
            )
            .expect("data");
        assert_eq!(
            space.read(BASE, 0x2000).expect("read spans both").len(),
            0x2000
        );
        assert_eq!(space.fetch(BASE, 1).expect("execute code"), &[0x90]);
        assert!(matches!(
            space.fetch(BASE + 0x1000, 1),
            Err(SpaceError::NotExecutable)
        ));
        assert!(matches!(
            space.fetch(BASE, 0x1001),
            Err(SpaceError::NotExecutable)
        ));
        assert!(matches!(
            space.check(BASE, 0x2000, Protection::ReadWrite),
            Err(SpaceError::NotWritable)
        ));
        space.write(BASE + 0x1000, b"ok").expect("write data");
        assert!(matches!(
            space.read(BASE + 0x2000, 1),
            Err(SpaceError::NotReadable)
        ));
    }

    #[test]
    fn allocates_first_fit_and_reuses_freed_ranges() {
        let mut space = space();
        let first = space
            .allocate(
                0x2000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "heap 1",
            )
            .expect("alloc");
        let second = space
            .allocate(
                0x2000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "heap 2",
            )
            .expect("alloc");
        assert_eq!(first.start, BASE);
        assert_eq!(second.start, BASE + 0x2000);
        assert_eq!(space.regions().len(), 2);
        space.unmap(first.start).expect("free");
        let third = space
            .allocate(
                0x1000,
                0x1000,
                Protection::Read,
                RegionKind::Custom,
                "reused",
            )
            .expect("alloc");
        assert_eq!(third.start, BASE, "a freed run is reused");
        assert_eq!(third.protection, Protection::Read);
        assert!(space
            .allocate(
                0x10_0000,
                0,
                Protection::Read,
                RegionKind::Custom,
                "too big"
            )
            .is_err());
    }

    #[test]
    fn a_shared_host_page_is_never_writable_and_executable() {
        let mut space = space();
        // Host pages are 16 KiB here; two 4 KiB regions in the same host page.
        space
            .map(
                BASE,
                0x1000,
                Protection::ReadExecute,
                RegionKind::Image,
                "code",
                Some(&[0x90]),
            )
            .expect("code");
        space
            .map(
                BASE + 0x1000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Image,
                "data",
                Some(&[0]),
            )
            .expect("data");
        assert_eq!(space.conflicts().len(), 1);
        assert_eq!(space.conflicts()[0].host_page, BASE);
        // The page is writable and not executable; execution is reported, not granted.
        assert_eq!(
            space.region_at(BASE).map(|r| r.protection),
            Some(Protection::ReadExecute)
        );
    }

    #[test]
    fn protects_a_whole_region_and_reads_it_back() {
        let mut space = space();
        space
            .map(
                BASE,
                0x3000,
                Protection::ReadWrite,
                RegionKind::Image,
                "rw",
                None,
            )
            .expect("map");
        space
            .protect(BASE, 0x3000, Protection::Read)
            .expect("protect");
        assert!(matches!(
            space.write(BASE, b"x"),
            Err(SpaceError::NotWritable)
        ));
        assert_eq!(space.read(BASE, 1).expect("read").len(), 1);
    }

    #[test]
    fn protection_changes_are_transactional() {
        let mut space = space();
        space
            .map(
                BASE,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Custom,
                "a",
                None,
            )
            .expect("first");
        space
            .map(
                BASE + 0x1000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Custom,
                "b",
                None,
            )
            .expect("second");
        // Covers all of `a` but only half of `b`; the request must be refused before any region
        // is changed, not after the first region has already been updated.
        assert!(matches!(
            space.protect(BASE, 0x1800, Protection::Read),
            Err(SpaceError::Overlap)
        ));
        assert_eq!(
            space.region_at(BASE).map(|region| region.protection),
            Some(Protection::ReadWrite)
        );
        assert_eq!(
            space
                .region_at(BASE + 0x1000)
                .map(|region| region.protection),
            Some(Protection::ReadWrite)
        );
    }

    #[test]
    fn fetch_requires_execute_permission_but_read_does_not() {
        let mut space = space();
        let code = space
            .map(
                BASE,
                0x1000,
                Protection::ReadExecute,
                RegionKind::Image,
                "code",
                Some(&[0xf4]),
            )
            .expect("code");
        let data = space
            .map(
                BASE + 0x1000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Image,
                "data",
                Some(b"data"),
            )
            .expect("data");
        assert_eq!(space.fetch(code.start, 1).expect("code fetch"), &[0xf4]);
        assert!(matches!(
            space.fetch(data.start, 1),
            Err(SpaceError::NotExecutable)
        ));
        assert_eq!(space.read(data.start, 4).expect("data read"), b"data");
    }

    #[test]
    fn fetch_rejects_an_instruction_that_crosses_into_a_data_page() {
        let mut space = space();
        let mut code_bytes = vec![0_u8; 0x1000];
        code_bytes[0xffe] = 0xe9;
        code_bytes[0xfff] = 0;
        space
            .map(
                BASE,
                0x1000,
                Protection::ReadExecute,
                RegionKind::Image,
                "code",
                Some(&code_bytes),
            )
            .expect("code");
        space
            .map(
                BASE + 0x1000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Image,
                "data",
                Some(&[0, 0, 0]),
            )
            .expect("data");
        assert_eq!(
            space.fetch(BASE + 0xffe, 2).expect("opcode bytes"),
            &[0xe9, 0]
        );
        assert!(matches!(
            space.fetch(BASE + 0xffe, 4),
            Err(SpaceError::NotExecutable)
        ));
    }

    #[test]
    fn diagnostics_report_free_fragmentation_without_hiding_regions() {
        let mut space = space();
        let first = space
            .allocate(
                0x3000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "first",
            )
            .expect("first");
        let second = space
            .allocate(
                0x1000,
                0x1000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "second",
            )
            .expect("second");
        space.unmap(first.start).expect("unmap");
        let diagnostics = space.diagnostics();
        assert_eq!(diagnostics.regions, 1);
        assert_eq!(diagnostics.memory.reserved_bytes, space.len() as usize);
        assert_eq!(diagnostics.free_bytes, space.len() - second.len);
        assert!(diagnostics.largest_free >= 0x3000);
        assert_eq!(diagnostics.free_runs, 2);
        assert!(diagnostics.fragmentation_basis_points > 0);
        assert_eq!(diagnostics.conflicts, 0);
    }

    #[test]
    fn refuses_overlapping_mappings() {
        let mut space = space();
        space
            .map(BASE, 0x2000, Protection::Read, RegionKind::Image, "a", None)
            .expect("map");
        assert!(matches!(
            space.map(
                BASE + 0x1000,
                0x2000,
                Protection::Read,
                RegionKind::Image,
                "b",
                None
            ),
            Err(SpaceError::Overlap)
        ));
    }

    #[test]
    fn lazy_allocation_commits_only_touched_host_pages() {
        let mut space = space();
        let host = space.host_page_size() as u64;
        let region = space
            .allocate_lazy(
                0x2_0000,
                0x1_0000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "lazy gpu",
            )
            .expect("lazy allocate");
        assert!(region.lazy);
        assert_eq!(region.start % 0x1_0000, 0, "keeps the requested alignment");
        assert_eq!(space.stats().committed_bytes, 0);

        assert_eq!(space.read(region.start, 16).expect("zero read"), [0_u8; 16]);
        assert_eq!(space.stats().committed_bytes, host as usize);

        space
            .write(region.start + host, b"gpu")
            .expect("second page");
        assert_eq!(
            space.read(region.start + host, 3).expect("read back"),
            b"gpu"
        );
        assert_eq!(space.stats().committed_bytes, (host * 2) as usize);

        // The untouched tail reads as zero and commits only its own host page.
        let tail = region.end() - 4;
        assert_eq!(space.read(tail, 4).expect("tail read"), [0_u8; 4]);
        assert_eq!(space.stats().committed_bytes, (host * 3) as usize);
        assert_eq!(space.regions()[0].len, 0x2_0000);
    }

    #[test]
    fn lazy_write_is_zeroed_initially_and_unmap_reclaims_pages() {
        let mut space = space();
        let host = space.host_page_size() as u64;
        let region = space
            .allocate_lazy(
                0x1_0000,
                0x1_0000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "lazy gpu",
            )
            .expect("lazy allocate");
        space.write(region.start, b"first").expect("write");
        space.write(region.start + 4, b"x").expect("overwrite");
        assert_eq!(space.read(region.start, 5).expect("read"), b"firsx");
        assert!(space.stats().committed_bytes as u64 >= host);

        let freed = space.unmap(region.start).expect("unmap");
        assert!(freed.lazy);
        assert_eq!(space.stats().committed_bytes, 0);
        assert_eq!(space.diagnostics().free_bytes, space.len());

        let reused = space
            .allocate(
                0x1_0000,
                0x1_0000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "reused",
            )
            .expect("reuse");
        assert_eq!(reused.start, BASE);
        assert_eq!(
            space.read(reused.start, 5).expect("zeroed reuse"),
            [0_u8; 5]
        );
    }

    #[test]
    fn protecting_a_lazy_window_never_commits_its_untouched_tail() {
        let mut space = space();
        let host = space.host_page_size() as u64;
        let region = space
            .allocate_lazy(
                0x2_0000,
                0x1_0000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "lazy gpu",
            )
            .expect("lazy allocate");
        space
            .write(region.start, b"ready")
            .expect("materialize one page");
        space
            .protect(region.start, region.len, Protection::ReadWrite)
            .expect("same protection is a no-op");
        assert_eq!(space.stats().committed_bytes, host as usize);
        space
            .protect(region.start, region.len, Protection::Read)
            .expect("lazy protection change");
        assert_eq!(space.stats().committed_bytes, host as usize);
        assert_eq!(space.stats().writable_bytes, 0);
        assert_eq!(space.read(region.start, 5).expect("read"), b"ready");
        assert!(matches!(
            space.write(region.start, b"no"),
            Err(SpaceError::NotWritable)
        ));
        // The untouched tail remains zero and commits only when first read.
        assert_eq!(space.read(region.end() - 4, 4).expect("tail"), [0_u8; 4]);
        assert_eq!(space.stats().committed_bytes, (host * 2) as usize);
    }

    #[test]
    fn unmapping_a_lazy_window_clears_its_pending_bits() {
        let mut space = space();
        assert!(space.lazy_pending.is_empty());
        let region = space
            .allocate_lazy(
                0x1_0000,
                0x1_0000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "lazy gpu",
            )
            .expect("lazy allocate");
        assert!(!space.lazy_pending.is_empty());
        assert!(space.lazy_pending.iter().any(|word| *word != 0));
        space.write(region.start, b"x").expect("write");
        space.unmap(region.start).expect("unmap");
        assert!(space.lazy_pending.is_empty());
        assert_eq!(space.lazy_pending.capacity(), 0);
        assert_eq!(space.lazy_start, u64::MAX);
        assert_eq!(space.lazy_end, 0);
    }

    #[test]
    fn lazy_allocation_requires_power_of_two_alignment() {
        let mut space = space();
        assert!(matches!(
            space.allocate_lazy(
                0x1000,
                0x3000,
                Protection::ReadWrite,
                RegionKind::Heap,
                "bad"
            ),
            Err(SpaceError::TooLarge)
        ));
    }
}
