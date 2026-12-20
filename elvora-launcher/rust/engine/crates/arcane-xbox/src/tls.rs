//! Thread-local storage for an Xbox PE32+ image.
//!
//! The image's TLS directory names a template, a zero-fill tail, the address of a shared index
//! and optional callbacks. [`install`] copies the template into the unified guest address space,
//! writes the index value and records the callbacks. Every guest thread then gets its own block
//! with [`TlsLayout::new_thread_block`], initialised from the template exactly as Windows does.
//!
//! The loader installs the main thread's block in a TEB TLS-slot array at `gs:[0x58]`; guest
//! threads created through `CreateThread` receive their own TEB and slot array before entering
//! guest code. The other TEB fields are not modelled.

use crate::pe_view::PeView;
use arcane_mem::{GuestSpace, Protection, Region, RegionKind};
use std::fmt;

/// A template larger than this is treated as a corrupt directory.
const MAX_TEMPLATE: u64 = 1 << 20;
/// Callback arrays longer than this are rejected unless a terminator follows within the bound.
const MAX_CALLBACKS: usize = 64;
/// The complete per-thread block (template plus zero-fill) is capped so a malformed TLS
/// directory cannot request a multi-gigabyte host allocation. The retail title's block is 5 KiB.
const MAX_TLS_BLOCK: u64 = 16 * 1024 * 1024;
/// A TEB's TLS slot array holds 64 pointers; the registry refuses a 65th module rather than
/// writing past the array.
pub const MAX_TLS_MODULES: usize = 64;
/// Windows TLS indices are zero-based; the first module receives slot 0.
pub const FIRST_INDEX: u32 = 0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsLayout {
    /// The image's template, copied into guest memory.
    pub template: Region,
    /// Template bytes (from the directory's start to end addresses).
    pub template_len: u64,
    pub zero_fill: u32,
    /// The shared TLS index slot, in the image or allocated when the directory names none.
    pub index: u32,
    pub index_slot: u64,
    pub index_allocated: bool,
    /// Guest addresses of the image's TLS callbacks, in table order.
    pub callbacks: Vec<u64>,
    /// The module the index belongs to, for diagnostics.
    pub module: String,
    /// The image's actual base. A callback receives this in `RCX`.
    pub image_base: u64,
}

impl TlsLayout {
    /// The size of one thread's block: the template plus its zero-fill tail.
    pub fn block_len(&self) -> u64 {
        self.template_len.saturating_add(u64::from(self.zero_fill))
    }

    fn checked_block_len(&self) -> Result<u64, TlsError> {
        let block = self
            .template_len
            .checked_add(u64::from(self.zero_fill))
            .ok_or(TlsError::TooLarge(u64::MAX))?;
        if block > MAX_TLS_BLOCK {
            return Err(TlsError::TooLarge(block));
        }
        Ok(block)
    }

    /// Allocates one thread's TLS block and initialises it from the template.
    pub fn new_thread_block(
        &self,
        space: &mut GuestSpace,
        label: &str,
    ) -> Result<Region, TlsError> {
        let block_len = self.checked_block_len()?.max(1);
        let block = space.allocate(block_len, 16, Protection::ReadWrite, RegionKind::Tls, label)?;
        let initialised = (|| -> Result<(), TlsError> {
            let template = space.read(self.template.start, self.template_len as usize)?;
            let owned = template.to_vec();
            // GuestSpace may reuse a freed TLS region. Clear the complete block first so the
            // directory's zero-fill tail never exposes stale guest data.
            let zeroes =
                vec![0_u8; usize::try_from(block_len).map_err(|_| TlsError::TooLarge(block_len))?];
            space.write(block.start, &zeroes)?;
            space.write(block.start, &owned)?;
            Ok(())
        })();
        if let Err(error) = initialised {
            let _ = space.unmap(block.start);
            return Err(error);
        }
        Ok(block)
    }

    /// Frees a thread's block at thread exit.
    pub fn release(&self, space: &mut GuestSpace, block: u64) -> Result<(), TlsError> {
        space.unmap(block)?;
        Ok(())
    }

    pub fn render(&self) -> String {
        format!(
            "tls: template 0x{:x} ({} byte(s) + {} zero), index {} at 0x{:x}{}, \
             {} callback(s)",
            self.template.start,
            self.template_len,
            self.zero_fill,
            self.index,
            self.index_slot,
            if self.index_allocated {
                " (allocated)"
            } else {
                ""
            },
            self.callbacks.len()
        )
    }
}

