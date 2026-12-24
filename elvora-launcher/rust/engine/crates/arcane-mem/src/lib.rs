//! Guest memory for the Elvora engine.
//!
//! The arena is one large, uncommitted reservation. Guest code sees offsets into it, while the
//! engine commits only the pages it has actually mapped. The arena tracks every committed range,
//! so safe `read` and `write` calls cannot fault on an uncommitted or read-only page.

#![cfg(unix)]

mod space;

pub use space::{
    GuestSpace, Region, RegionKind, SharedPage, SharedSpace, SpaceDiagnostics, SpaceError,
    GUEST_PAGE,
};

use arcane_abi::{align_up, GUEST_PAGE_SIZE};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::ptr::{self, NonNull};
use std::slice;

/// A reserved guest address range with explicit committed protections.
///
/// The reservation is `PROT_NONE`; call [`GuestArena::commit`] before reading or writing a
/// range. Committed ranges are tracked in page-sized intervals. The engine's translator may
/// later lower these checks to direct accesses for its fast path, but the safe API keeps them
/// here.
#[derive(Debug)]
pub struct GuestArena {
    base: NonNull<u8>,
    len: usize,
    committed: Vec<CommittedRange>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryStats {
    pub reserved_bytes: usize,
    pub committed_bytes: usize,
    pub writable_bytes: usize,
    /// Host pages, not guest pages. Apple silicon commonly uses 16 KiB host pages.
    pub committed_host_pages: usize,
}

/// The guest-visible protection of a committed range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    /// Readable only.
    Read,
    /// Readable and writable.
    ReadWrite,
    /// Readable and executable.
    ///
    /// macOS may refuse host execute permission for an anonymous mapping (hardened runtime
    /// without a JIT entitlement). [`GuestArena::commit_protected`] returns the OS error instead
    /// of pretending the page became executable.
    ReadExecute,
}

