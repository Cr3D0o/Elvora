//! Custom runtime layer: a real GPU page manager and a deterministic diagnostic probe.
//!
//! The manager owns 64 KiB GPU pages, a buddy allocator over 2 MiB regions, and a GPU
//! virtual-address page table that supports remapping and aliases. When a Metal backend is
//! attached on macOS, each allocated page owns a real shared `MTLBuffer`; otherwise its backing
//! is zeroed host memory. Mapping reads and writes go through that backing, so Metal sees the
//! bytes written through a page mapping. Residency is tracked against an [`ResidencyPolicy`]
//! soft limit. On Apple silicon shared Metal buffers and host memory are both unified memory,
//! so an eviction here is logical (the page stops being counted as resident and keeps its
//! backing); it is not VRAM spill and does not reduce physical RAM use.
//!
//! The manager is also the single owner of GDK physical-page sections and their 4 KiB frame
//! numbers used by `XMemAllocatePhysicalPages`/`XMemFreePhysicalPages`. [`crate::gdk`] maps the
//! guest-space backing for those sections and aliases the same shared pages into
//! `XMemMapPhysicalPages` reservations; scatter maps and 2 MiB clusters remain unsupported.

#[cfg(target_os = "macos")]
use arcane_platform::gpu::{MetalBackend, MetalBuffer, MetalResourceStorage};
use arcane_platform::residency::ResidencyPolicy;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
#[cfg(target_os = "macos")]
use std::sync::Arc;

/// One GPU page, matching the 64 KiB physical-page granularity used by the GDK boundary.
pub const GPU_PAGE_BYTES: usize = 0x1_0000;
/// One buddy region: 32 GPU pages (2 MiB).
pub const GPU_REGION_BYTES: usize = 0x20_0000;
/// GPU pages in one buddy region.
pub const PAGES_PER_REGION: usize = GPU_REGION_BYTES / GPU_PAGE_BYTES;
/// Default base of the manager's GPU virtual-address space (16 GiB).
pub const DEFAULT_GPU_VA_BASE: u64 = 0x1_0000_0000;
/// First 4 KiB frame number reported for page zero, matching the GDK page-number namespace.
pub const PHYSICAL_FRAME_BASE: u64 = 0x10_0000;
/// 4 KiB frames in one 64 KiB GPU page.
pub const FRAMES_PER_PAGE: u64 = 16;
/// Largest number of 64 KiB pages one `XMemAllocatePhysicalPages` request can ask for.
pub const GDK_MAX_PHYSICAL_PAGES: u64 = 1 << 20;
/// Exclusive upper bound of the GDK 4 KiB frame-number namespace (128 GiB). The title stores
/// `page_number >> 4` in 21 bits, so the page-number field reaches 2^25 4 KiB frames; a 2^21
/// frame cap would limit the allocator to 4 GiB and reject larger physical-page sections.
pub const GDK_HIGHEST_FRAME: u64 = 1 << 25;

const PAGE_BYTES: u64 = GPU_PAGE_BYTES as u64;
const PAGE_MASK: u64 = !(PAGE_BYTES - 1);
/// Orders 0..=5 cover 1, 2, 4, 8, 16 and 32 pages.
const BUDDY_ORDERS: usize = 6;

const _: () = assert!(PAGES_PER_REGION == 32);
const _: () = assert!(BUDDY_ORDERS == 6);

fn frame_numbers(first_frame: u64, pages: u64) -> Vec<u64> {
    (0..pages)
        .map(|index| first_frame + index * FRAMES_PER_PAGE)
        .collect()
}

/// Stable physical page identifier. Newtype keeps page numbers out of unrelated address math.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhysicalPageId(u32);

impl PhysicalPageId {
    /// Zero-based index of the physical page in this manager.
    pub const fn index(self) -> u32 {
        self.0
    }

    /// 4 KiB frame number in the GDK-style namespace (`0x10_0000 + index * 16`).
    pub const fn frame_number(self) -> u64 {
        PHYSICAL_FRAME_BASE + (self.0 as u64) * FRAMES_PER_PAGE
    }
}

/// Access permitted through a GPU virtual mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageProtection {
    ReadOnly,
    ReadWrite,
}

/// A page-manager operation failure. No error is converted to silent success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageError {
    InvalidPageCount,
    PageCountTooLarge,
    InvalidAlignment,
    InvalidVirtualAddress(u64),
    NotReserved,
    InvalidPhysicalPage(u32),
    PageNotAllocated(u32),
    PageMapped(u32),
    PagePinned(u32),
    ReadOnly(u64),
    NotMapped(u64),
    StillMapped(u64),
    BadFree,
    GdkUnmapFailed,
    StalePhysicalReservation,
    AddressOverflow,
    OutOfMemory,
    /// A Metal shared-buffer page allocation or CPU mapping failed.
    MetalBacking(String),
    InvalidProbePolicy,
    ProbeFailed(&'static str),
}

impl fmt::Display for PageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPageCount => {
                f.write_str("the page count is zero or is not a power of two")
            }
            Self::PageCountTooLarge => write!(
                f,
                "the page count is larger than the {PAGES_PER_REGION}-page buddy region"
            ),
            Self::InvalidAlignment => {
                f.write_str("the page alignment is not a non-zero power of two")
            }
            Self::InvalidVirtualAddress(address) => {
                write!(f, "GPU virtual address 0x{address:x} is not page-aligned")
            }
            Self::NotReserved => f.write_str("the GPU virtual range is not reserved"),
            Self::InvalidPhysicalPage(page) => write!(f, "physical page {page} does not exist"),
            Self::PageNotAllocated(page) => write!(f, "physical page {page} is not allocated"),
            Self::PageMapped(page) => write!(f, "physical page {page} is still mapped"),
            Self::PagePinned(page) => write!(f, "physical page {page} is pinned"),
            Self::ReadOnly(address) => {
                write!(f, "GPU virtual page 0x{address:x} is mapped read-only")
            }
            Self::NotMapped(address) => write!(f, "GPU virtual page 0x{address:x} is not mapped"),
            Self::StillMapped(address) => {
                write!(f, "GPU virtual range 0x{address:x} still has mappings")
            }
            Self::BadFree => {
                f.write_str("the physical pages are not one aligned contiguous allocation")
            }
            Self::GdkUnmapFailed => {
                f.write_str("the host refused to unmap a GDK physical-page section")
            }
            Self::StalePhysicalReservation => {
                f.write_str("the GDK physical-page reservation is no longer current")
            }
            Self::AddressOverflow => f.write_str("the GPU virtual address range overflows"),
            Self::OutOfMemory => f.write_str("the page manager cannot allocate more host memory"),
            Self::MetalBacking(message) => {
                write!(f, "Metal shared page backing failed: {message}")
            }
            Self::InvalidProbePolicy => {
                f.write_str("the probe needs a residency policy with a 3-page soft limit")
            }
            Self::ProbeFailed(what) => write!(f, "custom-runtime probe check failed: {what}"),
        }
    }
}

impl std::error::Error for PageError {}

/// Snapshot of page-manager capacity, mappings and residency counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuPageStats {
    pub page_bytes: u64,
    pub region_bytes: u64,
    /// Allocated physical pages.
    pub physical_pages: usize,
    /// Allocated pages currently counted as resident.
    pub resident_pages: usize,
    /// Allocated pages backed by real Metal shared buffers, including logically evicted pages
    /// because their shared buffer remains allocated until the page is freed.
    pub metal_backing_pages: usize,
    /// Allocated pages that have at least one virtual mapping.
    pub mapped_physical: usize,
    /// Virtual page mappings (a physical page mapped twice counts twice).
    pub mappings: usize,
    pub pinned_pages: usize,
    pub resident_bytes: u64,
    pub peak_resident_bytes: u64,
    pub budget_bytes: u64,
    pub headroom_bytes: u64,
    pub soft_limit_bytes: u64,
    pub evictions: u64,
    pub evicted_bytes: u64,
    /// Evicted pages brought back resident by an access.
    pub restores: u64,
    /// Accesses that encountered at least one evicted page.
    pub faults: u64,
    pub overflow_events: u64,
    pub peak_overflow_bytes: u64,
    /// Buddy regions grown so far.
    pub regions: usize,
    /// Free buddy blocks across all regions.
    pub free_blocks: usize,
}

enum PageBacking {
    Host(Box<[u8]>),
    #[cfg(target_os = "macos")]
    Metal(MetalBuffer),
}

impl PageBacking {
    fn zeroed_host() -> Result<Self, PageError> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(GPU_PAGE_BYTES)
            .map_err(|_| PageError::OutOfMemory)?;
        bytes.resize(GPU_PAGE_BYTES, 0);
        Ok(Self::Host(bytes.into_boxed_slice()))
    }

    #[cfg(target_os = "macos")]
    fn metal_contents(buffer: &MetalBuffer) -> Result<*mut u8, PageError> {
        buffer
            .contents()
            .map(|contents| contents.cast::<u8>())
            .ok_or_else(|| {
                PageError::MetalBacking(
                    "the shared Metal page buffer has no CPU-visible contents".to_owned(),
                )
            })
    }

    #[cfg(target_os = "macos")]
    fn zeroed_metal(metal: &MetalBackend) -> Result<Self, PageError> {
        let buffer = metal
            .allocate_buffer(GPU_PAGE_BYTES as u64, MetalResourceStorage::Shared)
            .map_err(|error| PageError::MetalBacking(error.to_string()))?;
        if !buffer.is_shared() || buffer.len() < GPU_PAGE_BYTES as u64 {
            return Err(PageError::MetalBacking(
                "Metal did not return a shared page-sized buffer".to_owned(),
            ));
        }
        let contents = Self::metal_contents(&buffer)?;
        // The shared Metal buffer owns at least GPU_PAGE_BYTES of valid CPU-writable storage.
        unsafe {
            std::ptr::write_bytes(contents, 0, GPU_PAGE_BYTES);
        }
        Ok(Self::Metal(buffer))
    }

    fn copy_out(&self, offset: usize, out: &mut [u8]) -> Result<(), PageError> {
        debug_assert!(offset + out.len() <= GPU_PAGE_BYTES);
        match self {
            Self::Host(bytes) => out.copy_from_slice(&bytes[offset..offset + out.len()]),
            #[cfg(target_os = "macos")]
            Self::Metal(buffer) => {
                let contents = Self::metal_contents(buffer)?;
                // The shared buffer owns at least GPU_PAGE_BYTES of valid CPU-readable storage.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        contents.add(offset),
                        out.as_mut_ptr(),
                        out.len(),
                    );
                }
            }
        }
        Ok(())
    }

    fn copy_in(&mut self, offset: usize, bytes: &[u8]) -> Result<(), PageError> {
        debug_assert!(offset + bytes.len() <= GPU_PAGE_BYTES);
        match self {
            Self::Host(backing) => backing[offset..offset + bytes.len()].copy_from_slice(bytes),
            #[cfg(target_os = "macos")]
            Self::Metal(buffer) => {
                let contents = Self::metal_contents(buffer)?;
                // The shared buffer owns at least GPU_PAGE_BYTES of valid CPU-writable storage.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        contents.add(offset),
                        bytes.len(),
                    );
                }
            }
        }
        Ok(())
    }

    fn is_metal(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            matches!(self, Self::Metal(_))
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
}

