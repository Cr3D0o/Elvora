//! Fixed binary layout for persistent translations.
//!
//! The header is little-endian and fixed size. Instruction boundaries follow the header; ARM64
//! bytes follow the boundaries. SHA-256 checks cover the header with boundaries, and the code. The
//! loader rejects any length, identity, boundary or checksum mismatch before exposing an entry.

use super::{sha256, CacheEntry, CacheError, CacheIdentity, CacheLimits, InstructionBoundary};
use crate::arm64::BlockEnd;
use std::path::Path;

pub(crate) const BOUNDARY_BYTES: usize = 5;
pub(crate) const HEADER_FIXED: usize = 262;
const HEADER_HASH_OFFSET: usize = 230;
const MAGIC: &[u8; 8] = b"ELVJITC1";
const MAX_BOUNDARIES: usize = 1_000_000;

pub(crate) fn encode(identity: CacheIdentity, entry: &CacheEntry) -> Result<Vec<u8>, CacheError> {
    if entry.boundaries.len() > MAX_BOUNDARIES || entry.boundaries.len() > u32::MAX as usize {
        return Err(CacheError::InvalidEntry {
            detail: "too many instruction boundaries".to_string(),
        });
    }
    let mut header = Vec::with_capacity(HEADER_FIXED);
    header.extend_from_slice(MAGIC);
    put_u16(&mut header, identity.format_version);
    put_u32(&mut header, identity.translation_version);
    put_u32(&mut header, identity.abi_version);
    header.extend_from_slice(&identity.config_hash);
    header.extend_from_slice(&identity.image_sha256);
    put_u64(&mut header, entry.source_start);
    put_u32(&mut header, entry.source_bytes);
    put_u32(&mut header, entry.validation_bytes);
    put_u32(&mut header, entry.guest_bytes);
    put_u32(&mut header, entry.instruction_count);
    put_u32(&mut header, entry.boundaries.len() as u32);
    put_u32(&mut header, entry.code.len() as u32);
    put_u32(&mut header, (entry.code.len() / 4) as u32);
    let (tag, target, next) = encode_end(entry.end);
    header.push(tag);
    header.extend_from_slice(&[0; 7]);
    put_u64(&mut header, target);
    put_u64(&mut header, next);
    header.extend_from_slice(&entry.source_sha256);
    header.extend_from_slice(&entry.code_sha256);
    put_u64(&mut header, entry.created_unix_ms);
    put_u64(&mut header, entry.last_used_unix_ms);
    put_u64(&mut header, entry.access_count);
    debug_assert_eq!(header.len(), HEADER_HASH_OFFSET);

    let mut boundary_bytes = Vec::with_capacity(entry.boundaries.len() * BOUNDARY_BYTES);
    for boundary in &entry.boundaries {
        put_u32(&mut boundary_bytes, boundary.offset);
        boundary_bytes.push(boundary.length);
    }
    // Bind the boundary sequence to the fixed header. Code has its own checksum.
    let mut header_hash_input = Vec::with_capacity(HEADER_HASH_OFFSET + boundary_bytes.len());
    header_hash_input.extend_from_slice(&header);
    header_hash_input.extend_from_slice(&boundary_bytes);
    let header_hash = sha256(&header_hash_input);
    header.extend_from_slice(&header_hash);
    debug_assert_eq!(header.len(), HEADER_FIXED);

    let total = HEADER_FIXED
        .checked_add(entry.boundaries.len().checked_mul(BOUNDARY_BYTES).ok_or(
            CacheError::InvalidEntry {
                detail: "boundary size overflow".to_string(),
            },
        )?)
        .and_then(|len| len.checked_add(entry.code.len()))
        .ok_or(CacheError::InvalidEntry {
            detail: "cache entry size overflow".to_string(),
        })?;
    let mut bytes = Vec::with_capacity(total);
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(&boundary_bytes);
    bytes.extend_from_slice(&entry.code);
    Ok(bytes)
}