impl Protection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Read => "R",
            Self::ReadWrite => "RW",
            Self::ReadExecute => "RX",
        }
    }

    pub fn is_writable(self) -> bool {
        matches!(self, Self::ReadWrite)
    }

    fn native(self) -> libc::c_int {
        match self {
            Self::Read => libc::PROT_READ,
            Self::ReadWrite => libc::PROT_READ | libc::PROT_WRITE,
            Self::ReadExecute => libc::PROT_READ | libc::PROT_EXEC,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CommittedRange {
    start: usize,
    end: usize,
    protection: Protection,
}

impl GuestArena {
    /// Reserves at least `len` bytes, rounded up to the host page size.
    ///
    /// The reservation is not committed. `len` must be greater than zero.
    pub fn reserve(len: usize) -> io::Result<Self> {
        let page = host_page_size();
        let len = align_up(len, page)
            .filter(|len| *len > 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "arena length overflows"))?;
        // SAFETY: mmap with no fixed address and an anonymous private mapping either returns a
        // valid reservation or MAP_FAILED.
        let address = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(address.cast::<u8>())
            .ok_or_else(|| io::Error::other("mmap returned a null address"))?;
        Ok(Self {
            base,
            len,
            committed: Vec::new(),
        })
    }

    /// The host page size. Apple silicon uses 16 KiB; Intel Macs may use 4 KiB.
    pub fn page_size(&self) -> usize {
        host_page_size()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The host address of the reservation. Guest offsets are added to this value.
    pub fn base(&self) -> *mut u8 {
        self.base.as_ptr()
    }

    /// A snapshot of reserved and committed guest memory. This is diagnostic data, not a
    /// promise that the host has physically backed every committed page yet.
    pub fn stats(&self) -> MemoryStats {
        let committed_bytes = self
            .committed
            .iter()
            .map(|range| range.end - range.start)
            .sum();
        let writable_bytes = self
            .committed
            .iter()
            .filter(|range| range.protection.is_writable())
            .map(|range| range.end - range.start)
            .sum();
        MemoryStats {
            reserved_bytes: self.len,
            committed_bytes,
            writable_bytes,
            committed_host_pages: committed_bytes / host_page_size(),
        }
    }

    /// Makes `len` bytes at `offset` readable, and optionally writable.
    ///
    /// Both `offset` and `len` must be multiples of the host page size. The range must fit
    /// inside the reservation. A later read-only commit downgrades writable pages in the same
    /// range; a later writable commit restores them.
    pub fn commit(&mut self, offset: usize, len: usize, writable: bool) -> io::Result<()> {
        self.commit_protected(
            offset,
            len,
            if writable {
                Protection::ReadWrite
            } else {
                Protection::Read
            },
        )
    }

    /// Commits a range with an explicit protection, including executable code pages.
    ///
    /// The range must be a multiple of the host page size: a finer guest granule has to be
    /// coalesced by the caller. A failed `mprotect` (for example macOS refusing `PROT_EXEC` on an
    /// anonymous mapping) leaves the previous protection in place and returns the OS error; the
    /// committed-range bookkeeping is only updated after the kernel accepts the change.
    pub fn commit_protected(
        &mut self,
        offset: usize,
        len: usize,
        protection: Protection,
    ) -> io::Result<()> {
        self.check_range(offset, len)?;
        if len == 0
            || !offset.is_multiple_of(host_page_size())
            || !len.is_multiple_of(host_page_size())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "commit range must be non-empty and page-aligned",
            ));
        }
        // SAFETY: the range is inside the reservation and page-aligned, so it addresses only
        // pages this arena owns.
        let result = unsafe {
            libc::mprotect(
                self.base.as_ptr().add(offset).cast::<libc::c_void>(),
                len,
                protection.native(),
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        self.record(offset, offset + len, protection);
        Ok(())
    }

    /// Replaces a page-aligned range with a read-write `MAP_SHARED` mapping of `file`.
    ///
    /// Two mappings of the same file page share the same physical pages, so a write through one
    /// guest address is visible through the other. The range is inside this arena's reservation;
    /// the file must already be large enough for `file_offset + len`.
    pub fn map_shared_file(
        &mut self,
        offset: usize,
        len: usize,
        file: &File,
        file_offset: u64,
    ) -> io::Result<()> {
        self.check_range(offset, len)?;
        let page = host_page_size();
        if len == 0
            || !offset.is_multiple_of(page)
            || !len.is_multiple_of(page)
            || !file_offset.is_multiple_of(page as u64)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "shared map range must be non-empty and page-aligned",
            ));
        }
        let end = file_offset.checked_add(len as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "shared map offset overflows")
        })?;
        if file.metadata()?.len() < end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "shared backing file is shorter than the mapped range",
            ));
        }
        let file_offset = i64::try_from(file_offset).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "shared map offset is too large",
            )
        })?;
        // SAFETY: the target range is inside the reservation and page-aligned; MAP_FIXED
        // replaces only pages this arena owns, and the file stays alive for the mapping.
        let target = unsafe { self.base.as_ptr().add(offset) };
        let result = unsafe {
            libc::mmap(
                target.cast::<libc::c_void>(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                file.as_raw_fd(),
                file_offset as libc::off_t,
            )
        };
        if result == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        self.record(offset, offset + len, Protection::ReadWrite);
        Ok(())
    }

    /// Removes commitment for a page-aligned range: the pages become `PROT_NONE` again.
    ///
    /// The range is replaced with a fresh anonymous reservation, which also discards its old
    /// contents and releases the physical pages. The range must be non-empty, page-aligned and
    /// inside the reservation. A read or write that touches it afterwards fails with the same
    /// error as an uncommitted page.
    pub fn decommit(&mut self, offset: usize, len: usize) -> io::Result<()> {
        self.check_range(offset, len)?;
        if len == 0
            || !offset.is_multiple_of(host_page_size())
            || !len.is_multiple_of(host_page_size())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "decommit range must be non-empty and page-aligned",
            ));
        }
        // SAFETY: the range is inside the reservation and page-aligned. Replacing it with a
        // fresh anonymous PROT_NONE mapping both drops the old pages and zeroes them for any
        // later commit.
        let target = unsafe { self.base.as_ptr().add(offset) };
        let result = unsafe {
            libc::mmap(
                target.cast::<libc::c_void>(),
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if result == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let end = offset + len;
        // A committed range can span several pages because adjacent same-protection commits are
        // merged. Decommitting part of it must split the range, not discard the pages outside the
        // request: dropping the whole range would make a live neighbour look uncommitted.
        let mut kept = Vec::with_capacity(self.committed.len() + 2);
        for range in self.committed.drain(..) {
            if range.end <= offset || range.start >= end {
                kept.push(range);
                continue;
            }
            if range.start < offset {
                kept.push(CommittedRange {
                    start: range.start,
                    end: offset,
                    protection: range.protection,
                });
            }
            if range.end > end {
                kept.push(CommittedRange {
                    start: end,
                    end: range.end,
                    protection: range.protection,
                });
            }
        }
        self.committed = kept;
        Ok(())
    }

    /// Returns the host address of a committed, writable, page-aligned range. Callers must keep
    /// the mapping alive and must not unmap or decommit the range while a native GPU object uses
    /// this pointer.
    pub fn host_pointer(&self, offset: usize, len: usize) -> io::Result<*mut u8> {
        self.check_range(offset, len)?;
        let page = host_page_size();
        if len == 0 || !offset.is_multiple_of(page) || !len.is_multiple_of(page) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "host pointer range must be non-empty and page-aligned",
            ));
        }
        if !self.covers(offset, offset + len, true) {
            return Err(uncommitted());
        }
        // SAFETY: the range is inside the reservation and `covers` verified that every page in
        // it is committed writable.
        Ok(unsafe { self.base.as_ptr().add(offset) })
    }

    /// Reads a committed range. Fails instead of faulting when a page was never committed.
    pub fn read(&self, offset: usize, len: usize) -> io::Result<&[u8]> {
        self.check_range(offset, len)?;
        if !self.covers(offset, offset + len, false) {
            return Err(uncommitted());
        }
        // SAFETY: the range is inside the reservation and `covers` verified that every page in
        // it is committed readable.
        Ok(unsafe { slice::from_raw_parts(self.base.as_ptr().add(offset), len) })
    }

    /// Writes a committed, writable range. Fails instead of faulting for read-only pages.
    pub fn write(&mut self, offset: usize, len: usize) -> io::Result<&mut [u8]> {
        self.check_range(offset, len)?;
        if !self.covers(offset, offset + len, true) {
            return Err(uncommitted());
        }
        // SAFETY: the range is inside the reservation and `covers` verified that every page in
        // it is committed writable. The arena uniquely owns the mapping.
        Ok(unsafe { slice::from_raw_parts_mut(self.base.as_ptr().add(offset), len) })
    }

    /// Reports whether any committed range overlaps `offset..offset + len`.
    pub(crate) fn has_committed_in(&self, offset: usize, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        let Some(end) = offset.checked_add(len) else {
            return true;
        };
        let first = self.committed.partition_point(|range| range.end <= offset);
        self.committed
            .get(first)
            .is_some_and(|range| range.start < end)
    }

    /// The committed portions of `offset..offset + len`, as host-arena offsets.
    pub(crate) fn committed_ranges_in(&self, offset: usize, len: usize) -> Vec<(usize, usize)> {
        let mut ranges = Vec::new();
        let Some(end) = offset.checked_add(len) else {
            return ranges;
        };
        let end = end.min(self.len);
        let first = self.committed.partition_point(|range| range.end <= offset);
        for range in &self.committed[first..] {
            if range.start >= end {
                break;
            }
            let start = range.start.max(offset);
            let stop = range.end.min(end);
            if start < stop {
                ranges.push((start, stop));
            }
        }
        ranges
    }

    fn check_range(&self, offset: usize, len: usize) -> io::Result<()> {
        let end = offset
            .checked_add(len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "range overflows"))?;
        if end > self.len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "range is outside the guest arena",
            ));
        }
        Ok(())
    }

    fn covers(&self, start: usize, end: usize, writable: bool) -> bool {
        if start == end {
            return true;
        }
        // `committed` is sorted and non-overlapping. Find the first range that can reach
        // `start`; ranges before it end at or below `start` and cannot contribute. This keeps
        // the common lookup independent of how many image, heap, stack and TLS ranges exist.
        let first = self.committed.partition_point(|range| range.end <= start);
        let mut cursor = start;
        for range in &self.committed[first..] {
            if range.start > cursor {
                return false;
            }
            if writable && !range.protection.is_writable() {
                return false;
            }
            cursor = range.end;
            if cursor >= end {
                return true;
            }
        }
        false
    }

    fn record(&mut self, start: usize, end: usize, protection: Protection) {
        let mut next = Vec::with_capacity(self.committed.len() + 2);
        for range in self.committed.drain(..) {
            if range.end <= start || range.start >= end {
                next.push(range);
                continue;
            }
            if range.start < start {
                next.push(CommittedRange {
                    start: range.start,
                    end: start,
                    protection: range.protection,
                });
            }
            if range.end > end {
                next.push(CommittedRange {
                    start: end,
                    end: range.end,
                    protection: range.protection,
                });
            }
        }
        next.push(CommittedRange {
            start,
            end,
            protection,
        });
        next.sort_by_key(|range| range.start);

        let mut merged: Vec<CommittedRange> = Vec::with_capacity(next.len());
        for range in next {
            if let Some(last) = merged.last_mut() {
                if last.end == range.start && last.protection == range.protection {
                    last.end = range.end;
                    continue;
                }
            }
            merged.push(range);
        }
        self.committed = merged;
    }

    /// The protection of a single committed host page, for diagnostics and tests.
    pub fn protection_of(&self, offset: usize) -> Option<Protection> {
        self.committed
            .iter()
            .find(|range| offset >= range.start && offset < range.end)
            .map(|range| range.protection)
    }
}