impl fmt::Debug for PageBacking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(bytes) => f.debug_tuple("Host").field(&bytes.len()).finish(),
            #[cfg(target_os = "macos")]
            Self::Metal(buffer) => f.debug_tuple("Metal").field(&buffer.len()).finish(),
        }
    }
}

#[cfg(target_os = "macos")]
struct MetalPageDevice(Arc<MetalBackend>);

#[cfg(target_os = "macos")]
impl fmt::Debug for MetalPageDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalPageDevice")
            .field("device", &self.0.info().name)
            .finish()
    }
}

#[derive(Debug)]
struct PhysicalPage {
    backing: Option<PageBacking>,
    resident: bool,
    pinned: bool,
    map_count: u32,
    last_use: u64,
}

#[derive(Debug)]
struct Region {
    base_page: u32,
    /// Zero for a free page; otherwise allocation order + 1 for every page in the block.
    block_order: [u8; PAGES_PER_REGION],
    free: [Vec<u8>; BUDDY_ORDERS],
}

impl Region {
    fn new(base_page: u32) -> Self {
        let mut free: [Vec<u8>; BUDDY_ORDERS] = std::array::from_fn(|_| Vec::new());
        free[BUDDY_ORDERS - 1].push(0);
        Self {
            base_page,
            block_order: [0; PAGES_PER_REGION],
            free,
        }
    }

    /// Takes one aligned block of `2^order` pages, splitting a larger block when needed.
    fn take(&mut self, order: usize) -> Option<usize> {
        for found_order in order..BUDDY_ORDERS {
            if self.free[found_order].is_empty() {
                continue;
            }
            let offset = usize::from(self.free[found_order].remove(0));
            let mut current = found_order;
            let lower = offset;
            while current > order {
                current -= 1;
                let upper = lower + (1 << current);
                self.free[current].push(upper as u8);
            }
            return Some(lower);
        }
        None
    }

    /// Returns a block and merges it upward with free buddy blocks.
    fn release(&mut self, mut offset: usize, mut order: usize) {
        loop {
            if order == BUDDY_ORDERS - 1 {
                self.free[order].push(offset as u8);
                return;
            }
            let buddy = offset ^ (1 << order);
            let block = 1usize << order;
            let buddy_free = (buddy..buddy + block).all(|index| self.block_order[index] == 0);
            let buddy_position = if buddy_free {
                self.free[order]
                    .iter()
                    .position(|entry| usize::from(*entry) == buddy)
            } else {
                None
            };
            if let Some(position) = buddy_position {
                self.free[order].remove(position);
                offset = offset.min(buddy);
                order += 1;
                continue;
            }
            self.free[order].push(offset as u8);
            return;
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Reservation {
    va: u64,
    pages: usize,
}

impl Reservation {
    fn end(self) -> u64 {
        self.va + (self.pages as u64) * PAGE_BYTES
    }
}

#[derive(Clone, Copy, Debug)]
struct Mapping {
    pfn: u32,
    protection: PageProtection,
}

/// A validated GDK physical-page request whose frame numbers have not been committed yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GdkPhysicalReservation {
    first_frame: u64,
    pages: u64,
}

impl GdkPhysicalReservation {
    /// First 4 KiB frame number the section will receive.
    pub const fn first_frame(self) -> u64 {
        self.first_frame
    }

    /// Number of 64 KiB pages in the section.
    pub const fn pages(self) -> u64 {
        self.pages
    }

    /// The 4 KiB frame numbers, one per 64 KiB page.
    pub fn frames(self) -> Vec<u64> {
        frame_numbers(self.first_frame, self.pages)
    }
}

/// One GDK physical-page section owned by the manager. The guest sees writeable backing through
/// `base`; the manager keeps the 4 KiB frame numbers and which pages are still live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GdkPhysicalSection {
    first_frame: u64,
    pages: u64,
    base: u64,
    /// One entry per 64 KiB page. A page number is live only while this is true.
    live: Vec<bool>,
}

impl GdkPhysicalSection {
    /// First 4 KiB frame number of the section.
    pub const fn first_frame(&self) -> u64 {
        self.first_frame
    }

    /// Number of 64 KiB pages in the section.
    pub const fn page_count(&self) -> u64 {
        self.pages
    }

    /// Guest base of the section's lazy backing.
    pub const fn base(&self) -> u64 {
        self.base
    }

    /// Number of pages not yet freed.
    pub fn live_pages(&self) -> usize {
        self.live.iter().filter(|live| **live).count()
    }

    /// All 4 KiB frame numbers assigned to this section, including freed pages.
    pub fn frames(&self) -> Vec<u64> {
        frame_numbers(self.first_frame, self.pages)
    }

    fn contains(&self, frame: u64) -> bool {
        frame >= self.first_frame
            && frame
                < self
                    .first_frame
                    .saturating_add(self.pages.saturating_mul(FRAMES_PER_PAGE))
            && (frame - self.first_frame).is_multiple_of(FRAMES_PER_PAGE)
            && self
                .live
                .get(((frame - self.first_frame) / FRAMES_PER_PAGE) as usize)
                == Some(&true)
    }
}

/// GPU page manager: 64 KiB physical pages, buddy regions, GDK physical-page sections, frame
/// numbers and a sparse GPU VA page table.
#[derive(Debug)]
pub struct GpuPageManager {
    policy: ResidencyPolicy,
    va_base: u64,
    #[cfg(target_os = "macos")]
    metal: Option<MetalPageDevice>,
    pages: Vec<PhysicalPage>,
    regions: Vec<Region>,
    reservations: Vec<Reservation>,
    mappings: BTreeMap<u64, Mapping>,
    gdk_physical_pages: Vec<GdkPhysicalSection>,
    next_gdk_physical_frame: u64,
    next_tick: u64,
    resident_bytes: u64,
    peak_resident_bytes: u64,
    evictions: u64,
    evicted_bytes: u64,
    restores: u64,
    faults: u64,
    overflow_events: u64,
    peak_overflow_bytes: u64,
}

impl GpuPageManager {
    /// Creates an empty manager. `va_base` is rounded down to a GPU page boundary.
    pub fn new(policy: ResidencyPolicy, va_base: u64) -> Self {
        Self {
            policy,
            va_base: va_base & PAGE_MASK,
            #[cfg(target_os = "macos")]
            metal: None,
            pages: Vec::new(),
            regions: Vec::new(),
            reservations: Vec::new(),
            mappings: BTreeMap::new(),
            gdk_physical_pages: Vec::new(),
            next_gdk_physical_frame: PHYSICAL_FRAME_BASE,
            next_tick: 0,
            resident_bytes: 0,
            peak_resident_bytes: 0,
            evictions: 0,
            evicted_bytes: 0,
            restores: 0,
            faults: 0,
            overflow_events: 0,
            peak_overflow_bytes: 0,
        }
    }

    pub fn policy(&self) -> ResidencyPolicy {
        self.policy
    }

    pub fn va_base(&self) -> u64 {
        self.va_base
    }

    /// Creates an empty manager whose allocated pages use real Metal shared buffers.
    #[cfg(target_os = "macos")]
    pub fn new_with_metal(policy: ResidencyPolicy, va_base: u64, metal: Arc<MetalBackend>) -> Self {
        let mut manager = Self::new(policy, va_base);
        manager.metal = Some(MetalPageDevice(metal));
        manager
    }

    /// Attaches `metal` for this manager's pages. Existing host-backed pages are converted to
    /// shared Metal buffers with their bytes copied across; if a conversion allocation fails,
    /// that page keeps its host backing and future pages still use Metal.
    #[cfg(target_os = "macos")]
    pub fn set_metal_backend(&mut self, metal: Arc<MetalBackend>) {
        for index in 0..self.pages.len() {
            let converted =
                if let Some(PageBacking::Host(host)) = self.pages[index].backing.as_ref() {
                    let mut converted = match PageBacking::zeroed_metal(&metal) {
                        Ok(backing) => backing,
                        Err(_) => continue,
                    };
                    if converted.copy_in(0, host).is_err() {
                        continue;
                    }
                    Some(converted)
                } else {
                    None
                };
            if let Some(converted) = converted {
                self.pages[index].backing = Some(converted);
            }
        }
        self.metal = Some(MetalPageDevice(metal));
    }

    fn allocate_page_backing(&self) -> Result<PageBacking, PageError> {
        #[cfg(target_os = "macos")]
        if let Some(metal) = &self.metal {
            return PageBacking::zeroed_metal(&metal.0);
        }
        PageBacking::zeroed_host()
    }