pub(crate) fn decode(
    identity: CacheIdentity,
    path: &Path,
    bytes: &[u8],
    limits: CacheLimits,
) -> Result<CacheEntry, CacheError> {
    let corrupt = |detail: &str| CacheError::Corrupt {
        path: path.to_path_buf(),
        detail: detail.to_string(),
    };
    if bytes.len() < HEADER_FIXED {
        return Err(corrupt("header is truncated"));
    }
    if &bytes[..8] != MAGIC {
        return Err(corrupt("magic does not match"));
    }
    let boundary_count = read_u32(bytes, 106, &corrupt)?;
    if boundary_count as usize > MAX_BOUNDARIES {
        return Err(corrupt("boundary count exceeds the format limit"));
    }
    let code_len = read_u32(bytes, 110, &corrupt)?;
    let boundaries_len = (boundary_count as usize)
        .checked_mul(BOUNDARY_BYTES)
        .ok_or_else(|| corrupt("boundary length overflows"))?;
    let code_offset = HEADER_FIXED
        .checked_add(boundaries_len)
        .ok_or_else(|| corrupt("code offset overflows"))?;
    let total = code_offset
        .checked_add(code_len as usize)
        .ok_or_else(|| corrupt("file length overflows"))?;
    if total != bytes.len() {
        return Err(corrupt("file has a wrong length or trailing bytes"));
    }
    let stored_header_hash = bytes
        .get(HEADER_HASH_OFFSET..HEADER_HASH_OFFSET + 32)
        .ok_or_else(|| corrupt("header checksum is missing"))?;
    let mut header_hash_input = Vec::with_capacity(HEADER_HASH_OFFSET + boundaries_len);
    header_hash_input.extend_from_slice(&bytes[..HEADER_HASH_OFFSET]);
    header_hash_input.extend_from_slice(&bytes[HEADER_FIXED..code_offset]);
    if sha256(&header_hash_input).as_slice() != stored_header_hash {
        return Err(corrupt("header or boundary checksum does not match"));
    }

    let format_version = read_u16(bytes, 8, &corrupt)?;
    let translation_version = read_u32(bytes, 10, &corrupt)?;
    let abi_version = read_u32(bytes, 14, &corrupt)?;
    if format_version != identity.format_version {
        return Err(CacheError::IdentityMismatch {
            detail: "format version differs",
        });
    }
    if translation_version != identity.translation_version {
        return Err(CacheError::IdentityMismatch {
            detail: "translation version differs",
        });
    }
    if abi_version != identity.abi_version {
        return Err(CacheError::IdentityMismatch {
            detail: "ABI version differs",
        });
    }
    if bytes[18..50] != identity.config_hash || bytes[50..82] != identity.image_sha256 {
        return Err(CacheError::IdentityMismatch {
            detail: "configuration or image identity differs",
        });
    }

    let source_start = read_u64(bytes, 82, &corrupt)?;
    let source_bytes = read_u32(bytes, 90, &corrupt)?;
    let validation_bytes = read_u32(bytes, 94, &corrupt)?;
    let guest_bytes = read_u32(bytes, 98, &corrupt)?;
    let instruction_count = read_u32(bytes, 102, &corrupt)?;
    let code_words = read_u32(bytes, 114, &corrupt)?;
    let tag = bytes[118];
    let end = decode_end(
        tag,
        read_u64(bytes, 126, &corrupt)?,
        read_u64(bytes, 134, &corrupt)?,
    )
    .ok_or_else(|| corrupt("block exit tag is invalid"))?;

    let source_sha256 = bytes[142..174]
        .try_into()
        .map_err(|_| corrupt("source checksum is missing"))?;
    let code_sha256 = bytes[174..206]
        .try_into()
        .map_err(|_| corrupt("code checksum is missing"))?;
    let created_unix_ms = read_u64(bytes, 206, &corrupt)?;
    let last_used_unix_ms = read_u64(bytes, 214, &corrupt)?;
    let access_count = read_u64(bytes, 222, &corrupt)?;

    if boundary_count != instruction_count {
        return Err(corrupt("boundary count does not match instruction count"));
    }
    if boundary_count as usize > MAX_BOUNDARIES
        || code_len == 0
        || code_len % 4 != 0
        || code_words != code_len / 4
        || code_len as usize > limits.max_bytes
    {
        return Err(corrupt("code or boundary length is invalid"));
    }

    let mut boundaries = Vec::with_capacity(boundary_count as usize);
    for index in 0..boundary_count as usize {
        let offset = HEADER_FIXED + index * BOUNDARY_BYTES;
        boundaries.push(InstructionBoundary {
            offset: read_u32(bytes, offset, &corrupt)?,
            length: bytes[offset + 4],
        });
    }
    let code = bytes[code_offset..].to_vec();
    if sha256(&code).as_slice() != code_sha256 {
        return Err(corrupt("code checksum does not match"));
    }

    let entry = CacheEntry {
        source_start,
        source_bytes,
        validation_bytes,
        guest_bytes,
        instruction_count,
        end,
        boundaries,
        code,
        source_sha256,
        code_sha256,
        created_unix_ms,
        last_used_unix_ms,
        access_count,
    };
    super::validate_entry(&entry).map_err(|error| CacheError::Corrupt {
        path: path.to_path_buf(),
        detail: error.to_string(),
    })?;
    if entry.source_bytes as usize > source_bytes_bound() {
        return Err(corrupt("source block exceeds the cache limit"));
    }
    Ok(entry)
}

fn source_bytes_bound() -> usize {
    // The configured block bound is checked by the JIT after lookup. This cap only prevents a
    // malformed file from claiming an unbounded source window.
    64 * 1024
}

fn encode_end(end: BlockEnd) -> (u8, u64, u64) {
    match end {
        BlockEnd::Fallthrough { next } => (0, 0, next),
        BlockEnd::Jump { target } => (1, target, 0),
        BlockEnd::Conditional { target, next } => (2, target, next),
        BlockEnd::Call { target, next } => (3, target, next),
        BlockEnd::Return => (4, 0, 0),
    }
}

fn decode_end(tag: u8, target: u64, next: u64) -> Option<BlockEnd> {
    Some(match tag {
        0 => BlockEnd::Fallthrough { next },
        1 => BlockEnd::Jump { target },
        2 => BlockEnd::Conditional { target, next },
        3 => BlockEnd::Call { target, next },
        4 => BlockEnd::Return,
        _ => return None,
    })
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn read_u16(
    bytes: &[u8],
    offset: usize,
    corrupt: &impl Fn(&str) -> CacheError,
) -> Result<u16, CacheError> {
    let raw: [u8; 2] = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| corrupt("header is truncated"))?
        .try_into()
        .map_err(|_| corrupt("u16 field is truncated"))?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32(
    bytes: &[u8],
    offset: usize,
    corrupt: &impl Fn(&str) -> CacheError,
) -> Result<u32, CacheError> {
    let raw: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| corrupt("header is truncated"))?
        .try_into()
        .map_err(|_| corrupt("u32 field is truncated"))?;
    Ok(u32::from_le_bytes(raw))
}

fn read_u64(
    bytes: &[u8],
    offset: usize,
    corrupt: &impl Fn(&str) -> CacheError,
) -> Result<u64, CacheError> {
    let raw: [u8; 8] = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| corrupt("header is truncated"))?
        .try_into()
        .map_err(|_| corrupt("u64 field is truncated"))?;
    Ok(u64::from_le_bytes(raw))
}