/// A read-only host mapping of a file.
///
/// The loader uses this to parse a large PE image without copying the whole file into a host
/// heap buffer. File pages are faulted in on demand and remain reclaimable by the OS.
#[derive(Debug)]
pub struct MappedFile {
    base: NonNull<u8>,
    len: usize,
    file: File,
}

impl MappedFile {
    /// Maps `path` read-only for the lifetime of the returned value.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file is too large to map"))?;
        if len == 0 {
            return Ok(Self {
                base: NonNull::dangling(),
                len: 0,
                file,
            });
        }
        // SAFETY: the file descriptor stays open for the mmap call and the mapping is private
        // and read-only; it owns its own reference to the file after this call.
        let address = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(address.cast::<u8>())
            .ok_or_else(|| io::Error::other("mmap returned a null address"))?;
        Ok(Self { base, len, file })
    }

    /// Reads exact bytes from the file without touching the read-only mapping.
    ///
    /// The loader streams large PE sections through a small buffer so their clean file pages do
    /// not become resident alongside the guest copy.
    pub fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        FileExt::read_exact_at(&self.file, buf, offset)
    }

    /// The mapped bytes. The slice is valid until this value is dropped.
    pub fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // SAFETY: the mapping covers `len` readable bytes for the lifetime of `self`.
            unsafe { slice::from_raw_parts(self.base.as_ptr(), self.len) }
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