    /// Allocates one contiguous, aligned power-of-two physical run of at most one region.
    ///
    /// Every page gets zeroed backing (a real Metal shared buffer when a Metal backend is
    /// attached, otherwise host memory) and is initially resident (subject to the soft budget).
    /// The soft cap never refuses this allocation; unresolvable overage is counted.
    pub fn allocate_physical(&mut self, pages: usize) -> Result<Vec<PhysicalPageId>, PageError> {
        if pages == 0 || !pages.is_power_of_two() {
            return Err(PageError::InvalidPageCount);
        }
        if pages > PAGES_PER_REGION {
            return Err(PageError::PageCountTooLarge);
        }
        let mut backings = Vec::new();
        backings
            .try_reserve_exact(pages)
            .map_err(|_| PageError::OutOfMemory)?;
        for _ in 0..pages {
            backings.push(self.allocate_page_backing()?);
        }
        let order = pages.trailing_zeros() as usize;
        let (region_index, offset) = self.take_free_block(order)?;
        let base_page = self.regions[region_index].base_page as usize;
        let first = base_page + offset;
        for slot in self.regions[region_index]
            .block_order
            .iter_mut()
            .skip(offset)
            .take(pages)
        {
            *slot = (order + 1) as u8;
        }
        let mut ids = Vec::with_capacity(pages);
        for (backing, index) in backings.into_iter().zip(first..first + pages) {
            let page = &mut self.pages[index];
            page.backing = Some(backing);
            page.resident = true;
            page.pinned = false;
            page.map_count = 0;
            self.next_tick = self.next_tick.wrapping_add(1);
            page.last_use = self.next_tick;
            ids.push(PhysicalPageId(index as u32));
        }
        let admitted = PAGE_BYTES.saturating_mul(pages as u64);
        self.resident_bytes = self.resident_bytes.saturating_add(admitted);
        self.peak_resident_bytes = self.peak_resident_bytes.max(self.resident_bytes);
        let protected: Vec<u32> = ids.iter().map(|page| page.index()).collect();
        self.enforce_budget_excluding(&protected);
        Ok(ids)
    }

    /// Frees one whole aligned power-of-two run returned by [`Self::allocate_physical`].
    ///
    /// A run cannot be freed while any of its pages is mapped or pinned. Freed backing is
    /// dropped, pages become non-resident, and buddy blocks coalesce upward.
    pub fn free_physical(&mut self, pages: &[PhysicalPageId]) -> Result<(), PageError> {
        let count = pages.len();
        if count == 0 || !count.is_power_of_two() {
            return Err(PageError::InvalidPageCount);
        }
        if count > PAGES_PER_REGION {
            return Err(PageError::PageCountTooLarge);
        }
        let mut ids: Vec<u32> = pages.iter().map(|page| page.index()).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1])
            || ids.windows(2).any(|pair| pair[1] != pair[0] + 1)
        {
            return Err(PageError::BadFree);
        }
        let first_page = ids[0] as usize;
        let region_index = self
            .regions
            .iter()
            .position(|region| {
                let base = region.base_page as usize;
                first_page >= base && first_page < base + PAGES_PER_REGION
            })
            .ok_or(PageError::BadFree)?;
        let base_page = self.regions[region_index].base_page as usize;
        let offset = first_page - base_page;
        if offset + count > PAGES_PER_REGION || !offset.is_multiple_of(count) {
            return Err(PageError::BadFree);
        }
        let order = count.trailing_zeros() as usize;
        let expected_order = (order + 1) as u8;
        for (position, id) in ids.iter().enumerate() {
            let index = *id as usize;
            let entry = &self.pages[index];
            if entry.backing.is_none() {
                return Err(PageError::PageNotAllocated(*id));
            }
            if self.regions[region_index].block_order[offset + position] != expected_order {
                return Err(PageError::BadFree);
            }
            if entry.map_count != 0 {
                return Err(PageError::PageMapped(*id));
            }
            if entry.pinned {
                return Err(PageError::PagePinned(*id));
            }
        }
        let mut released_resident = 0_u64;
        for (position, id) in ids.iter().enumerate() {
            let index = *id as usize;
            self.regions[region_index].block_order[offset + position] = 0;
            let entry = &mut self.pages[index];
            if entry.resident {
                released_resident = released_resident.saturating_add(PAGE_BYTES);
            }
            entry.backing = None;
            entry.resident = false;
            entry.pinned = false;
            entry.map_count = 0;
            entry.last_use = 0;
        }
        self.resident_bytes = self.resident_bytes.saturating_sub(released_resident);
        self.regions[region_index].release(offset, order);
        Ok(())
    }

    /// Pins a physical page so eviction and free refuse it.
    pub fn pin_page(&mut self, page: PhysicalPageId) -> Result<(), PageError> {
        self.page_mut(page)?.pinned = true;
        Ok(())
    }

    /// Removes a pin. The soft budget is not re-run until the next admission or fault.
    pub fn unpin_page(&mut self, page: PhysicalPageId) -> Result<(), PageError> {
        self.page_mut(page)?.pinned = false;
        Ok(())
    }

    pub fn is_resident(&self, page: PhysicalPageId) -> Result<bool, PageError> {
        Ok(self.page(page)?.resident)
    }

    /// The real shared Metal buffer that backs `page`, or `None` for a host-backed page.
    #[cfg(target_os = "macos")]
    pub fn metal_buffer(&self, page: PhysicalPageId) -> Result<Option<&MetalBuffer>, PageError> {
        let entry = self.page(page)?;
        Ok(match entry.backing.as_ref() {
            Some(PageBacking::Metal(buffer)) => Some(buffer),
            _ => None,
        })
    }

    pub fn is_pinned(&self, page: PhysicalPageId) -> Result<bool, PageError> {
        Ok(self.page(page)?.pinned)
    }

    pub fn map_count(&self, page: PhysicalPageId) -> Result<u32, PageError> {
        Ok(self.page(page)?.map_count)
    }

    /// Current capacity, mapping and residency counters.
    pub fn stats(&self) -> GpuPageStats {
        let mut physical_pages = 0_usize;
        let mut resident_pages = 0_usize;
        let mut metal_backing_pages = 0_usize;
        let mut mapped_physical = 0_usize;
        let mut pinned_pages = 0_usize;
        for page in &self.pages {
            let Some(backing) = page.backing.as_ref() else {
                continue;
            };
            physical_pages += 1;
            if page.resident {
                resident_pages += 1;
            }
            if backing.is_metal() {
                metal_backing_pages += 1;
            }
            if page.map_count > 0 {
                mapped_physical += 1;
            }
            if page.pinned {
                pinned_pages += 1;
            }
        }
        let free_blocks = self
            .regions
            .iter()
            .map(|region| region.free.iter().map(Vec::len).sum::<usize>())
            .sum();
        GpuPageStats {
            page_bytes: PAGE_BYTES,
            region_bytes: GPU_REGION_BYTES as u64,
            physical_pages,
            resident_pages,
            metal_backing_pages,
            mapped_physical,
            mappings: self.mappings.len(),
            pinned_pages,
            resident_bytes: self.resident_bytes,
            peak_resident_bytes: self.peak_resident_bytes,
            budget_bytes: self.policy.budget_bytes(),
            headroom_bytes: self.policy.headroom_bytes(),
            soft_limit_bytes: self.policy.soft_limit_bytes(),
            evictions: self.evictions,
            evicted_bytes: self.evicted_bytes,
            restores: self.restores,
            faults: self.faults,
            overflow_events: self.overflow_events,
            peak_overflow_bytes: self.peak_overflow_bytes,
            regions: self.regions.len(),
            free_blocks,
        }
    }

    /// Next 4 KiB frame number the GDK physical-page allocator will hand out.
    pub fn next_gdk_physical_frame(&self) -> u64 {
        self.next_gdk_physical_frame
    }

    /// Number of GDK physical-page sections the manager currently owns.
    pub fn gdk_physical_section_count(&self) -> usize {
        self.gdk_physical_pages.len()
    }

    /// Number of still-live GDK physical pages across all owned sections.
    pub fn gdk_live_physical_pages(&self) -> usize {
        self.gdk_physical_pages
            .iter()
            .map(GdkPhysicalSection::live_pages)
            .sum()
    }

    /// Whether `frame` is a live 64 KiB page in one of the GDK physical-page sections.
    pub fn gdk_physical_frame_is_live(&self, frame: u64) -> bool {
        self.gdk_physical_pages
            .iter()
            .any(|section| section.contains(frame))
    }

    /// First frame numbers of the GDK physical-page sections that still own live pages.
    pub fn gdk_physical_first_frames(&self) -> Vec<u64> {
        self.gdk_physical_pages
            .iter()
            .map(|section| section.first_frame)
            .collect()
    }

    /// First frame a new GDK section may use without overlapping buddy pages. Buddy pages use
    /// frame numbers derived from their page index, so all page-index slots the manager has grown
    /// remain reserved for buddy use even after those pages are freed.
    fn gdk_frame_start(&self) -> u64 {
        let buddy_pages = u64::try_from(self.pages.len()).unwrap_or(u64::MAX);
        let buddy_ceiling =
            PHYSICAL_FRAME_BASE.saturating_add(buddy_pages.saturating_mul(FRAMES_PER_PAGE));
        self.next_gdk_physical_frame.max(buddy_ceiling)
    }

    /// Validates a GDK physical-page request and plans its frame numbers without advancing
    /// allocator state. The caller maps guest backing and writes the frames, then commits the
    /// reservation; a failed setup leaves frame and section state unchanged.
    pub fn plan_gdk_physical_pages(&self, pages: u64) -> Result<GdkPhysicalReservation, PageError> {
        if pages == 0 {
            return Err(PageError::InvalidPageCount);
        }
        if pages > GDK_MAX_PHYSICAL_PAGES {
            return Err(PageError::OutOfMemory);
        }
        pages
            .checked_mul(PAGE_BYTES)
            .ok_or(PageError::OutOfMemory)?;
        let frames = pages
            .checked_mul(FRAMES_PER_PAGE)
            .ok_or(PageError::OutOfMemory)?;
        let first_frame = self.gdk_frame_start();
        let next = first_frame
            .checked_add(frames)
            .ok_or(PageError::OutOfMemory)?;
        if next > GDK_HIGHEST_FRAME {
            return Err(PageError::OutOfMemory);
        }
        Ok(GdkPhysicalReservation { first_frame, pages })
    }

    /// Commits a previously planned GDK section at guest `base`. The reservation must still
    /// match the next frame number, so stale plans cannot move the frame counter backwards.
    pub fn commit_gdk_physical_pages(
        &mut self,
        reservation: GdkPhysicalReservation,
        base: u64,
    ) -> Result<(), PageError> {
        if reservation.pages == 0 {
            return Err(PageError::InvalidPageCount);
        }
        if reservation.pages > GDK_MAX_PHYSICAL_PAGES {
            return Err(PageError::OutOfMemory);
        }
        let first_frame = self.gdk_frame_start();
        if reservation.first_frame != first_frame {
            return Err(PageError::StalePhysicalReservation);
        }
        let frames = reservation
            .pages
            .checked_mul(FRAMES_PER_PAGE)
            .ok_or(PageError::OutOfMemory)?;
        let next = first_frame
            .checked_add(frames)
            .ok_or(PageError::OutOfMemory)?;
        if next > GDK_HIGHEST_FRAME {
            return Err(PageError::OutOfMemory);
        }
        let count = usize::try_from(reservation.pages).map_err(|_| PageError::OutOfMemory)?;
        let mut live = Vec::new();
        live.try_reserve_exact(count)
            .map_err(|_| PageError::OutOfMemory)?;
        live.resize(count, true);
        self.gdk_physical_pages
            .try_reserve(1)
            .map_err(|_| PageError::OutOfMemory)?;
        self.gdk_physical_pages.push(GdkPhysicalSection {
            first_frame: reservation.first_frame,
            pages: reservation.pages,
            base,
            live,
        });
        self.next_gdk_physical_frame = next;
        Ok(())
    }

    /// Plans and commits one GDK physical-page section at `base`, returning its 4 KiB frames.
    pub fn allocate_gdk_physical_pages(
        &mut self,
        pages: u64,
        base: u64,
    ) -> Result<Vec<u64>, PageError> {
        let reservation = self.plan_gdk_physical_pages(pages)?;
        let frames = reservation.frames();
        self.commit_gdk_physical_pages(reservation, base)?;
        Ok(frames)
    }

    /// Frees the named GDK 4 KiB frame numbers. Unknown, unaligned or already-freed numbers are
    /// ignored. Returns sections whose last live page was freed, in removal order. Prefer
    /// [`Self::free_gdk_physical_pages_with_unmap`] when guest backing must be unmapped so a
    /// failed unmap restores the sections atomically.
    pub fn free_gdk_physical_pages(&mut self, frames: &[u64]) -> Vec<GdkPhysicalSection> {
        let mut completed = Vec::new();
        for &frame in frames {
            let Some(index) = self
                .gdk_physical_pages
                .iter()
                .position(|section| section.contains(frame))
            else {
                continue;
            };
            let section = &mut self.gdk_physical_pages[index];
            let page_index = ((frame - section.first_frame) / FRAMES_PER_PAGE) as usize;
            if let Some(live) = section.live.get_mut(page_index) {
                *live = false;
            }
            if section.live.iter().all(|live| !live) && !completed.contains(&index) {
                completed.push(index);
            }
        }
        completed.sort_unstable_by(|left, right| right.cmp(left));
        let mut released = Vec::with_capacity(completed.len());
        for index in completed {
            released.push(self.gdk_physical_pages.remove(index));
        }
        released
    }

    /// Frees GDK frames and calls `unmap(section_base)` for every section whose last live page
    /// was freed. If an unmap fails, the failed section and the unprocessed sections are restored
    /// with their retired frame numbers, and `GdkUnmapFailed` is returned.
    pub fn free_gdk_physical_pages_with_unmap<F>(
        &mut self,
        frames: &[u64],
        mut unmap: F,
    ) -> Result<(), PageError>
    where
        F: FnMut(u64) -> bool,
    {
        let released = self.free_gdk_physical_pages(frames);
        for (position, section) in released.iter().enumerate() {
            if !unmap(section.base) {
                self.restore_gdk_physical_section(section.clone());
                for rest in released.iter().skip(position + 1) {
                    self.restore_gdk_physical_section(rest.clone());
                }
                return Err(PageError::GdkUnmapFailed);
            }
        }
        Ok(())
    }

    fn restore_gdk_physical_section(&mut self, section: GdkPhysicalSection) {
        self.gdk_physical_pages.push(section);
    }

    fn page(&self, page: PhysicalPageId) -> Result<&PhysicalPage, PageError> {
        let index = page.index() as usize;
        let Some(entry) = self.pages.get(index) else {
            return Err(PageError::InvalidPhysicalPage(page.index()));
        };
        if entry.backing.is_none() {
            return Err(PageError::PageNotAllocated(page.index()));
        }
        Ok(entry)
    }

    fn page_mut(&mut self, page: PhysicalPageId) -> Result<&mut PhysicalPage, PageError> {
        let index = page.index() as usize;
        let Some(entry) = self.pages.get_mut(index) else {
            return Err(PageError::InvalidPhysicalPage(page.index()));
        };
        if entry.backing.is_none() {
            return Err(PageError::PageNotAllocated(page.index()));
        }
        Ok(entry)
    }

    fn grow_region(&mut self) -> Result<(), PageError> {
        // GDK frames occupy page-index slots that buddy `PhysicalPageId::frame_number` must not
        // reuse. Skip those slots with unallocated placeholder pages so both frame sequences stay
        // disjoint regardless of which allocator runs first.
        let current_pages = u64::try_from(self.pages.len()).map_err(|_| PageError::OutOfMemory)?;
        let gdk_pages = self
            .next_gdk_physical_frame
            .saturating_sub(PHYSICAL_FRAME_BASE)
            .div_ceil(FRAMES_PER_PAGE);
        let first_page = current_pages.max(gdk_pages);
        let base_page = u32::try_from(first_page).map_err(|_| PageError::OutOfMemory)?;
        let end_page = base_page
            .checked_add(PAGES_PER_REGION as u32)
            .ok_or(PageError::OutOfMemory)?;
        if end_page < base_page {
            return Err(PageError::OutOfMemory);
        }
        let dummy_count =
            usize::try_from(first_page - current_pages).map_err(|_| PageError::OutOfMemory)?;
        let total = dummy_count
            .checked_add(PAGES_PER_REGION)
            .ok_or(PageError::OutOfMemory)?;
        self.pages
            .try_reserve(total)
            .map_err(|_| PageError::OutOfMemory)?;
        self.regions
            .try_reserve(1)
            .map_err(|_| PageError::OutOfMemory)?;
        for _ in 0..total {
            self.pages.push(PhysicalPage {
                backing: None,
                resident: false,
                pinned: false,
                map_count: 0,
                last_use: 0,
            });
        }
        self.regions.push(Region::new(base_page));
        Ok(())
    }

    fn take_free_block(&mut self, order: usize) -> Result<(usize, usize), PageError> {
        for region_index in 0..self.regions.len() {
            if let Some(offset) = self.regions[region_index].take(order) {
                return Ok((region_index, offset));
            }
        }
        self.grow_region()?;
        let region_index = self.regions.len() - 1;
        let offset = self.regions[region_index]
            .take(order)
            .ok_or(PageError::OutOfMemory)?;
        Ok((region_index, offset))
    }

    /// Evicts least-recently-used unpinned pages, except pages in `protected`, until resident
    /// bytes fit the soft limit. If nothing else can be evicted the overage is soft and counted.
    fn enforce_budget_excluding(&mut self, protected: &[u32]) {
        if self.policy.budget_bytes() == 0 {
            return;
        }
        let limit = self.policy.soft_limit_bytes();
        let protected: BTreeSet<u32> = protected.iter().copied().collect();
        while self.resident_bytes > limit {
            let candidate = self
                .pages
                .iter()
                .enumerate()
                .filter(|(index, page)| {
                    page.backing.is_some()
                        && page.resident
                        && !page.pinned
                        && !protected.contains(&u32::try_from(*index).unwrap_or(u32::MAX))
                })
                .min_by_key(|(index, page)| (page.last_use, *index))
                .map(|(index, _)| index);
            let Some(index) = candidate else {
                break;
            };
            self.pages[index].resident = false;
            self.resident_bytes = self.resident_bytes.saturating_sub(PAGE_BYTES);
            self.evictions = self.evictions.saturating_add(1);
            self.evicted_bytes = self.evicted_bytes.saturating_add(PAGE_BYTES);
        }
        if self.resident_bytes > limit {
            self.overflow_events = self.overflow_events.saturating_add(1);
            self.peak_overflow_bytes = self.peak_overflow_bytes.max(self.resident_bytes - limit);
        }
    }
}

