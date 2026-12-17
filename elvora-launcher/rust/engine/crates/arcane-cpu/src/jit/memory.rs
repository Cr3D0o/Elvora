//! Executable ARM64 pages for the JIT.
//!
//! Each published block owns one private anonymous page. The page starts as `PROT_NONE`, is made
//! writable only long enough to copy finished words, then becomes RX. It is never RWX. The
//! instruction cache is synchronised before the page becomes visible to the block cache.
//!
//! macOS may refuse execute permission for an anonymous page in a hardened process without a JIT
//! entitlement. That failure is returned to the caller; this module never disables a macOS
//! protection or asks for a writable executable mapping.
//!
//! A published page is immutable. [`JitPageLease`] keeps its mapping alive after the engine removes
//! the block, so invalidation cannot unmap code that another thread is executing.

use super::error::JitError;
use crate::arm64::GuestContext;
use arcane_mem::{GuestArena, Protection};
use std::ffi::c_void;
use std::sync::Arc;

/// First word of every Part 3 block: reserve the callee-save area before x27 is reused.
const PROLOGUE_STACK_WORD: u32 = 0xD103_83FF;
/// Second word: save the caller's x19, including its callee-saved x27 slot before the move.
const PROLOGUE_SAVE_WORD: u32 = 0xF900_03F3;
/// The last word of every Part 3 block.
const RETURN_WORD: u32 = 0xD65F_03C0;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    /// Invalidate the host instruction cache for a range. macOS exports this from libSystem.
    fn sys_icache_invalidate(start: *mut c_void, len: usize);
}

/// A page containing one complete, immutable generated block.
#[derive(Debug)]
pub(crate) struct ExecutablePage {
    arena: GuestArena,
    code_len: usize,
    page_len: usize,
}

// SAFETY: after `from_bytes`/`new` returns, the page is RX and has no safe method that mutates the
// mapping. `code_ptr` returns a const pointer. The arena is released only when the last `Arc`
// owner is dropped, after every lease that could execute the code has gone.
unsafe impl Sync for ExecutablePage {}

impl ExecutablePage {
    /// Validate and publish `words` as one RX page.
    ///
    /// No page is returned unless the words have a complete ARCANE block shape, fit in a host
    /// page, and the host accepts the RX protection change. The words are copied directly into
    /// the committed page; no intermediate byte vector is allocated.
    pub(crate) fn new(words: &[u32], guest_address: u64) -> Result<Self, JitError> {
        validate_words(words, guest_address)?;
        let bytes_len = words.len().saturating_mul(4);
        Self::publish(guest_address, bytes_len, |arena| {
            // Copy complete words in a small stack buffer. This is the only code copy into the RX
            // page; the Part 6 caller no longer builds `to_bytes` and a cloned word vector first.
            let mut bytes = [0_u8; 4096];
            let mut offset = 0_usize;
            for chunk in words.chunks(bytes.len() / 4) {
                let mut used = 0_usize;
                for word in chunk {
                    bytes[used..used + 4].copy_from_slice(&word.to_le_bytes());
                    used += 4;
                }
                arena
                    .write(offset, used)
                    .map_err(|error| JitError::executable_memory(guest_address, &error))?
                    .copy_from_slice(&bytes[..used]);
                offset += used;
            }
            Ok(())
        })
    }

    /// Publish persisted code only after checking its complete block shape and page bound.
    ///
    /// A cache entry supplies bytes, not trusted words. This constructor does not decode ARM64;
    /// it enforces the Part 3 function envelope and the same RX publication rules as `new`.
    pub(crate) fn from_bytes(bytes: &[u8], guest_address: u64) -> Result<Self, JitError> {
        if bytes.len() < 2 * std::mem::size_of::<u32>() || !bytes.len().is_multiple_of(4) {
            return Err(JitError::InvalidGeneratedCode {
                address: guest_address,
                detail: "generated code has an invalid byte length",
            });
        }
        let first = u32::from_le_bytes(bytes[..4].try_into().expect("four bytes"));
        let second = u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes"));
        let last = u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().expect("four bytes"));
        validate_shape(first, second, last, guest_address)?;