// SAFETY: the mapping is read-only and independently owned; a shared reference exposes only
// immutable bytes.
unsafe impl Send for MappedFile {}
unsafe impl Sync for MappedFile {}

impl Drop for MappedFile {
    fn drop(&mut self) {
        if self.len != 0 {
            // SAFETY: this is the exact mapping created in `open`.
            unsafe {
                libc::munmap(self.base.as_ptr().cast::<libc::c_void>(), self.len);
            }
        }
    }
}

// SAFETY: the arena uniquely owns its anonymous mapping. `mmap`, `mprotect` and `munmap` are
// thread-agnostic, every access through the safe API borrows the arena, and `SharedSpace`
// serialises concurrent access with a mutex. Moving the owner to another thread transfers a
// mapping, not a borrowed pointer.
unsafe impl Send for GuestArena {}

impl Drop for GuestArena {
    fn drop(&mut self) {
        // SAFETY: this is the exact reservation created in `reserve`.
        unsafe {
            libc::munmap(self.base.as_ptr().cast::<libc::c_void>(), self.len);
        }
    }
}

fn uncommitted() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "guest range is not committed with the requested protection",
    )
}

fn host_page_size() -> usize {
    // SAFETY: sysconf is safe to call; a failure returns -1.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size > 0 {
        size as usize
    } else {
        GUEST_PAGE_SIZE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserves_more_than_requested_when_needed() {
        let arena = GuestArena::reserve(1).expect("reserve");
        assert!(arena.len() >= arena.page_size());
        assert!(!arena.is_empty());
        assert!(!arena.base().is_null());
        assert_eq!(arena.base() as usize % arena.page_size(), 0);
    }

    #[test]
    fn commits_and_round_trips_bytes() {
        let mut arena = GuestArena::reserve(GUEST_PAGE_SIZE * 2).expect("reserve");
        arena.commit(0, GUEST_PAGE_SIZE, true).expect("commit");
        arena.write(0, 4).expect("write").copy_from_slice(b"test");
        assert_eq!(arena.read(0, 4).expect("read"), b"test");
    }

    #[test]
    fn refuses_uncommitted_and_read_only_access() {
        let mut arena = GuestArena::reserve(GUEST_PAGE_SIZE * 2).expect("reserve");
        assert!(arena.read(0, 1).is_err());
        assert!(arena.write(0, 1).is_err());

        arena
            .commit(0, GUEST_PAGE_SIZE, false)
            .expect("read-only commit");
        assert!(arena.read(0, 1).is_ok());
        assert!(arena.write(0, 1).is_err());

        arena
            .commit(0, GUEST_PAGE_SIZE, true)
            .expect("writable commit");
        arena.write(0, 1).expect("write").copy_from_slice(b"x");
    }

    #[test]
    fn finds_a_committed_range_near_the_end_of_a_long_list() {
        const PAGES: usize = 64;
        let mut arena = GuestArena::reserve(GUEST_PAGE_SIZE * PAGES).expect("reserve");
        for page in 0..PAGES {
            let protection = if page % 2 == 0 {
                Protection::Read
            } else {
                Protection::ReadWrite
            };
            arena
                .commit_protected(page * GUEST_PAGE_SIZE, GUEST_PAGE_SIZE, protection)
                .expect("commit page");
        }
        assert_eq!(arena.committed.len(), PAGES);

        let last = (PAGES - 1) * GUEST_PAGE_SIZE;
        assert!(arena.covers(last, last + 1, false));
        assert!(arena.covers(last, last + 1, true));
    }

    #[test]
    fn refuses_a_range_that_crosses_an_uncommitted_gap() {
        let mut arena = GuestArena::reserve(GUEST_PAGE_SIZE * 4).expect("reserve");
        arena.commit(0, GUEST_PAGE_SIZE, true).expect("first page");
        arena
            .commit(GUEST_PAGE_SIZE * 2, GUEST_PAGE_SIZE, true)
            .expect("third page");

        assert!(arena.covers(0, GUEST_PAGE_SIZE, false));
        assert!(!arena.covers(0, GUEST_PAGE_SIZE * 2, false));
        assert!(!arena.covers(GUEST_PAGE_SIZE, GUEST_PAGE_SIZE + 1, false));
        assert!(arena.covers(GUEST_PAGE_SIZE * 2, GUEST_PAGE_SIZE * 3, false));
        assert!(
            arena.covers(GUEST_PAGE_SIZE, GUEST_PAGE_SIZE, true),
            "a zero-length read at an unmapped address is still valid"
        );
    }

    #[test]
    fn rejects_a_read_only_range_when_writable_access_is_requested() {
        let mut arena = GuestArena::reserve(GUEST_PAGE_SIZE).expect("reserve");
        arena
            .commit(0, GUEST_PAGE_SIZE, false)
            .expect("read-only commit");

        assert!(arena.covers(0, GUEST_PAGE_SIZE, false));
        assert!(!arena.covers(0, GUEST_PAGE_SIZE, true));
        assert!(arena.write(0, 1).is_err());
    }

    #[test]
    fn checks_every_range_in_a_request_that_spans_several_commits() {
        let mut arena = GuestArena::reserve(GUEST_PAGE_SIZE * 2).expect("reserve");
        arena
            .commit(0, GUEST_PAGE_SIZE, false)
            .expect("read-only page");
        arena
            .commit(GUEST_PAGE_SIZE, GUEST_PAGE_SIZE, true)
            .expect("writable page");

        assert!(arena.read(0, GUEST_PAGE_SIZE * 2).is_ok());
        assert!(arena.write(0, GUEST_PAGE_SIZE * 2).is_err());
        assert!(arena.write(GUEST_PAGE_SIZE, GUEST_PAGE_SIZE).is_ok());
        assert_eq!(arena.committed.len(), 2);
    }

    #[test]
    fn rejects_unaligned_and_out_of_bounds_ranges() {
        let mut arena = GuestArena::reserve(GUEST_PAGE_SIZE).expect("reserve");
        assert!(arena.commit(1, GUEST_PAGE_SIZE, true).is_err());
        assert!(arena.commit(0, 0, true).is_err());
        assert!(arena.read(0, GUEST_PAGE_SIZE + 1).is_err());
        assert!(arena.write(usize::MAX, 1).is_err());
    }

    #[test]
    fn reports_reserved_committed_and_writable_memory() {
        let mut arena = GuestArena::reserve(GUEST_PAGE_SIZE * 4).expect("reserve");
        assert_eq!(
            arena.stats(),
            MemoryStats {
                reserved_bytes: arena.len(),
                committed_bytes: 0,
                writable_bytes: 0,
                committed_host_pages: 0,
            }
        );
        arena.commit(0, GUEST_PAGE_SIZE, false).expect("ro");
        arena
            .commit(GUEST_PAGE_SIZE, GUEST_PAGE_SIZE * 2, true)
            .expect("rw");
        let stats = arena.stats();
        assert_eq!(stats.committed_bytes, GUEST_PAGE_SIZE * 3);
        assert_eq!(stats.writable_bytes, GUEST_PAGE_SIZE * 2);
        assert_eq!(stats.committed_host_pages, 3);
        // A later read-only commit downgrades the overlapping writable range.
        arena.commit(0, GUEST_PAGE_SIZE * 3, false).expect("ro all");
        assert_eq!(arena.stats().writable_bytes, 0);
        assert_eq!(arena.stats().committed_bytes, GUEST_PAGE_SIZE * 3);
    }

    #[test]
    fn decommit_churn_releases_contents_and_never_exposes_stale_pages() {
        let page = GUEST_PAGE_SIZE;
        let mut arena = GuestArena::reserve(page * 4).expect("reserve");
        for round in 0..64_u8 {
            arena.commit(page, page, true).expect("commit");
            arena
                .write(page, 4)
                .expect("write")
                .copy_from_slice(&[round, 2, 3, 4]);
            arena.decommit(page, page).expect("decommit");
            assert!(arena.read(page, 4).is_err());
            arena.commit(page, page, true).expect("recommit");
            assert_eq!(arena.read(page, 4).expect("zero read"), [0, 0, 0, 0]);
        }
    }

    #[test]
    fn maps_file_contents_read_only_and_maps_empty_files() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!("arcane-mapped-file-{stamp}"));
        std::fs::create_dir_all(&folder).expect("temp folder");
        let path = folder.join("sample.bin");
        std::fs::write(&path, b"mapped bytes").expect("write sample");
        {
            let mapped = MappedFile::open(&path).expect("map sample");
            assert_eq!(mapped.len(), 12);
            assert!(!mapped.is_empty());
            assert_eq!(mapped.as_slice(), b"mapped bytes");
            let mut streamed = [0_u8; 5];
            mapped
                .read_exact_at(7, &mut streamed)
                .expect("stream bytes");
            assert_eq!(&streamed, b"bytes");
        }
        let empty_path = folder.join("empty.bin");
        std::fs::write(&empty_path, b"").expect("write empty");
        let empty = MappedFile::open(&empty_path).expect("map empty");
        assert!(empty.is_empty());
        assert_eq!(empty.as_slice(), b"");
        let _ = std::fs::remove_dir_all(&folder);
        assert!(MappedFile::open(&folder.join("missing.bin")).is_err());
    }
}