impl GpuPageManager {
    /// Reserves a contiguous first-fit GPU virtual range of `pages` pages, aligned to
    /// `align_pages` pages. Returns the page-aligned virtual address.
    pub fn reserve_va(&mut self, pages: usize, align_pages: usize) -> Result<u64, PageError> {
        if pages == 0 {
            return Err(PageError::InvalidPageCount);
        }
        if align_pages == 0 || !align_pages.is_power_of_two() {
            return Err(PageError::InvalidAlignment);
        }
        let bytes = (pages as u64)
            .checked_mul(PAGE_BYTES)
            .ok_or(PageError::AddressOverflow)?;
        let align_bytes = (align_pages as u64)
            .checked_mul(PAGE_BYTES)
            .ok_or(PageError::AddressOverflow)?;
        let mut start = align_up(self.va_base, align_bytes)?;
        for reservation in &self.reservations {
            let reservation_end = reservation.end();
            if start
                .checked_add(bytes)
                .is_some_and(|end| end <= reservation.va)
            {
                break;
            }
            if start < reservation_end {
                start = align_up(reservation_end, align_bytes)?;
            }
        }
        let end = start.checked_add(bytes).ok_or(PageError::AddressOverflow)?;
        if end < start {
            return Err(PageError::AddressOverflow);
        }
        self.reservations.push(Reservation { va: start, pages });
        self.reservations.sort_by_key(|reservation| reservation.va);
        Ok(start)
    }

    /// Maps `physical_pages` into a reserved virtual range. Existing mappings in the range are
    /// replaced (their page map counts drop), and the same physical page may be aliased by
    /// several virtual ranges.
    pub fn map_va(
        &mut self,
        va: u64,
        physical_pages: &[PhysicalPageId],
        protection: PageProtection,
    ) -> Result<(), PageError> {
        self.check_page_aligned(va)?;
        if physical_pages.is_empty() {
            return Err(PageError::InvalidPageCount);
        }
        let bytes = physical_pages
            .len()
            .checked_mul(GPU_PAGE_BYTES)
            .ok_or(PageError::AddressOverflow)?;
        self.check_reserved(va, bytes)?;
        for page in physical_pages {
            let index = page.index() as usize;
            let Some(entry) = self.pages.get(index) else {
                return Err(PageError::InvalidPhysicalPage(page.index()));
            };
            if entry.backing.is_none() {
                return Err(PageError::PageNotAllocated(page.index()));
            }
        }
        for (position, new_page) in physical_pages.iter().enumerate() {
            let page_va = va + (position as u64) * PAGE_BYTES;
            if let Some(old) = self.mappings.get(&page_va).copied() {
                let old_index = old.pfn as usize;
                if let Some(entry) = self.pages.get_mut(old_index) {
                    entry.map_count = entry.map_count.saturating_sub(1);
                }
            }
            let new_index = new_page.index() as usize;
            if let Some(entry) = self.pages.get_mut(new_index) {
                entry.map_count = entry.map_count.saturating_add(1);
            }
            self.mappings.insert(
                page_va,
                Mapping {
                    pfn: new_page.index(),
                    protection,
                },
            );
        }
        Ok(())
    }

