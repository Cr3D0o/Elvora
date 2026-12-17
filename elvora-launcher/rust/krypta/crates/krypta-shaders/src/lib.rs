//! Read-only shader container inspection for KRYPTA.
//!
//! This crate identifies two documented container shapes and reports their bounded header
//! metadata:
//!
//! - DXBC: a 32-byte header, a chunk-offset table and FourCC-sized chunks. A `DXIL` chunk is
//!   reported as a presence flag; the DXIL payload is not decoded.
//! - SPIR-V: a 20-byte header followed by 32-bit instruction words.
//!
//! The input is opened read-only and is never executed or modified. A file larger than
//! [`MAX_SHADER_BYTES`] is refused before it is hashed. Unknown and malformed containers are
//! refused explicitly; this crate does not guess a format from a partial signature.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// The largest shader file this inspector will hash and inspect.
pub const MAX_SHADER_BYTES: u64 = 512 * 1024 * 1024;
const MAX_DXBC_CHUNKS: usize = 1_000_000;

/// Why a shader file could not be inspected.
#[derive(Debug)]
pub enum ShaderError {
    /// The input is not a regular file.
    NotFile,
    /// The input exceeds [`MAX_SHADER_BYTES`].
    TooLarge { bytes: u64, limit: u64 },
    /// The file ended before a required header or table.
    Truncated(&'static str),
    /// A header or chunk table contains an invalid value.
    Malformed(String),
    /// The bytes do not match a supported shader container.
    Unknown,
    /// An I/O or hashing operation failed.
    Io(String),
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFile => f.write_str("not a regular file"),
            Self::TooLarge { bytes, limit } => write!(
                f,
                "shader is {bytes} bytes; inspection is limited to {limit} bytes"
            ),
            Self::Truncated(what) => write!(f, "truncated {what}"),
            Self::Malformed(detail) => write!(f, "malformed shader container: {detail}"),
            Self::Unknown => f.write_str("unknown shader container"),
            Self::Io(detail) => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for ShaderError {}

/// One DXBC chunk. `offset` points at its FourCC and `bytes` is the payload length after the
/// eight-byte FourCC/size header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DxbcChunk {
    pub fourcc: String,
    pub offset: u64,
    pub bytes: u64,
}

/// DXBC container facts. `has_dxil` means a `DXIL` chunk is present; its contents are not decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DxbcReport {
    pub chunk_count: u32,
    pub chunks: Vec<DxbcChunk>,
    pub has_dxil: bool,
}

/// SPIR-V header facts. Instruction words are counted but not decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpirvReport {
    pub version: u32,
    pub generator: u32,
    pub bound: u32,
    pub schema: u32,
    pub instruction_words: u64,
}

/// The result of inspecting one shader file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShaderReport {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    /// `DXBC` or `SPIR-V`.
    pub format: String,
    pub dxbc: Option<DxbcReport>,
    pub spirv: Option<SpirvReport>,
}

/// Inspect one shader container without writing or executing it.
pub fn inspect(path: &Path) -> Result<ShaderReport, ShaderError> {
    let metadata = fs::metadata(path).map_err(|error| ShaderError::Io(error.to_string()))?;
    if !metadata.is_file() {
        return Err(ShaderError::NotFile);
    }
    if metadata.len() > MAX_SHADER_BYTES {
        return Err(ShaderError::TooLarge {
            bytes: metadata.len(),
            limit: MAX_SHADER_BYTES,
        });
    }

    let mut file = File::open(path).map_err(|error| ShaderError::Io(error.to_string()))?;
    let opened = file
        .metadata()
        .map_err(|error| ShaderError::Io(error.to_string()))?;
    if !opened.is_file() {
        return Err(ShaderError::NotFile);
    }
    if opened.len() != metadata.len() {
        return Err(ShaderError::Io(
            "shader changed while it was being opened".to_string(),
        ));
    }
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|error| read_error(error, "shader signature"))?;

    let (format, dxbc, spirv) = match &magic {
        b"DXBC" => {
            file.seek(SeekFrom::Start(0))
                .map_err(|error| ShaderError::Io(error.to_string()))?;
            let mut header = [0u8; 32];
            file.read_exact(&mut header)
                .map_err(|error| read_error(error, "DXBC header"))?;
            let dxbc = parse_dxbc(&mut file, metadata.len(), &header)?;
            ("DXBC".to_string(), Some(dxbc), None)
        }
        [0x03, 0x02, 0x23, 0x07] => {
            file.seek(SeekFrom::Start(0))
                .map_err(|error| ShaderError::Io(error.to_string()))?;
            let mut header = [0u8; 20];
            file.read_exact(&mut header)
                .map_err(|error| read_error(error, "SPIR-V header"))?;
            let spirv = parse_spirv(metadata.len(), &header)?;
            ("SPIR-V".to_string(), None, Some(spirv))
        }
        _ => return Err(ShaderError::Unknown),
    };

    let sha256 = hash_open_file(&mut file, metadata.len())?;
    Ok(ShaderReport {
        path: path.display().to_string(),
        bytes: metadata.len(),
        sha256,
        format,
        dxbc,
        spirv,
    })
}