#[derive(Debug)]
pub enum TlsError {
    Space(arcane_mem::SpaceError),
    Malformed(String),
    TooLarge(u64),
    TooManyModules(usize),
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Space(error) => write!(f, "{error}"),
            Self::Malformed(message) => f.write_str(message),
            Self::TooLarge(size) => {
                write!(
                    f,
                    "the TLS template is {size} bytes, larger than this loader allows"
                )
            }
            Self::TooManyModules(count) => write!(
                f,
                "{count} module(s) already own a TLS index; the TEB slot array holds \
                 {MAX_TLS_MODULES}"
            ),
        }
    }
}

impl std::error::Error for TlsError {}

impl From<arcane_mem::SpaceError> for TlsError {
    fn from(error: arcane_mem::SpaceError) -> Self {
        Self::Space(error)
    }
}

/// Installs the image's TLS template and index, if it has a TLS directory.
///
/// This is the single-image entry point used by tests and by callers that own the whole process.
/// A loader with more than one image must use [`TlsRegistry::install`], which allocates a distinct
/// process-wide index per module.
pub fn install(
    view: &PeView<'_>,
    preferred_base: u64,
    actual_base: u64,
    space: &mut GuestSpace,
) -> Result<Option<TlsLayout>, TlsError> {
    install_at(
        view,
        preferred_base,
        actual_base,
        space,
        FIRST_INDEX,
        "title",
    )
}