    /// Removes mappings for exactly `pages` pages. Every page in the range must be mapped.
    pub fn unmap_va(&mut self, va: u64, pages: usize) -> Result<(), PageError> {
        self.check_page_aligned(va)?;
        if pages == 0 {
            return Err(PageError::InvalidPageCount);
        }
        let bytes = pages
            .checked_mul(GPU_PAGE_BYTES)
            .ok_or(PageError::AddressOverflow)?;
        self.check_reserved(va, bytes)?;
        for position in 0..pages {
            let page_va = va + (position as u64) * PAGE_BYTES;
            if !self.mappings.contains_key(&page_va) {
                return Err(PageError::NotMapped(page_va));
            }
        }
        for position in 0..pages {
            let page_va = va + (position as u64) * PAGE_BYTES;
            if let Some(mapping) = self.mappings.remove(&page_va) {
                if let Some(entry) = self.pages.get_mut(mapping.pfn as usize) {
                    entry.map_count = entry.map_count.saturating_sub(1);
                }
            }
        }
        Ok(())
    }

    /// Releases an unmapped reservation that starts at `va`.
    pub fn release_va(&mut self, va: u64) -> Result<(), PageError> {
        let Some(index) = self
            .reservations
            .iter()
            .position(|reservation| reservation.va == va)
        else {
            return Err(PageError::NotReserved);
        };
        let reservation = self.reservations[index];
        let end = reservation.end();
        if self.mappings.range(reservation.va..end).next().is_some() {
            return Err(PageError::StillMapped(va));
        }
        self.reservations.remove(index);
        Ok(())
    }

    /// Reads bytes through mapped GPU virtual addresses into `out` (length decides the range).
    /// The range may cross pages and may start at any byte offset. Evicted pages are faulted
    /// resident first and their backing bytes are intact.
    pub fn read_va(&mut self, va: u64, out: &mut [u8]) -> Result<(), PageError> {
        if out.is_empty() {
            return Ok(());
        }
        let page_vas = self.validate_va_range(va, out.len(), false)?;
        let touched = self.touched_pfns(&page_vas)?;
        self.fault_in(&touched)?;
        self.read_va_resident(va, out)
    }

    /// Writes bytes through mapped read-write GPU virtual addresses. Validation completes before
    /// any page is faulted, touched or modified.
    pub fn write_va(&mut self, va: u64, bytes: &[u8]) -> Result<(), PageError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let page_vas = self.validate_va_range(va, bytes.len(), true)?;
        let touched = self.touched_pfns(&page_vas)?;
        self.fault_in(&touched)?;
        self.write_va_resident(va, bytes)
    }

    /// Copies `len` bytes between two mapped GPU virtual ranges. Both ranges are validated
    /// before any page is faulted; temporary storage makes overlapping ranges safe.
    pub fn copy_va(&mut self, source_va: u64, dest_va: u64, len: usize) -> Result<(), PageError> {
        if len == 0 {
            return Ok(());
        }
        let source_pages = self.validate_va_range(source_va, len, false)?;
        let dest_pages = self.validate_va_range(dest_va, len, true)?;
        let mut touched = self.touched_pfns(&source_pages)?;
        for pfn in self.touched_pfns(&dest_pages)? {
            if !touched.contains(&pfn) {
                touched.push(pfn);
            }
        }
        self.fault_in(&touched)?;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(len)
            .map_err(|_| PageError::OutOfMemory)?;
        buffer.resize(len, 0);
        self.read_va_resident(source_va, &mut buffer)?;
        self.write_va_resident(dest_va, &buffer)
    }

    fn check_page_aligned(&self, va: u64) -> Result<(), PageError> {
        if va < self.va_base || !(va - self.va_base).is_multiple_of(PAGE_BYTES) {
            return Err(PageError::InvalidVirtualAddress(va));
        }
        Ok(())
    }

    fn check_reserved(&self, va: u64, len: usize) -> Result<u64, PageError> {
        let bytes = u64::try_from(len).map_err(|_| PageError::AddressOverflow)?;
        let end = va.checked_add(bytes).ok_or(PageError::AddressOverflow)?;
        let contained = self
            .reservations
            .iter()
            .any(|reservation| va >= reservation.va && end <= reservation.end());
        if !contained {
            return Err(PageError::NotReserved);
        }
        Ok(end)
    }

    /// Returns the virtual pages touched by `[va, va + len)`, enforcing reservation,
    /// mapping and (for writes) protection before any state changes.
    fn validate_va_range(
        &self,
        va: u64,
        len: usize,
        require_write: bool,
    ) -> Result<Vec<u64>, PageError> {
        let end = self.check_reserved(va, len)?;
        let mut page_vas = Vec::new();
        let mut page_va = va & PAGE_MASK;
        while page_va < end {
            let mapping = self
                .mappings
                .get(&page_va)
                .ok_or(PageError::NotMapped(page_va))?;
            if require_write && mapping.protection != PageProtection::ReadWrite {
                return Err(PageError::ReadOnly(page_va));
            }
            page_vas.push(page_va);
            page_va = page_va
                .checked_add(PAGE_BYTES)
                .ok_or(PageError::AddressOverflow)?;
        }
        Ok(page_vas)
    }

    fn touched_pfns(&self, page_vas: &[u64]) -> Result<Vec<u32>, PageError> {
        let mut touched = Vec::new();
        for page_va in page_vas {
            let mapping = self
                .mappings
                .get(page_va)
                .ok_or(PageError::NotMapped(*page_va))?;
            if !touched.contains(&mapping.pfn) {
                touched.push(mapping.pfn);
            }
        }
        Ok(touched)
    }

    /// Faults evicted pages resident, updates LRU order for touched pages, then trims other
    /// unpinned resident pages under the soft budget. Touched pages stay resident for the access.
    fn fault_in(&mut self, touched_pfns: &[u32]) -> Result<(), PageError> {
        let mut any_missing = false;
        for pfn in touched_pfns {
            let index = *pfn as usize;
            let Some(page) = self.pages.get(index) else {
                return Err(PageError::InvalidPhysicalPage(*pfn));
            };
            if page.backing.is_none() {
                return Err(PageError::PageNotAllocated(*pfn));
            }
            if !page.resident {
                any_missing = true;
            }
        }
        if any_missing {
            self.faults = self.faults.saturating_add(1);
        }
        for pfn in touched_pfns {
            let index = *pfn as usize;
            if !self.pages[index].resident {
                self.pages[index].resident = true;
                self.resident_bytes = self.resident_bytes.saturating_add(PAGE_BYTES);
                self.peak_resident_bytes = self.peak_resident_bytes.max(self.resident_bytes);
                self.restores = self.restores.saturating_add(1);
            }
            self.next_tick = self.next_tick.wrapping_add(1);
            self.pages[index].last_use = self.next_tick;
        }
        self.enforce_budget_excluding(touched_pfns);
        Ok(())
    }

    fn read_va_resident(&self, va: u64, out: &mut [u8]) -> Result<(), PageError> {
        let mut address = va;
        let mut copied = 0_usize;
        while copied < out.len() {
            let page_va = address & PAGE_MASK;
            let offset = (address - page_va) as usize;
            let chunk = (GPU_PAGE_BYTES - offset).min(out.len() - copied);
            let mapping = self
                .mappings
                .get(&page_va)
                .ok_or(PageError::NotMapped(page_va))?;
            let index = mapping.pfn as usize;
            let backing = self.pages[index]
                .backing
                .as_ref()
                .ok_or(PageError::PageNotAllocated(mapping.pfn))?;
            backing.copy_out(offset, &mut out[copied..copied + chunk])?;
            copied += chunk;
            address = address
                .checked_add(chunk as u64)
                .ok_or(PageError::AddressOverflow)?;
        }
        Ok(())
    }

    fn write_va_resident(&mut self, va: u64, bytes: &[u8]) -> Result<(), PageError> {
        let mut address = va;
        let mut copied = 0_usize;
        while copied < bytes.len() {
            let page_va = address & PAGE_MASK;
            let offset = (address - page_va) as usize;
            let chunk = (GPU_PAGE_BYTES - offset).min(bytes.len() - copied);
            let mapping = self
                .mappings
                .get(&page_va)
                .ok_or(PageError::NotMapped(page_va))?;
            let index = mapping.pfn as usize;
            let backing = self.pages[index]
                .backing
                .as_mut()
                .ok_or(PageError::PageNotAllocated(mapping.pfn))?;
            backing.copy_in(offset, &bytes[copied..copied + chunk])?;
            copied += chunk;
            address = address
                .checked_add(chunk as u64)
                .ok_or(PageError::AddressOverflow)?;
        }
        Ok(())
    }
}

fn align_up(value: u64, align: u64) -> Result<u64, PageError> {
    value
        .checked_add(align - 1)
        .map(|sum| sum & !(align - 1))
        .ok_or(PageError::AddressOverflow)
}