fn hash_open_file(file: &mut File, len: u64) -> Result<String, ShaderError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|error| ShaderError::Io(error.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut remaining = len;
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        let read = file
            .read(&mut buffer[..want])
            .map_err(|error| ShaderError::Io(error.to_string()))?;
        if read == 0 {
            return Err(ShaderError::Io(
                "shader changed while it was being hashed".to_string(),
            ));
        }
        hasher.update(&buffer[..read]);
        remaining -= read as u64;
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn read_error(error: io::Error, what: &'static str) -> ShaderError {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        ShaderError::Truncated(what)
    } else {
        ShaderError::Io(error.to_string())
    }
}

fn parse_dxbc(
    file: &mut File,
    file_len: u64,
    header: &[u8; 32],
) -> Result<DxbcReport, ShaderError> {
    let chunk_count = u32::from_le_bytes([header[28], header[29], header[30], header[31]]);
    let count = chunk_count as usize;
    if count > MAX_DXBC_CHUNKS {
        return Err(ShaderError::Malformed(format!(
            "DXBC chunk count {chunk_count} exceeds the safe limit"
        )));
    }
    let table_bytes = count
        .checked_mul(4)
        .ok_or_else(|| ShaderError::Malformed("DXBC chunk table is too large".to_string()))?;
    let table_end = 32_u64
        .checked_add(table_bytes as u64)
        .ok_or_else(|| ShaderError::Malformed("DXBC chunk table is too large".to_string()))?;
    let declared = u64::from(u32::from_le_bytes([
        header[24], header[25], header[26], header[27],
    ]));
    if declared < table_end || declared > file_len {
        return Err(ShaderError::Malformed(format!(
            "DXBC declared size {declared} does not cover its chunk table or fit the file"
        )));
    }

    let mut table = vec![0u8; table_bytes];
    file.read_exact(&mut table)
        .map_err(|error| read_error(error, "DXBC chunk table"))?;
    let mut chunks = Vec::with_capacity(count);
    let mut ranges = Vec::with_capacity(count);
    let mut has_dxil = false;
    for index in 0..count {
        let at = index * 4;
        let offset = u64::from(u32::from_le_bytes([
            table[at],
            table[at + 1],
            table[at + 2],
            table[at + 3],
        ]));
        if offset < table_end {
            return Err(ShaderError::Malformed(format!(
                "DXBC chunk {index} overlaps the chunk table"
            )));
        }
        let header_end = offset
            .checked_add(8)
            .ok_or_else(|| ShaderError::Malformed("DXBC chunk offset overflow".to_string()))?;
        if header_end > declared {
            return Err(ShaderError::Malformed(format!(
                "DXBC chunk {index} header extends past the declared size"
            )));
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| ShaderError::Io(error.to_string()))?;
        let mut chunk_header = [0u8; 8];
        file.read_exact(&mut chunk_header)
            .map_err(|error| read_error(error, "DXBC chunk header"))?;
        let fourcc = chunk_header[..4]
            .iter()
            .flat_map(|byte| byte.escape_ascii())
            .map(char::from)
            .collect::<String>();
        let bytes = u64::from(u32::from_le_bytes([
            chunk_header[4],
            chunk_header[5],
            chunk_header[6],
            chunk_header[7],
        ]));
        let end = header_end
            .checked_add(bytes)
            .ok_or_else(|| ShaderError::Malformed("DXBC chunk size overflow".to_string()))?;
        if end > declared {
            return Err(ShaderError::Malformed(format!(
                "DXBC chunk {index} extends past the declared size"
            )));
        }
        if chunk_header[..4] == *b"DXIL" {
            has_dxil = true;
        }
        ranges.push((offset, end));
        chunks.push(DxbcChunk {
            fourcc,
            offset,
            bytes,
        });
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(ShaderError::Malformed(
            "DXBC chunks overlap each other".to_string(),
        ));
    }
    Ok(DxbcReport {
        chunk_count,
        chunks,
        has_dxil,
    })
}