/// Installs one image with an explicit process-wide TLS index.
///
/// Windows gives every module with a TLS directory its own index in the process TLS slot array;
/// two modules sharing index 0 would overwrite each other's block. The index is written into the
/// image's `AddressOfIndex` slot before the section protections are applied.
pub fn install_at(
    view: &PeView<'_>,
    preferred_base: u64,
    actual_base: u64,
    space: &mut GuestSpace,
    index: u32,
    module: &str,
) -> Result<Option<TlsLayout>, TlsError> {
    let Some((directory_rva, directory_size)) = view.image.tls_directory else {
        return Ok(None);
    };
    if directory_size < 40 {
        return Err(TlsError::Malformed(format!(
            "the TLS directory at RVA 0x{directory_rva:x} is {directory_size} bytes, \
             shorter than the 40-byte PE32+ layout"
        )));
    }
    let start_va = view
        .u64(directory_rva)
        .ok_or_else(|| TlsError::Malformed("the TLS start address could not be read".to_owned()))?;
    let end_va = view
        .u64(directory_rva + 8)
        .ok_or_else(|| TlsError::Malformed("the TLS end address could not be read".to_owned()))?;
    let index_va = view
        .u64(directory_rva + 16)
        .ok_or_else(|| TlsError::Malformed("the TLS index address could not be read".to_owned()))?;
    let callbacks_va = view.u64(directory_rva + 24).ok_or_else(|| {
        TlsError::Malformed("the TLS callback address could not be read".to_owned())
    })?;
    let zero_fill = view.u32(directory_rva + 32).ok_or_else(|| {
        TlsError::Malformed("the TLS zero-fill size could not be read".to_owned())
    })?;

    if end_va < start_va {
        return Err(TlsError::Malformed(format!(
            "the TLS end 0x{end_va:x} is before its start 0x{start_va:x}"
        )));
    }
    let template_len = end_va - start_va;
    if template_len > MAX_TEMPLATE {
        return Err(TlsError::TooLarge(template_len));
    }

    let template_rva = start_va
        .checked_sub(preferred_base)
        .and_then(|rva| u32::try_from(rva).ok())
        .ok_or_else(|| {
            TlsError::Malformed(format!(
                "the TLS template 0x{start_va:x} is outside the image"
            ))
        })?;
    let template_bytes = if template_len == 0 {
        &[][..]
    } else {
        let length = usize::try_from(template_len).map_err(|_| TlsError::TooLarge(template_len))?;
        view.range(template_rva, length).ok_or_else(|| {
            TlsError::Malformed(
                "the TLS template crosses a section boundary or the file".to_owned(),
            )
        })?
    };

    let block_len = template_len
        .checked_add(u64::from(zero_fill))
        .ok_or(TlsError::TooLarge(u64::MAX))?;
    if block_len > MAX_TLS_BLOCK {
        return Err(TlsError::TooLarge(block_len));
    }
    let template = space.allocate(
        block_len.max(1),
        16,
        Protection::ReadWrite,
        RegionKind::Tls,
        "tls template",
    )?;
    space.write(template.start, template_bytes)?;

    // Every fallible step after the template allocation runs inside this closure so a malformed
    // later field does not leave the template mapped for the life of the process.
    let template_start = template.start;
    let built = (|| -> Result<TlsLayout, TlsError> {
        // The index usually lives in the image's writable data. When the directory names none, the
        // loader allocates one; an address that is outside the image or not writable is malformed,
        // not silently replaced, because the guest would keep reading its original slot.
        let (index_slot, index_allocated) = if index_va != 0 {
            let rva = index_va
                .checked_sub(preferred_base)
                .and_then(|rva| u32::try_from(rva).ok())
                .ok_or_else(|| {
                    TlsError::Malformed(format!(
                        "the TLS index 0x{index_va:x} is outside the image"
                    ))
                })?;
            if !view.writable_image_range(rva, 4) {
                return Err(TlsError::Malformed(format!(
                    "the TLS index 0x{index_va:x} is not in a writable image section"
                )));
            }
            let guest = actual_base.checked_add(u64::from(rva)).ok_or_else(|| {
                TlsError::Malformed("the TLS index guest address overflows".to_owned())
            })?;
            space.write_u32(guest, index).map_err(|_| {
                TlsError::Malformed(format!(
                    "the TLS index 0x{index_va:x} is not in a writable image region"
                ))
            })?;
            (guest, false)
        } else {
            allocate_index(space, index)?
        };

        let mut callbacks = Vec::new();
        if callbacks_va != 0 {
            let rva = callbacks_va
                .checked_sub(preferred_base)
                .and_then(|rva| u32::try_from(rva).ok())
                .ok_or_else(|| {
                    TlsError::Malformed(format!(
                        "the TLS callback table 0x{callbacks_va:x} is outside the image"
                    ))
                })?;
            if !view.image_range(rva, 8) {
                return Err(TlsError::Malformed(format!(
                    "the TLS callback table 0x{callbacks_va:x} is not in one image section"
                )));
            }
            let guest = actual_base.checked_add(u64::from(rva)).ok_or_else(|| {
                TlsError::Malformed("the TLS callback table guest address overflows".to_owned())
            })?;
            let mut terminated = false;
            for index in 0..=MAX_CALLBACKS {
                let entry_rva = rva.checked_add((index * 8) as u32).ok_or_else(|| {
                    TlsError::Malformed("the TLS callback table RVA overflows".to_owned())
                })?;
                if !view.image_range(entry_rva, 8) {
                    return Err(TlsError::Malformed(format!(
                        "the TLS callback table leaves its image section at entry {index}"
                    )));
                }
                let at = guest.checked_add((index * 8) as u64).ok_or_else(|| {
                    TlsError::Malformed("the TLS callback table address overflows".to_owned())
                })?;
                let callback = space.read_u64(at).map_err(|_| {
                    TlsError::Malformed(format!(
                        "the TLS callback table ends outside mapped memory at 0x{at:x}"
                    ))
                })?;
                if callback == 0 {
                    terminated = true;
                    break;
                }
                if callbacks.len() == MAX_CALLBACKS {
                    return Err(TlsError::Malformed(format!(
                        "the TLS callback table has more than {MAX_CALLBACKS} entries"
                    )));
                }
                // The callback table lives in the image and is read after relocations, so every
                // entry already contains `actual_base + RVA`. An image loaded away from its preferred
                // base must have a DIR64 relocation for the table; accepting a preferred-base value
                // here would silently execute a different address (or translate twice).
                let callback_rva = callback
                    .checked_sub(actual_base)
                    .and_then(|rva| u32::try_from(rva).ok())
                    .ok_or_else(|| {
                        TlsError::Malformed(format!(
                            "TLS callback 0x{callback:x} is outside the image"
                        ))
                    })?;
                if !view.executable_image_range(callback_rva, 1) {
                    return Err(TlsError::Malformed(format!(
                        "TLS callback 0x{callback:x} is not in an executable image section"
                    )));
                }
                let callback = actual_base
                    .checked_add(u64::from(callback_rva))
                    .ok_or_else(|| {
                        TlsError::Malformed("the TLS callback guest address overflows".to_owned())
                    })?;
                callbacks.push(callback);
            }
            if !terminated {
                return Err(TlsError::Malformed(
                    "the TLS callback table has no terminator".to_owned(),
                ));
            }
        }

        Ok(TlsLayout {
            template,
            template_len,
            zero_fill,
            index,
            index_slot,
            index_allocated,
            callbacks,
            module: module.to_owned(),
            image_base: actual_base,
        })
    })();
    if built.is_err() {
        let _ = space.unmap(template_start);
    }
    built.map(Some)
}