/// Runs the deterministic GPU page-manager scenario with `policy` and `va_base`.
///
/// Each call builds fresh managers, so a run cannot leak residency or mapping state into
/// another run. The scenario needs a policy whose soft limit is exactly three pages, used to
/// force one logical eviction, one LRU eviction that skips a pinned page, one restore with
/// intact data and one soft overflow when every resident page is pinned. It returns a compact
/// report.
pub fn page_manager_probe(policy: ResidencyPolicy, va_base: u64) -> Result<String, PageError> {
    if policy.soft_limit_bytes() != 3 * PAGE_BYTES {
        return Err(PageError::InvalidProbePolicy);
    }

    // Phase 1: buddy split/coalesce on a fresh manager with budgeting disabled so residency
    // trimming does not obscure allocator layout.
    let mut allocator = GpuPageManager::new(ResidencyPolicy::disabled(), va_base);
    let high = allocator.allocate_physical(16)?;
    let middle = allocator.allocate_physical(8)?;
    allocator.free_physical(&middle)?;
    allocator.free_physical(&high)?;
    let full = allocator.allocate_physical(PAGES_PER_REGION)?;
    let allocator_stats = allocator.stats();
    if allocator_stats.regions != 1 || full.len() != PAGES_PER_REGION {
        return Err(PageError::ProbeFailed(
            "freed buddy blocks did not coalesce into one full region",
        ));
    }

    // Phase 2: mappings, aliases, protection, remap, budget eviction and overflow.
    let mut manager = GpuPageManager::new(policy, va_base);
    let run = manager.allocate_physical(2)?;
    let va_a = manager.reserve_va(2, 2)?;
    let va_b = manager.reserve_va(2, 2)?;
    manager.map_va(va_a, &run, PageProtection::ReadWrite)?;
    manager.map_va(va_b, &run, PageProtection::ReadWrite)?;

    let va_ro = manager.reserve_va(1, 1)?;
    manager.map_va(va_ro, &[run[0]], PageProtection::ReadOnly)?;
    if !matches!(
        manager.write_va(va_ro, &[0xA5]),
        Err(PageError::ReadOnly(address)) if address == va_ro
    ) {
        return Err(PageError::ProbeFailed(
            "a read-only mapping did not refuse a write",
        ));
    }
    let mut zero = [0_u8; 1];
    manager.read_va(va_ro, &mut zero)?;
    if zero != [0] {
        return Err(PageError::ProbeFailed("a new physical page was not zeroed"));
    }
    manager.unmap_va(va_ro, 1)?;
    manager.release_va(va_ro)?;

    let va_remap = manager.reserve_va(1, 1)?;
    manager.map_va(va_remap, &[run[0]], PageProtection::ReadWrite)?;
    manager.map_va(va_remap, &[run[1]], PageProtection::ReadWrite)?;
    if manager.map_count(run[0])? != 2 || manager.map_count(run[1])? != 3 {
        return Err(PageError::ProbeFailed(
            "remapping did not update both page map counts",
        ));
    }
    manager.unmap_va(va_remap, 1)?;
    manager.release_va(va_remap)?;

    let pattern: Vec<u8> = (0..GPU_PAGE_BYTES * 2)
        .map(|index| ((index * 7 + 3) % 251) as u8)
        .collect();
    manager.write_va(va_a, &pattern)?;
    let mut mirrored = vec![0_u8; pattern.len()];
    manager.read_va(va_b, &mut mirrored)?;
    if mirrored != pattern {
        return Err(PageError::ProbeFailed(
            "a virtual alias did not observe the written bytes",
        ));
    }

    let pinned = manager.allocate_physical(1)?;
    manager.pin_page(pinned[0])?;
    let extra = manager.allocate_physical(1)?;
    if manager.stats().evictions != 1
        || manager.is_resident(run[0])?
        || !manager.is_resident(run[1])?
        || !manager.is_resident(pinned[0])?
    {
        return Err(PageError::ProbeFailed(
            "soft-budget admission did not evict the LRU unpinned page",
        ));
    }
    let _ = extra;

    let mut restored = [0_u8; 1];
    manager.read_va(va_b, &mut restored)?;
    let stats = manager.stats();
    if restored[0] != pattern[0]
        || stats.restores != 1
        || stats.faults != 1
        || stats.evictions != 2
        || !manager.is_resident(run[0])?
        || manager.is_resident(run[1])?
    {
        return Err(PageError::ProbeFailed(
            "the evicted alias page did not restore intact bytes under LRU pressure",
        ));
    }

    manager.pin_page(run[0])?;
    manager.pin_page(extra[0])?;
    let overflow = manager.allocate_physical(1)?;
    let _ = overflow;
    if !matches!(manager.free_physical(&run), Err(PageError::PageMapped(_))) {
        return Err(PageError::ProbeFailed(
            "freeing a mapped physical page was not refused",
        ));
    }
    let stats = manager.stats();
    if stats.overflow_events != 1 || stats.peak_overflow_bytes != PAGE_BYTES {
        return Err(PageError::ProbeFailed(
            "pinned overage did not record the soft overflow",
        ));
    }

    Ok(format!(
        "runtime=custom-gpu-pager v1 page_bytes={GPU_PAGE_BYTES} region_bytes={GPU_REGION_BYTES} buddy=split+coalesce aliases={} mapped={} mapped_physical={} resident={} resident_bytes={} peak_resident_bytes={} pinned={} budget={} soft_limit={} evictions={} evicted_bytes={} restores={} faults={} overflow_events={} overflow_peak_bytes={} regions={} free_blocks={} protection=refused remap=ok free_mapped=refused scope=logical-unified-memory",
        manager.map_count(run[0])?,
        stats.mappings,
        stats.mapped_physical,
        stats.resident_pages,
        stats.resident_bytes,
        stats.peak_resident_bytes,
        stats.pinned_pages,
        stats.budget_bytes,
        stats.soft_limit_bytes,
        stats.evictions,
        stats.evicted_bytes,
        stats.restores,
        stats.faults,
        stats.overflow_events,
        stats.peak_overflow_bytes,
        stats.regions,
        stats.free_blocks,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VA_BASE: u64 = 0x10_0000_0000;

    fn small_policy() -> ResidencyPolicy {
        ResidencyPolicy::new(4 * PAGE_BYTES, PAGE_BYTES, 2 * PAGE_BYTES)
    }

    #[test]
    fn buddy_allocator_splits_and_coalesces_within_a_region() {
        let mut manager = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        let high = manager.allocate_physical(16).expect("16-page block");
        let middle = manager.allocate_physical(8).expect("8-page block");
        assert_eq!(high[0].frame_number(), PHYSICAL_FRAME_BASE);
        assert_eq!(
            high[1].frame_number(),
            PHYSICAL_FRAME_BASE + FRAMES_PER_PAGE
        );
        assert_eq!(
            middle[0].frame_number(),
            high[0].frame_number() + 16 * FRAMES_PER_PAGE
        );
        assert_eq!(manager.stats().regions, 1);
        manager.free_physical(&middle).expect("free middle");
        manager.free_physical(&high).expect("free high");
        assert_eq!(manager.stats().free_blocks, 1, "both blocks coalesced");
        let full = manager
            .allocate_physical(PAGES_PER_REGION)
            .expect("full region from coalesced block");
        assert_eq!(full.len(), PAGES_PER_REGION);
        assert_eq!(manager.stats().regions, 1, "no new region was grown");
        assert_eq!(manager.stats().physical_pages, PAGES_PER_REGION);
    }

    #[test]
    fn buddy_allocator_grows_regions_and_rejects_bad_counts_or_partial_frees() {
        let mut manager = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        assert_eq!(
            manager.allocate_physical(0),
            Err(PageError::InvalidPageCount)
        );
        assert_eq!(
            manager.allocate_physical(3),
            Err(PageError::InvalidPageCount)
        );
        assert_eq!(
            manager.allocate_physical(PAGES_PER_REGION * 2),
            Err(PageError::PageCountTooLarge)
        );
        let full = manager
            .allocate_physical(PAGES_PER_REGION)
            .expect("first region");
        let next = manager.allocate_physical(1).expect("second region");
        assert_eq!(manager.stats().regions, 2);
        assert_eq!(next[0].index(), PAGES_PER_REGION as u32);
        assert_eq!(manager.free_physical(&full[..2]), Err(PageError::BadFree));
        assert_eq!(manager.free_physical(&next), Ok(()));
        assert_eq!(
            manager.free_physical(&next),
            Err(PageError::PageNotAllocated(next[0].index()))
        );
        assert_eq!(manager.free_physical(&full), Ok(()));
        assert_eq!(manager.stats().physical_pages, 0);
    }

    #[test]
    fn gdk_physical_sections_use_manager_frames_and_keep_partial_sections() {
        let mut manager = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        assert_eq!(manager.next_gdk_physical_frame(), PHYSICAL_FRAME_BASE);
        assert_eq!(manager.gdk_physical_section_count(), 0);
        let reservation = manager.plan_gdk_physical_pages(3).expect("three-page plan");
        assert_eq!(reservation.first_frame(), PHYSICAL_FRAME_BASE);
        assert_eq!(reservation.pages(), 3);
        assert_eq!(reservation.frames(), vec![0x10_0000, 0x10_0010, 0x10_0020]);
        assert_eq!(
            manager.next_gdk_physical_frame(),
            PHYSICAL_FRAME_BASE,
            "planning must not advance frame state"
        );
        assert_eq!(manager.gdk_physical_section_count(), 0);

        manager
            .commit_gdk_physical_pages(reservation, 0x3000)
            .expect("commit three-page section");
        assert_eq!(manager.gdk_physical_section_count(), 1);
        assert_eq!(manager.gdk_live_physical_pages(), 3);
        assert_eq!(
            manager.next_gdk_physical_frame(),
            PHYSICAL_FRAME_BASE + 3 * FRAMES_PER_PAGE
        );

        let next = manager
            .allocate_gdk_physical_pages(1, 0x9000)
            .expect("one-page section");
        assert_eq!(next, vec![PHYSICAL_FRAME_BASE + 3 * FRAMES_PER_PAGE]);
        assert_eq!(manager.gdk_physical_section_count(), 2);
        assert_eq!(manager.gdk_live_physical_pages(), 4);

        // Unknown, unaligned, duplicate and already-freed numbers are ignored.
        assert!(manager
            .free_gdk_physical_pages(&[0, 0x10_0000, 0x10_0000, 0x10_0008, 0xdead])
            .is_empty());
        assert_eq!(manager.gdk_live_physical_pages(), 3);
        assert!(manager.free_gdk_physical_pages(&[0x10_0020]).is_empty());
        let released = manager.free_gdk_physical_pages(&[0x10_0010]);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].first_frame(), PHYSICAL_FRAME_BASE);
        assert_eq!(released[0].base(), 0x3000);
        assert_eq!(released[0].page_count(), 3);
        assert_eq!(released[0].live_pages(), 0);
        assert_eq!(manager.gdk_physical_section_count(), 1);
        assert_eq!(manager.gdk_live_physical_pages(), 1);

        // A failed guest unmap restores the failed section and the unprocessed sections without
        // reusing their frames.
        let extra = manager
            .allocate_gdk_physical_pages(1, 0xa000)
            .expect("second one-page section");
        assert_eq!(extra, vec![PHYSICAL_FRAME_BASE + 4 * FRAMES_PER_PAGE]);
        let mut unmapped = Vec::new();
        assert_eq!(
            manager.free_gdk_physical_pages_with_unmap(&[next[0], extra[0]], |base| {
                unmapped.push(base);
                false
            }),
            Err(PageError::GdkUnmapFailed)
        );
        assert_eq!(unmapped, vec![0xa000]);
        assert_eq!(manager.gdk_physical_section_count(), 2);
        assert_eq!(manager.gdk_live_physical_pages(), 0);
        assert_eq!(
            manager.next_gdk_physical_frame(),
            PHYSICAL_FRAME_BASE + 5 * FRAMES_PER_PAGE
        );
        assert!(manager.free_gdk_physical_pages(&next).is_empty());
        assert!(manager.free_gdk_physical_pages(&extra).is_empty());
    }

    #[test]
    fn gdk_physical_sections_enforce_limits_and_reject_stale_reservations() {
        let mut manager = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        assert_eq!(
            manager.allocate_gdk_physical_pages(0, 0x1000),
            Err(PageError::InvalidPageCount)
        );
        assert_eq!(
            manager.allocate_gdk_physical_pages(GDK_MAX_PHYSICAL_PAGES + 1, 0x1000),
            Err(PageError::OutOfMemory)
        );
        assert_eq!(manager.next_gdk_physical_frame(), PHYSICAL_FRAME_BASE);
        assert_eq!(manager.gdk_physical_section_count(), 0);

        let max = manager
            .plan_gdk_physical_pages(GDK_MAX_PHYSICAL_PAGES)
            .expect("maximum physical-page plan");
        assert_eq!(max.first_frame(), PHYSICAL_FRAME_BASE);
        assert_eq!(max.pages(), GDK_MAX_PHYSICAL_PAGES);
        manager
            .commit_gdk_physical_pages(max, 0x1000)
            .expect("commit maximum section");
        assert_eq!(
            manager.next_gdk_physical_frame(),
            PHYSICAL_FRAME_BASE + GDK_MAX_PHYSICAL_PAGES * FRAMES_PER_PAGE
        );
        assert!(manager.next_gdk_physical_frame() <= GDK_HIGHEST_FRAME);
        assert_eq!(
            manager.plan_gdk_physical_pages(GDK_MAX_PHYSICAL_PAGES),
            Err(PageError::OutOfMemory)
        );
        assert!(manager.plan_gdk_physical_pages(1).is_ok());

        let mut stale = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        let reservation = stale.plan_gdk_physical_pages(1).expect("plan");
        stale
            .commit_gdk_physical_pages(reservation, 0x1000)
            .expect("commit");
        assert_eq!(
            stale.commit_gdk_physical_pages(reservation, 0x2000),
            Err(PageError::StalePhysicalReservation)
        );
        assert_eq!(stale.gdk_physical_section_count(), 1);
        assert_eq!(
            stale.next_gdk_physical_frame(),
            PHYSICAL_FRAME_BASE + FRAMES_PER_PAGE
        );
    }

    #[test]
    fn buddy_and_gdk_frame_numbers_stay_disjoint_in_both_allocation_orders() {
        // Buddy first: its page-index frames occupy the low range; GDK starts after them.
        let mut buddy_first = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        let buddy = buddy_first.allocate_physical(1).expect("buddy page");
        let gdk = buddy_first
            .allocate_gdk_physical_pages(2, 0x1000)
            .expect("gdk after buddy");
        let buddy_ceiling = PHYSICAL_FRAME_BASE + PAGES_PER_REGION as u64 * FRAMES_PER_PAGE;
        assert_eq!(buddy[0].frame_number(), PHYSICAL_FRAME_BASE);
        assert_eq!(gdk, vec![buddy_ceiling, buddy_ceiling + FRAMES_PER_PAGE]);

        // GDK first: buddy skips page-index slots whose frames GDK already owns.
        let mut gdk_first = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        let gdk = gdk_first
            .allocate_gdk_physical_pages(2, 0x1000)
            .expect("gdk before buddy");
        assert_eq!(
            gdk,
            vec![PHYSICAL_FRAME_BASE, PHYSICAL_FRAME_BASE + FRAMES_PER_PAGE]
        );
        let buddy = gdk_first.allocate_physical(1).expect("buddy after gdk");
        assert_eq!(
            buddy[0].frame_number(),
            PHYSICAL_FRAME_BASE + 2 * FRAMES_PER_PAGE
        );
        assert!(!gdk.contains(&buddy[0].frame_number()));
        assert_eq!(buddy[0].index(), 2, "buddy skipped the two GDK page slots");
        let after = gdk_first
            .allocate_gdk_physical_pages(1, 0x2000)
            .expect("gdk after mixed use");
        assert!(after[0] > buddy[0].frame_number());
        assert_eq!(
            after[0],
            PHYSICAL_FRAME_BASE + (2 + PAGES_PER_REGION as u64) * FRAMES_PER_PAGE
        );
    }

    #[test]
    fn va_aliases_cross_page_ranges_and_remapping_are_coherent() {
        let mut manager = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        let pages = manager.allocate_physical(2).expect("two pages");
        let va_a = manager.reserve_va(2, 2).expect("va a");
        let va_b = manager.reserve_va(2, 2).expect("va b");
        assert!(va_a >= VA_BASE);
        assert!(va_b >= va_a + 2 * PAGE_BYTES);
        manager
            .map_va(va_a, &pages, PageProtection::ReadWrite)
            .expect("map a");
        manager
            .map_va(va_b, &pages, PageProtection::ReadWrite)
            .expect("map b");
        assert_eq!(manager.stats().mappings, 4);
        assert_eq!(manager.stats().mapped_physical, 2);
        assert_eq!(manager.map_count(pages[0]).expect("count"), 2);

        let pattern: Vec<u8> = (0..GPU_PAGE_BYTES * 2)
            .map(|index| (index % 251) as u8)
            .collect();
        manager.write_va(va_a, &pattern).expect("write a");
        let mut readback = vec![0_u8; pattern.len()];
        manager.read_va(va_b, &mut readback).expect("read b");
        assert_eq!(readback, pattern, "alias sees the same backing");

        // Partial write crossing the 64 KiB page boundary through one alias is visible through
        // the other alias at the same offset.
        let boundary = va_a + PAGE_BYTES - 4;
        let bytes = [1_u8, 2, 3, 4, 5, 6, 7, 8];
        manager
            .write_va(boundary, &bytes)
            .expect("cross-page write");
        let mut boundary_read = [0_u8; 8];
        manager
            .read_va(va_b + PAGE_BYTES - 4, &mut boundary_read)
            .expect("cross-page read");
        assert_eq!(boundary_read, bytes);

        let copied_va = manager.reserve_va(1, 1).expect("copy destination");
        let dest_page = manager.allocate_physical(1).expect("copy page");
        manager
            .map_va(copied_va, &dest_page, PageProtection::ReadWrite)
            .expect("map copy");
        manager
            .copy_va(va_b, copied_va, 16)
            .expect("copy through va");
        let mut copied = [0_u8; 16];
        manager.read_va(copied_va, &mut copied).expect("read copy");
        assert_eq!(copied, pattern[..16]);

        let va_ro = manager.reserve_va(1, 1).expect("read-only va");
        manager
            .map_va(va_ro, &[pages[0]], PageProtection::ReadOnly)
            .expect("map read-only");
        assert_eq!(
            manager.write_va(va_ro, &[0xAA]),
            Err(PageError::ReadOnly(va_ro))
        );
        let mut one = [0_u8; 1];
        manager.read_va(va_ro, &mut one).expect("read-only read");
        assert_eq!(one[0], pattern[0]);

        manager
            .map_va(va_ro, &[pages[1]], PageProtection::ReadWrite)
            .expect("remap va");
        assert_eq!(manager.map_count(pages[0]).expect("count"), 2);
        assert_eq!(manager.map_count(pages[1]).expect("count"), 3);
        assert_eq!(
            manager.release_va(va_ro),
            Err(PageError::StillMapped(va_ro))
        );
        manager.unmap_va(va_ro, 1).expect("unmap remapped");
        manager.release_va(va_ro).expect("release ro");
        assert_eq!(manager.map_count(pages[0]).expect("count"), 2);
        assert_eq!(manager.map_count(pages[1]).expect("count"), 2);
        manager.unmap_va(copied_va, 1).expect("unmap copy");
        manager.release_va(copied_va).expect("release copy");
        manager.free_physical(&dest_page).expect("free copy page");
        assert_eq!(
            manager.free_physical(&pages),
            Err(PageError::PageMapped(pages[0].index()))
        );
    }

    #[test]
    fn va_reservation_alignment_and_invalid_operations_are_rejected() {
        let mut manager = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        assert_eq!(manager.reserve_va(0, 1), Err(PageError::InvalidPageCount));
        assert_eq!(manager.reserve_va(1, 0), Err(PageError::InvalidAlignment));
        assert_eq!(manager.reserve_va(1, 3), Err(PageError::InvalidAlignment));
        let first = manager.reserve_va(1, 4).expect("aligned first");
        let second = manager.reserve_va(2, 2).expect("aligned second");
        assert!(first.is_multiple_of(4 * PAGE_BYTES));
        assert!(second.is_multiple_of(2 * PAGE_BYTES));
        let pages = manager.allocate_physical(2).expect("pages");
        assert_eq!(
            manager.map_va(first + 1, &pages[..1], PageProtection::ReadWrite),
            Err(PageError::InvalidVirtualAddress(first + 1))
        );
        assert_eq!(
            manager.map_va(
                VA_BASE + 0x1000_0000,
                &pages[..1],
                PageProtection::ReadWrite
            ),
            Err(PageError::NotReserved)
        );
        assert_eq!(
            manager.map_va(second, &[PhysicalPageId(99)], PageProtection::ReadWrite),
            Err(PageError::InvalidPhysicalPage(99))
        );
        assert_eq!(
            manager.read_va(second, &mut [0_u8; 1]),
            Err(PageError::NotMapped(second))
        );
        manager
            .map_va(first, &pages[..1], PageProtection::ReadWrite)
            .expect("map first");
        manager.release_va(first).expect_err("still mapped");
        manager.unmap_va(first, 1).expect("unmap");
        assert_eq!(manager.unmap_va(first, 1), Err(PageError::NotMapped(first)));
        manager.release_va(first).expect("release first");
        assert_eq!(manager.release_va(first), Err(PageError::NotReserved));
        let reused = manager.reserve_va(1, 1).expect("reuse released gap");
        assert_eq!(reused, first, "first-fit reuses the released range");
        assert_eq!(
            manager.read_va(reused, &mut [0_u8; 1]),
            Err(PageError::NotMapped(reused))
        );

        let mut far = GpuPageManager::new(ResidencyPolicy::disabled(), u64::MAX - 0xFFFF);
        assert_eq!(far.reserve_va(1, 1), Err(PageError::AddressOverflow));
    }

    #[test]
    fn soft_budget_evicts_lru_unpinned_pages_restores_data_and_counts_overflow() {
        let mut manager = GpuPageManager::new(small_policy(), VA_BASE);
        let a = manager.allocate_physical(1).expect("a");
        let b = manager.allocate_physical(1).expect("b");
        let c = manager.allocate_physical(1).expect("c");
        assert_eq!(manager.stats().resident_pages, 3);
        manager.pin_page(c[0]).expect("pin c");
        let d = manager.allocate_physical(1).expect("d");
        assert!(!manager.is_resident(a[0]).expect("a state"));
        assert!(manager.is_resident(b[0]).expect("b state"));
        assert!(manager.is_resident(c[0]).expect("c state"));
        assert!(manager.is_resident(d[0]).expect("d state"));
        let stats = manager.stats();
        assert_eq!(stats.evictions, 1);
        assert_eq!(stats.evicted_bytes, PAGE_BYTES);
        assert_eq!(stats.restores, 0);
        assert_eq!(stats.overflow_events, 0);

        let va = manager.reserve_va(1, 1).expect("va");
        manager
            .map_va(va, &a, PageProtection::ReadWrite)
            .expect("map a");
        manager.write_va(va, &[0x42]).expect("fault and write");
        let mut byte = [0_u8; 1];
        manager.read_va(va, &mut byte).expect("read restored");
        assert_eq!(byte, [0x42], "evicted backing kept its bytes");
        let stats = manager.stats();
        assert_eq!(stats.restores, 1);
        assert_eq!(stats.faults, 1);
        assert_eq!(stats.evictions, 2, "restoring a evicted b");
        assert!(!manager.is_resident(b[0]).expect("b evicted"));
        assert!(manager.is_resident(a[0]).expect("a restored"));
        assert_eq!(stats.resident_pages, 3);
        assert_eq!(stats.overflow_events, 0);

        manager.pin_page(a[0]).expect("pin a");
        manager.pin_page(d[0]).expect("pin d");
        let e = manager.allocate_physical(1).expect("e");
        let stats = manager.stats();
        assert_eq!(stats.evictions, 2, "nothing unpinned could be evicted");
        assert_eq!(stats.overflow_events, 1);
        assert_eq!(stats.peak_overflow_bytes, PAGE_BYTES);
        assert_eq!(stats.resident_pages, 4);
        assert_eq!(
            manager.free_physical(&c),
            Err(PageError::PagePinned(c[0].index()))
        );
        assert_eq!(
            manager.free_physical(&a),
            Err(PageError::PageMapped(a[0].index()))
        );

        manager.unmap_va(va, 1).expect("unmap a");
        manager.unpin_page(a[0]).expect("unpin a");
        manager.free_physical(&a).expect("free a");
        manager.free_physical(&b).expect("free b");
        assert_eq!(manager.stats().resident_bytes, 3 * PAGE_BYTES);
        manager.unpin_page(c[0]).expect("unpin c");
        manager.unpin_page(d[0]).expect("unpin d");
        manager.unpin_page(e[0]).expect("unpin e");
        manager.free_physical(&c).expect("free c");
        manager.free_physical(&d).expect("free d");
        manager.free_physical(&e).expect("free e");
        assert_eq!(manager.stats().physical_pages, 0);
        assert_eq!(manager.stats().resident_bytes, 0);
    }

    #[test]
    fn custom_runtime_probe_reports_the_expected_scenario() {
        let report = page_manager_probe(small_policy(), VA_BASE).expect("probe");
        assert!(report.starts_with("runtime=custom-gpu-pager v1 "));
        for field in [
            "page_bytes=65536",
            "region_bytes=2097152",
            "buddy=split+coalesce",
            "aliases=2",
            "mapped=4",
            "mapped_physical=2",
            "resident=4",
            "pinned=3",
            "budget=262144",
            "soft_limit=196608",
            "evictions=2",
            "evicted_bytes=131072",
            "restores=1",
            "faults=1",
            "overflow_events=1",
            "overflow_peak_bytes=65536",
            "protection=refused",
            "remap=ok",
            "free_mapped=refused",
            "scope=logical-unified-memory",
        ] {
            assert!(report.contains(field), "missing {field} in: {report}");
        }
        assert_eq!(page_manager_probe(small_policy(), VA_BASE), Ok(report));
        assert_eq!(
            page_manager_probe(ResidencyPolicy::disabled(), VA_BASE),
            Err(PageError::InvalidProbePolicy)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn metal_shared_pages_show_mapping_writes_in_metal_bytes() {
        use arcane_platform::gpu::MetalBackend;
        use std::sync::Arc;

        let Ok(backend) = MetalBackend::initialize_in_memory() else {
            eprintln!("skipping Metal page-backing test: this Mac has no Metal device");
            return;
        };
        let mut manager =
            GpuPageManager::new_with_metal(ResidencyPolicy::disabled(), VA_BASE, Arc::new(backend));
        let pages = manager.allocate_physical(1).expect("physical page");
        assert_eq!(manager.stats().metal_backing_pages, 1);
        let va = manager.reserve_va(1, 1).expect("reserve");
        manager
            .map_va(va, &pages, PageProtection::ReadWrite)
            .expect("map");

        let pattern: Vec<u8> = (0..GPU_PAGE_BYTES)
            .map(|index| ((index * 29 + 11) % 251) as u8)
            .collect();
        manager.write_va(va, &pattern).expect("write mapping");
        let tail = [0x11, 0x22, 0x33, 0x44];
        manager
            .write_va(va + (GPU_PAGE_BYTES as u64) - 4, &tail)
            .expect("tail write");

        let buffer = manager
            .metal_buffer(pages[0])
            .expect("page lookup")
            .expect("Metal shared buffer backing");
        assert!(buffer.is_shared());
        assert!(buffer.len() >= GPU_PAGE_BYTES as u64);
        assert_ne!(buffer.gpu_address(), 0);
        let contents = buffer.contents().expect("CPU-visible shared contents");
        // The Metal buffer owns at least GPU_PAGE_BYTES of valid shared storage.
        let metal_bytes =
            unsafe { std::slice::from_raw_parts(contents.cast::<u8>(), GPU_PAGE_BYTES) };
        assert_eq!(
            &metal_bytes[..GPU_PAGE_BYTES - 4],
            &pattern[..GPU_PAGE_BYTES - 4]
        );
        assert_eq!(&metal_bytes[GPU_PAGE_BYTES - 4..], &tail);

        let mut readback = vec![0_u8; GPU_PAGE_BYTES];
        manager.read_va(va, &mut readback).expect("read mapping");
        assert_eq!(
            &readback[..GPU_PAGE_BYTES - 4],
            &pattern[..GPU_PAGE_BYTES - 4]
        );
        assert_eq!(&readback[GPU_PAGE_BYTES - 4..], &tail);

        // Freeing the page drops its shared Metal buffer.
        manager.unmap_va(va, 1).expect("unmap");
        manager.release_va(va).expect("release");
        manager.free_physical(&pages).expect("free");
        assert_eq!(manager.stats().metal_backing_pages, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn metal_shared_pages_survive_logical_eviction_and_late_attach() {
        use arcane_platform::gpu::MetalBackend;
        use std::sync::Arc;

        let Ok(backend) = MetalBackend::initialize_in_memory() else {
            eprintln!("skipping Metal page-backing test: this Mac has no Metal device");
            return;
        };
        let backend = Arc::new(backend);

        // A page allocated before the backend is attached is converted with its bytes intact.
        let mut late = GpuPageManager::new(ResidencyPolicy::disabled(), VA_BASE);
        let pages = late.allocate_physical(1).expect("host page");
        let va = late.reserve_va(1, 1).expect("reserve");
        late.map_va(va, &pages, PageProtection::ReadWrite)
            .expect("map");
        let pattern: Vec<u8> = (0..GPU_PAGE_BYTES)
            .map(|index| ((index * 17 + 5) % 251) as u8)
            .collect();
        late.write_va(va, &pattern).expect("host write");
        assert_eq!(late.stats().metal_backing_pages, 0);
        late.set_metal_backend(Arc::clone(&backend));
        assert_eq!(late.stats().metal_backing_pages, 1);
        let buffer = late
            .metal_buffer(pages[0])
            .expect("page lookup")
            .expect("converted Metal shared buffer");
        let contents = buffer.contents().expect("shared contents");
        let metal_bytes =
            unsafe { std::slice::from_raw_parts(contents.cast::<u8>(), GPU_PAGE_BYTES) };
        assert_eq!(metal_bytes, pattern.as_slice());

        // Logical eviction keeps the shared buffer allocated; a read faults it back with data.
        let policy = ResidencyPolicy::new(2 * PAGE_BYTES, PAGE_BYTES, PAGE_BYTES);
        let mut manager = GpuPageManager::new_with_metal(policy, VA_BASE, backend);
        let first = manager.allocate_physical(1).expect("first page");
        let first_va = manager.reserve_va(1, 1).expect("first reserve");
        manager
            .map_va(first_va, &first, PageProtection::ReadWrite)
            .expect("first map");
        manager.write_va(first_va, &pattern).expect("first write");
        let second = manager.allocate_physical(1).expect("second page");
        let stats = manager.stats();
        assert_eq!(stats.evictions, 1);
        assert_eq!(stats.resident_pages, 1);
        assert_eq!(stats.metal_backing_pages, 2);
        assert!(!manager.is_resident(first[0]).expect("first state"));

        let mut restored = vec![0_u8; GPU_PAGE_BYTES];
        manager.read_va(first_va, &mut restored).expect("restore");
        assert_eq!(restored, pattern);
        let stats = manager.stats();
        assert_eq!(stats.restores, 1);
        assert_eq!(stats.faults, 1);
        assert_eq!(stats.metal_backing_pages, 2);
        assert!(manager
            .metal_buffer(first[0])
            .expect("first lookup")
            .is_some());
        assert!(manager
            .metal_buffer(second[0])
            .expect("second lookup")
            .is_some());
    }
}