        let bytes_len = bytes.len();
        Self::publish(guest_address, bytes_len, |arena| {
            arena
                .write(0, bytes_len)
                .map_err(|error| JitError::executable_memory(guest_address, &error))?
                .copy_from_slice(bytes);
            Ok(())
        })
    }

    /// Reserve one host page, write it through a callback, then make it RX. Both the fresh-word
    /// path and the persisted-byte path use this single publication sequence.
    fn publish<F>(guest_address: u64, bytes_len: usize, write: F) -> Result<Self, JitError>
    where
        F: FnOnce(&mut GuestArena) -> Result<(), JitError>,
    {
        // `reserve(1)` rounds to one host page. The page is PROT_NONE until the writable commit
        // below, so no executable alias exists while the bytes are copied.
        let mut arena = GuestArena::reserve(1)
            .map_err(|error| JitError::executable_memory(guest_address, &error))?;
        let page_len = arena.len();
        if bytes_len > page_len {
            return Err(JitError::InvalidGeneratedCode {
                address: guest_address,
                detail: "generated code is larger than one host page",
            });
        }

        arena
            .commit(0, page_len, true)
            .map_err(|error| JitError::executable_memory(guest_address, &error))?;
        write(&mut arena)?;

        // This is the only transition to execute permission. A failure leaves the page writable
        // only until it is dropped, never writable and executable.
        arena
            .commit_protected(0, page_len, Protection::ReadExecute)
            .map_err(|error| JitError::executable_memory(guest_address, &error))?;

        #[cfg(target_os = "macos")]
        unsafe {
            sys_icache_invalidate(arena.base().cast::<c_void>(), bytes_len);
        }

        Ok(Self {
            arena,
            code_len: bytes_len,
            page_len,
        })
    }

    pub(crate) fn code_ptr(&self) -> *const u8 {
        self.arena.base().cast_const()
    }

    pub(crate) fn code_len(&self) -> usize {
        self.code_len
    }

    pub(crate) fn page_len(&self) -> usize {
        self.page_len
    }

    #[cfg(test)]
    pub(crate) fn protection(&self) -> Option<Protection> {
        self.arena.protection_of(0)
    }
}

fn validate_words(words: &[u32], guest_address: u64) -> Result<(), JitError> {
    if words.len() < 2 {
        return Err(JitError::InvalidGeneratedCode {
            address: guest_address,
            detail: "generated code has an invalid word count",
        });
    }
    validate_shape(words[0], words[1], words[words.len() - 1], guest_address)
}

fn validate_shape(first: u32, second: u32, last: u32, guest_address: u64) -> Result<(), JitError> {
    if first != PROLOGUE_STACK_WORD || second != PROLOGUE_SAVE_WORD {
        return Err(JitError::InvalidGeneratedCode {
            address: guest_address,
            detail: "missing Part 3 prologue",
        });
    }
    if last != RETURN_WORD {
        return Err(JitError::InvalidGeneratedCode {
            address: guest_address,
            detail: "missing final return",
        });
    }
    Ok(())
}

/// A lease that keeps one generated block mapped while a caller executes it.
///
/// The lease is `Send + Sync` and can be cloned. Invalidation removes the engine's lookup entry,
/// but the page is unmapped only when the last lease is dropped.
#[derive(Clone, Debug)]
pub struct JitPageLease {
    page: Arc<ExecutablePage>,
    source_start: u64,
}

impl JitPageLease {
    pub(crate) fn new(page: Arc<ExecutablePage>, source_start: u64) -> Self {
        Self { page, source_start }
    }

    pub fn source_start(&self) -> u64 {
        self.source_start
    }

    pub fn code_len(&self) -> usize {
        self.page.code_len()
    }

    /// Execute the leased block with a caller-owned guest context.
    ///
    /// # Safety
    ///
    /// `context` must describe the guest state for which the block was translated, and its memory
    /// base must remain valid for the whole call. The lease must stay alive until the call returns.
    /// This method does not inspect or validate the guest context.
    pub unsafe fn call(&self, context: &mut GuestContext) {
        let function: unsafe extern "C" fn(*mut GuestContext) =
            unsafe { std::mem::transmute(self.page.code_ptr()) };
        unsafe {
            function(context);
        }
    }
}