fn allocate_index(space: &mut GuestSpace, index: u32) -> Result<(u64, bool), TlsError> {
    let region = space.allocate(4, 4, Protection::ReadWrite, RegionKind::Tls, "tls index")?;
    space.write_u32(region.start, index)?;
    Ok((region.start, true))
}

/// The process-wide TLS index table.
///
/// Every loaded image with a TLS directory owns exactly one index. The registry installs the
/// image (template, index slot, callbacks), hands out per-thread blocks for every layout, and
/// writes the blocks into a TEB slot array in module order. It is the single owner of TLS state.
/// The title is marked explicitly so its callbacks run after every DLL's, as Windows orders
/// module initialisation, even though its TLS index is usually 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TlsRegistry {
    layouts: Vec<TlsLayout>,
    /// The layout that belongs to the title image. Windows runs every DLL's callbacks before the
    /// EXE's, so callbacks are ordered with this one last even though its index is 0.
    title: Option<usize>,
}

impl TlsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry with pre-installed layouts. The layouts are validated here: an index must be
    /// below [`MAX_TLS_MODULES`] and must not be reused, because the TEB slot array is indexed by
    /// it. A caller that reconstructs process state is responsible for calling [`Self::set_title`].
    pub fn from_layouts(layouts: Vec<TlsLayout>) -> Result<Self, TlsError> {
        let mut seen = [false; MAX_TLS_MODULES];
        for layout in &layouts {
            let index = usize::try_from(layout.index)
                .ok()
                .filter(|index| *index < MAX_TLS_MODULES)
                .ok_or(TlsError::TooManyModules(layouts.len()))?;
            if seen[index] {
                return Err(TlsError::Malformed(format!(
                    "TLS index {index} is assigned to more than one module"
                )));
            }
            seen[index] = true;
        }
        Ok(Self {
            layouts,
            title: None,
        })
    }

    /// Marks one installed layout as the title's. Callback order puts it last.
    pub fn set_title(&mut self, index: usize) -> Result<(), TlsError> {
        if index >= self.layouts.len() {
            return Err(TlsError::Malformed(format!("no TLS layout {index} exists")));
        }
        self.title = Some(index);
        Ok(())
    }

    /// Installs one image and returns the position it occupies in load order, or `None` when the
    /// image has no TLS directory. That position is not the TLS index: read
    /// `layout(position).index` for the index, and pass the position to [`Self::set_title`].
    pub fn install(
        &mut self,
        view: &PeView<'_>,
        preferred_base: u64,
        actual_base: u64,
        space: &mut GuestSpace,
        module: &str,
    ) -> Result<Option<usize>, TlsError> {
        if self.layouts.len() >= MAX_TLS_MODULES {
            return Err(TlsError::TooManyModules(self.layouts.len()));
        }
        // The next free index, not `layouts.len()`: a registry rebuilt from layouts with a gap
        // must not hand out an index another module already owns.
        let index = (0..MAX_TLS_MODULES)
            .find(|candidate| {
                !self
                    .layouts
                    .iter()
                    .any(|layout| layout.index as usize == *candidate)
            })
            .ok_or(TlsError::TooManyModules(self.layouts.len()))? as u32;
        let Some(layout) = install_at(view, preferred_base, actual_base, space, index, module)?
        else {
            return Ok(None);
        };
        self.layouts.push(layout);
        Ok(Some(self.layouts.len() - 1))
    }

    /// Installs the title image and marks it as the EXE layout for callback ordering.
    pub fn install_title(
        &mut self,
        view: &PeView<'_>,
        preferred_base: u64,
        actual_base: u64,
        space: &mut GuestSpace,
        module: &str,
    ) -> Result<Option<usize>, TlsError> {
        let index = self.install(view, preferred_base, actual_base, space, module)?;
        if let Some(index) = index {
            self.title = Some(index);
        }
        Ok(index)
    }

    pub fn layouts(&self) -> &[TlsLayout] {
        &self.layouts
    }

    pub fn layout(&self, index: usize) -> Option<&TlsLayout> {
        self.layouts.get(index)
    }

    pub fn len(&self) -> usize {
        self.layouts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.layouts.is_empty()
    }

    /// One block for every installed module, in index order.
    pub fn new_thread_blocks(
        &self,
        space: &mut GuestSpace,
        label: &str,
    ) -> Result<Vec<Region>, TlsError> {
        let mut blocks = Vec::with_capacity(self.layouts.len());
        for layout in &self.layouts {
            match layout.new_thread_block(space, label) {
                Ok(block) => blocks.push(block),
                Err(error) => {
                    // Roll back the blocks this thread already owns; a failed thread must not
                    // leave unmapped-but-live TLS regions behind.
                    for block in blocks {
                        let _ = space.unmap(block.start);
                    }
                    return Err(error);
                }
            }
        }
        Ok(blocks)
    }

    /// Writes `blocks[index]` into `slots[index]` for every module. The slot array is passed as a
    /// region so the write is proven to stay inside it.
    pub fn write_slots(
        &self,
        space: &mut GuestSpace,
        slots: &Region,
        blocks: &[Region],
    ) -> Result<(), TlsError> {
        if blocks.len() != self.layouts.len() {
            return Err(TlsError::Malformed(format!(
                "{} TLS block(s) for {} module(s)",
                blocks.len(),
                self.layouts.len()
            )));
        }
        for (layout, block) in self.layouts.iter().zip(blocks) {
            let index = layout.index as usize;
            if index >= MAX_TLS_MODULES {
                return Err(TlsError::TooManyModules(index));
            }
            let offset = (index as u64)
                .checked_mul(8)
                .and_then(|offset| offset.checked_add(8))
                .ok_or_else(|| TlsError::Malformed("the TLS slot offset overflows".to_owned()))?;
            if offset > slots.len {
                return Err(TlsError::Malformed(format!(
                    "TLS index {index} needs {offset} slot byte(s), the array holds {}",
                    slots.len
                )));
            }
            let at = slots
                .start
                .checked_add(offset - 8)
                .ok_or_else(|| TlsError::Malformed("the TLS slot address overflows".to_owned()))?;
            space.write_u64(at, block.start)?;
        }
        Ok(())
    }

    /// Callbacks with shipped DLLs first and the title last, as Windows orders module
    /// initialisation. Inside a module, callbacks keep table order.
    pub fn callbacks(&self) -> Vec<(u64, u64)> {
        let mut all = Vec::new();
        let title = self.title.filter(|index| *index < self.layouts.len());
        for (index, layout) in self.layouts.iter().enumerate() {
            if Some(index) == title {
                continue;
            }
            for callback in &layout.callbacks {
                all.push((layout.image_base, *callback));
            }
        }
        if let Some(title) = title {
            for callback in &self.layouts[title].callbacks {
                all.push((self.layouts[title].image_base, *callback));
            }
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xbox_detect::pe;

    const BASE: u64 = 0x1_4000_0000;
    const DIR: u32 = 0x2000;

    fn image(_template_len: u64, _index_va: u64, _callbacks_va: u64) -> pe::Image {
        pe::Image {
            machine: 0x8664,
            is_64_bit: true,
            image_base: BASE,
            entry_rva: 0x1000,
            size_of_image: 0x4000,
            size_of_headers: 0x200,
            subsystem: 3,
            dll_characteristics: 0,
            tls_directory: Some((DIR, 40)),
            relocation_directory: None,
            sections: vec![
                pe::Section {
                    name: ".text".to_owned(),
                    virtual_address: 0x1000,
                    virtual_size: 0x1000,
                    raw_pointer: 0x100,
                    raw_size: 0,
                    characteristics: 0x6000_0020,
                },
                pe::Section {
                    name: ".rdata".to_owned(),
                    virtual_address: 0x2000,
                    virtual_size: 0x1000,
                    raw_pointer: 0x200,
                    raw_size: 0x1000,
                    characteristics: 0x4000_0040,
                },
                pe::Section {
                    name: ".data".to_owned(),
                    virtual_address: 0x3000,
                    virtual_size: 0x1000,
                    raw_pointer: 0x1300,
                    raw_size: 0x100,
                    characteristics: 0xC000_0040,
                },
            ],
            imports: Vec::new(),
            unreadable_imports: 0,
            truncated_imports: false,
        }
    }

    fn raw(template_len: u64, index_va: u64, callbacks_va: u64, zero_fill: u32) -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x1400];
        let at = 0x200;
        bytes[at..at + 8].copy_from_slice(&(BASE + 0x2800).to_le_bytes()); // StartAddressOfRawData
        bytes[at + 8..at + 16].copy_from_slice(&(BASE + 0x2800 + template_len).to_le_bytes());
        bytes[at + 16..at + 24].copy_from_slice(&index_va.to_le_bytes());
        bytes[at + 24..at + 32].copy_from_slice(&callbacks_va.to_le_bytes());
        bytes[at + 32..at + 36].copy_from_slice(&zero_fill.to_le_bytes());
        bytes
    }

    fn space() -> GuestSpace {
        let mut space = GuestSpace::reserve(BASE, 0x4_0000).expect("space");
        space
            .map(
                BASE,
                0x4000,
                Protection::ReadWrite,
                RegionKind::Image,
                "image",
                None,
            )
            .expect("image");
        space
    }

    #[test]
    fn installs_the_template_and_index() {
        let image = image(8, BASE + 0x3000, 0);
        let mut raw = raw(8, BASE + 0x3000, 0, 4);
        raw[0xA00..0xA08].copy_from_slice(b"ABCDEFGH");
        let bytes = raw;
        let view = PeView::new(&bytes, &image);
        let mut space = space();
        let tls = install(&view, BASE, BASE, &mut space)
            .expect("tls")
            .expect("directory");
        assert_eq!(tls.template_len, 8);
        assert_eq!(tls.zero_fill, 4);
        assert_eq!(tls.index, 0);
        assert_eq!(tls.index_slot, BASE + 0x3000);
        assert!(!tls.index_allocated);
        assert_eq!(space.read_u32(BASE + 0x3000).expect("index"), 0);
        assert_eq!(
            space.read(tls.template.start, 8).expect("template"),
            b"ABCDEFGH"
        );
        assert!(tls.render().contains("index 0"));
    }

    #[test]
    fn every_thread_gets_its_own_initialised_block() {
        let image = image(8, 0, 0);
        let mut raw = raw(8, 0, 0, 4);
        raw[0xA00..0xA08].copy_from_slice(b"12345678");
        let view = PeView::new(&raw, &image);
        let mut space = space();
        let tls = install(&view, BASE, BASE, &mut space)
            .expect("tls")
            .expect("directory");
        assert!(tls.index_allocated);
        let first = tls
            .new_thread_block(&mut space, "tls thread 1")
            .expect("block");
        let second = tls
            .new_thread_block(&mut space, "tls thread 2")
            .expect("block");
        assert_ne!(first.start, second.start);
        assert_eq!(space.read(first.start, 8).expect("read"), b"12345678");
        space.write(first.start, b"changed!").expect("write");
        assert_eq!(space.read(second.start, 8).expect("read"), b"12345678");
        tls.release(&mut space, first.start).expect("release");
        assert!(space.region_at(first.start).is_none());
    }

    #[test]
    fn a_reused_block_clears_the_zero_fill_tail() {
        let image = image(8, 0, 0);
        let mut raw = raw(8, 0, 0, 4);
        raw[0xA00..0xA08].copy_from_slice(b"12345678");
        let view = PeView::new(&raw, &image);
        let mut space = space();
        let tls = install(&view, BASE, BASE, &mut space)
            .expect("tls")
            .expect("directory");
        let first = tls
            .new_thread_block(&mut space, "tls reused block")
            .expect("block");
        space.write(first.start, &[0xaa; 12]).expect("stale fill");
        tls.release(&mut space, first.start).expect("release");
        let reused = tls
            .new_thread_block(&mut space, "tls reused block")
            .expect("reused block");
        assert_eq!(reused.start, first.start, "the allocator reuses the block");
        assert_eq!(
            space.read(reused.start, 12).expect("block bytes"),
            [b"12345678".as_slice(), &[0; 4]].concat()
        );
    }

    #[test]
    fn the_registry_writes_one_slot_per_module_and_keeps_callback_order() {
        let mut space = space();
        let block_a = space
            .allocate(16, 16, Protection::ReadWrite, RegionKind::Tls, "block a")
            .expect("block");
        let block_b = space
            .allocate(16, 16, Protection::ReadWrite, RegionKind::Tls, "block b")
            .expect("block");
        let slots = space
            .allocate(0x800, 8, Protection::ReadWrite, RegionKind::Tls, "slots")
            .expect("slots");
        let layout = |index, module: &str, image_base, callbacks: Vec<u64>, template| TlsLayout {
            template,
            template_len: 0,
            zero_fill: 0,
            index,
            index_slot: 0,
            index_allocated: false,
            callbacks,
            module: module.to_owned(),
            image_base,
        };
        let mut registry = TlsRegistry::from_layouts(vec![
            layout(0, "title", 0x1000, vec![0x10], block_a.clone()),
            layout(1, "dll", 0x2000, vec![0x20, 0x30], block_b.clone()),
        ])
        .expect("registry");
        registry.set_title(0).expect("title");
        registry
            .write_slots(&mut space, &slots, &[block_a.clone(), block_b.clone()])
            .expect("slots");
        assert_eq!(space.read_u64(slots.start).expect("slot 0"), block_a.start);
        assert_eq!(
            space.read_u64(slots.start + 8).expect("slot 1"),
            block_b.start
        );
        assert_eq!(
            registry.callbacks(),
            vec![(0x2000, 0x20), (0x2000, 0x30), (0x1000, 0x10)],
            "shipped DLLs first, the EXE last; table order inside a module"
        );
        assert!(registry
            .write_slots(&mut space, &slots, &[block_a])
            .is_err());
    }

    #[test]
    fn the_registry_rejects_duplicate_or_out_of_range_indices() {
        let mut space = space();
        let block = space
            .allocate(
                8,
                8,
                Protection::ReadWrite,
                RegionKind::Tls,
                "slot bound block",
            )
            .expect("block");
        let layout = |index| TlsLayout {
            template: block.clone(),
            template_len: 0,
            zero_fill: 0,
            index,
            index_slot: 0,
            index_allocated: false,
            callbacks: Vec::new(),
            module: format!("module {index}"),
            image_base: 0x1000,
        };
        assert!(matches!(
            TlsRegistry::from_layouts(vec![layout(0), layout(0)]),
            Err(TlsError::Malformed(_))
        ));
        assert!(TlsRegistry::from_layouts(vec![layout(MAX_TLS_MODULES as u32)]).is_err());
        assert!(TlsRegistry::from_layouts(vec![layout(MAX_TLS_MODULES as u32 - 1)]).is_ok());
        assert!(TlsRegistry::from_layouts(vec![layout(0)])
            .expect("registry")
            .set_title(1)
            .is_err());
    }

    #[test]
    fn a_gapped_registry_assigns_the_free_index_and_a_short_slot_array_is_refused() {
        let mut space = space();
        let block_a = space
            .allocate(16, 16, Protection::ReadWrite, RegionKind::Tls, "block a")
            .expect("block");
        let layout = |index, module: &str| TlsLayout {
            template: block_a.clone(),
            template_len: 0,
            zero_fill: 0,
            index,
            index_slot: 0,
            index_allocated: false,
            callbacks: Vec::new(),
            module: module.to_owned(),
            image_base: 0x1000,
        };
        let mut registry = TlsRegistry::from_layouts(vec![layout(2, "gapped module")])
            .expect("registry with a gap");
        let image = image(8, 0, 0);
        let mut raw = raw(8, 0, 0, 4);
        raw[0xA00..0xA08].copy_from_slice(b"12345678");
        let view = PeView::new(&raw, &image);
        let index = registry
            .install(&view, BASE, BASE, &mut space, "second module")
            .expect("install");
        assert_eq!(
            index,
            Some(1),
            "the layout is appended; its TLS index is the free 0"
        );
        let block_b = space
            .allocate(16, 16, Protection::ReadWrite, RegionKind::Tls, "block b")
            .expect("block b");
        let mapped = space
            .allocate(0x800, 8, Protection::ReadWrite, RegionKind::Tls, "slots")
            .expect("mapped slots");
        // The allocator rounds to a page, so a deliberately truncated view is constructed to prove
        // the registry itself refuses to write past the array it is given.
        let mut short = mapped.clone();
        short.len = 16;
        assert!(registry
            .write_slots(&mut space, &short, &[block_a.clone(), block_b.clone()])
            .is_err());
        let slots = mapped;
        registry
            .write_slots(&mut space, &slots, &[block_a.clone(), block_b.clone()])
            .expect("slots");
        assert_eq!(
            space.read_u64(slots.start + 16).expect("slot 2"),
            block_a.start
        );
        assert_eq!(space.read_u64(slots.start).expect("slot 0"), block_b.start);
    }

    #[test]
    fn a_short_directory_is_malformed() {
        let mut image = image(8, 0, 0);
        image.tls_directory = Some((DIR, 16));
        let bytes = raw(8, 0, 0, 0);
        let view = PeView::new(&bytes, &image);
        let mut space = space();
        let error = install(&view, BASE, BASE, &mut space).unwrap_err();
        assert!(matches!(error, TlsError::Malformed(_)));
    }

    #[test]
    fn a_read_only_tls_index_is_rejected() {
        let image = image(8, BASE + 0x2000, 0);
        let raw = raw(8, BASE + 0x2000, 0, 0);
        let view = PeView::new(&raw, &image);
        let mut space = space();
        let error = install(&view, BASE, BASE, &mut space).unwrap_err();
        assert!(matches!(error, TlsError::Malformed(_)));
    }

    #[test]
    fn an_oversized_zero_fill_is_rejected_before_allocation() {
        let image = image(8, 0, 0);
        let raw = raw(8, 0, 0, u32::MAX);
        let view = PeView::new(&raw, &image);
        let mut space = space();
        let error = install(&view, BASE, BASE, &mut space).unwrap_err();
        assert!(matches!(error, TlsError::TooLarge(_)), "{error}");
    }

    #[test]
    fn an_unterminated_callback_table_is_rejected() {
        let image = image(0, 0, BASE + 0x2200);
        let raw = raw(0, 0, BASE + 0x2200, 0);
        let view = PeView::new(&raw, &image);
        let mut space = space();
        for index in 0..=MAX_CALLBACKS {
            space
                .write_u64(BASE + 0x2200 + (index * 8) as u64, BASE + 0x1000)
                .expect("callback table");
        }
        let error = install(&view, BASE, BASE, &mut space).unwrap_err();
        assert!(matches!(error, TlsError::Malformed(_)), "{error}");
    }

    #[test]
    fn callbacks_are_translated_to_their_guest_addresses() {
        let image = image(0, 0, BASE + 0x2200);
        let raw = raw(0, 0, BASE + 0x2200, 0);
        let view = PeView::new(&raw, &image);
        let mut space = space();
        // The callback table lives in the image's mapped bytes.
        space
            .write_u64(BASE + 0x2200, BASE + 0x1000)
            .expect("callback table");
        let tls = install(&view, BASE, BASE, &mut space)
            .expect("tls")
            .expect("directory");
        assert_eq!(tls.callbacks, vec![BASE + 0x1000]);
    }

    #[test]
    fn a_relocated_callback_below_the_preferred_base_is_resolved_once() {
        let alternate = BASE - 0x1_0000;
        let image = image(0, 0, BASE + 0x2200);
        let raw = raw(0, 0, BASE + 0x2200, 0);
        let view = PeView::new(&raw, &image);
        let mut space = GuestSpace::reserve(alternate, 0x4_0000).expect("space");
        space
            .map(
                alternate,
                0x4000,
                Protection::ReadWrite,
                RegionKind::Image,
                "image",
                None,
            )
            .expect("map");
        space
            .write_u64(alternate + 0x2200, alternate + 0x1000)
            .expect("callback table");
        let tls = install(&view, BASE, alternate, &mut space)
            .expect("tls")
            .expect("directory");
        assert_eq!(tls.callbacks, vec![alternate + 0x1000]);
    }

    #[test]
    fn a_relocated_callback_is_not_translated_twice() {
        let alternate = BASE + 0x1_0000;
        let image = image(0, 0, BASE + 0x2200);
        let raw = raw(0, 0, BASE + 0x2200, 0);
        let view = PeView::new(&raw, &image);
        let mut space = GuestSpace::reserve(alternate, 0x4_0000).expect("space");
        space
            .map(
                alternate,
                0x4000,
                Protection::ReadWrite,
                RegionKind::Image,
                "image",
                None,
            )
            .expect("map");
        // A relocated image carries an actual-base pointer in its callback table.
        space
            .write_u64(alternate + 0x2200, alternate + 0x1000)
            .expect("callback table");
        let tls = install(&view, BASE, alternate, &mut space)
            .expect("tls")
            .expect("directory");
        assert_eq!(tls.callbacks, vec![alternate + 0x1000]);
    }
}