fn parse_spirv(file_len: u64, header: &[u8; 20]) -> Result<SpirvReport, ShaderError> {
    if file_len < 20 {
        return Err(ShaderError::Truncated("SPIR-V header"));
    }
    let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if version == 0 || version >> 16 == 0 || version & 0xff != 0 {
        return Err(ShaderError::Malformed(format!(
            "SPIR-V version word 0x{version:08x} is invalid"
        )));
    }
    let remaining = file_len - 20;
    if remaining == 0 {
        return Err(ShaderError::Malformed("SPIR-V body is empty".to_string()));
    }
    if remaining % 4 != 0 {
        return Err(ShaderError::Malformed(
            "SPIR-V body is not a whole number of 32-bit words".to_string(),
        ));
    }
    Ok(SpirvReport {
        version,
        generator: u32::from_le_bytes([header[8], header[9], header[10], header[11]]),
        bound: u32::from_le_bytes([header[12], header[13], header[14], header[15]]),
        schema: u32::from_le_bytes([header[16], header[17], header[18], header[19]]),
        instruction_words: remaining / 4,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn scratch(name: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("krypta-shaders-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn dxbc(payload: &[u8], fourcc: [u8; 4]) -> Vec<u8> {
        let chunk_offset = 36_u32;
        let mut bytes = vec![0u8; 32];
        bytes[..4].copy_from_slice(b"DXBC");
        bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
        bytes[24..28].copy_from_slice(&(44 + payload.len() as u32).to_le_bytes());
        bytes[28..32].copy_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&chunk_offset.to_le_bytes());
        bytes.extend_from_slice(&fourcc);
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn spirv(words: &[[u8; 4]]) -> Vec<u8> {
        let mut bytes = vec![0u8; 20];
        bytes[..4].copy_from_slice(&[0x03, 0x02, 0x23, 0x07]);
        bytes[4..8].copy_from_slice(&0x0001_0500_u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&7_u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&9_u32.to_le_bytes());
        bytes[16..20].copy_from_slice(&0_u32.to_le_bytes());
        for word in words {
            bytes.extend_from_slice(word);
        }
        bytes
    }

    fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut file = File::create(&path).unwrap();
        file.write_all(bytes).unwrap();
        path
    }

    #[test]
    fn inspects_a_dxbc_chunk_and_hashes_the_input() {
        let dir = scratch("dxbc");
        let bytes = dxbc(b"DXIL payload", *b"DXIL");
        let path = write_file(&dir, "shader.dxbc", &bytes);
        let before = fs::read(&path).unwrap();
        let report = inspect(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(report.format, "DXBC");
        assert_eq!(report.sha256, krypta_core::hash_bytes(&before));
        assert_eq!(report.bytes, bytes.len() as u64);
        let dxbc = report.dxbc.expect("DXBC report");
        assert_eq!(dxbc.chunk_count, 1);
        assert!(dxbc.has_dxil);
        assert_eq!(dxbc.chunks[0].fourcc, "DXIL");
        assert_eq!(dxbc.chunks[0].offset, 36);
        assert_eq!(dxbc.chunks[0].bytes, 12);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn inspects_a_spirv_header_and_word_count() {
        let dir = scratch("spirv");
        let bytes = spirv(&[[1, 0, 0, 0], [2, 0, 0, 0]]);
        let path = write_file(&dir, "shader.spv", &bytes);
        let report = inspect(&path).unwrap();
        assert_eq!(report.format, "SPIR-V");
        let spirv = report.spirv.expect("SPIR-V report");
        assert_eq!(spirv.version, 0x0001_0500);
        assert_eq!(spirv.generator, 7);
        assert_eq!(spirv.bound, 9);
        assert_eq!(spirv.schema, 0);
        assert_eq!(spirv.instruction_words, 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_truncation_bad_bounds_unknown_and_non_files() {
        let dir = scratch("refusals");

        let short = write_file(&dir, "short.dxbc", b"DXBC");
        assert!(matches!(inspect(&short), Err(ShaderError::Truncated(_))));

        let mut bad_size_field = dxbc(b"x", *b"DATA");
        bad_size_field[24..28].copy_from_slice(&0_u32.to_le_bytes());
        let bad_size_field = write_file(&dir, "bad-size-field.dxbc", &bad_size_field);
        assert!(matches!(
            inspect(&bad_size_field),
            Err(ShaderError::Malformed(_))
        ));

        let mut overlap = vec![0u8; 32];
        overlap[..4].copy_from_slice(b"DXBC");
        overlap[20..24].copy_from_slice(&1_u32.to_le_bytes());
        overlap[24..28].copy_from_slice(&49_u32.to_le_bytes());
        overlap[28..32].copy_from_slice(&2_u32.to_le_bytes());
        overlap.extend_from_slice(&40_u32.to_le_bytes());
        overlap.extend_from_slice(&40_u32.to_le_bytes());
        overlap.extend_from_slice(b"DATA");
        overlap.extend_from_slice(&1_u32.to_le_bytes());
        overlap.extend_from_slice(b"x");
        let overlap = write_file(&dir, "overlap.dxbc", &overlap);
        assert!(matches!(inspect(&overlap), Err(ShaderError::Malformed(_))));

        let mut bad_table = dxbc(b"x", *b"DATA");
        bad_table[28..32].copy_from_slice(&2_u32.to_le_bytes());
        let bad_table = write_file(&dir, "bad-table.dxbc", &bad_table);
        assert!(matches!(
            inspect(&bad_table),
            Err(ShaderError::Malformed(_))
        ));

        let mut bad_size = dxbc(b"x", *b"DATA");
        bad_size[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        let bad_size = write_file(&dir, "bad-size.dxbc", &bad_size);
        assert!(matches!(inspect(&bad_size), Err(ShaderError::Malformed(_))));

        let mut zero_version = spirv(&[[1, 0, 0, 0]]);
        zero_version[4..8].copy_from_slice(&0_u32.to_le_bytes());
        let zero_version = write_file(&dir, "zero-version.spv", &zero_version);
        assert!(matches!(
            inspect(&zero_version),
            Err(ShaderError::Malformed(_))
        ));

        let empty_body = write_file(&dir, "empty-body.spv", &spirv(&[]));
        assert!(matches!(
            inspect(&empty_body),
            Err(ShaderError::Malformed(_))
        ));

        let unknown = write_file(&dir, "unknown.bin", b"NOPE this is not a shader");
        assert!(matches!(inspect(&unknown), Err(ShaderError::Unknown)));

        assert!(matches!(inspect(&dir), Err(ShaderError::NotFile)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_a_file_over_the_size_limit_without_reading_it() {
        let dir = scratch("too-large");
        let path = dir.join("large.spv");
        let file = File::create(&path).unwrap();
        file.set_len(MAX_SHADER_BYTES + 1).unwrap();
        drop(file);
        let error = inspect(&path).unwrap_err();
        assert!(matches!(error, ShaderError::TooLarge { .. }));
        assert!(error.to_string().contains("limited"));
        fs::remove_dir_all(dir).unwrap();
    }
}
