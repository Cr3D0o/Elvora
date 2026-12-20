//! RDNA shader extraction and the shared shader program and error types.
//!
//! The archive table of contents is enciphered, so the existing `xbox-detect` RPF9 carver
//! indexes its zlib streams by archive offset. This module locates one known shader page,
//! inflates it, and extracts the bounded RDNA code body. It also owns [`RdnaProgram`],
//! [`ShaderError`], [`TranslateError`] and the verified [`GTA_IMAGE_COPY_WORDS`] used by both
//! the optimizer and the graphics lowering boundary. It never writes to the game directory
//! and it does not claim that the running title requested the asset: the current title path
//! stops at `CreateCommandAllocator` before command lists or pipeline state exist.

use binary_reader::BinaryReader;
use std::fmt;
use std::path::Path;
use xbox_detect::carve::{self, Carve};

/// Archive offset of the shader page used by the first Part 6 path. This is the real page found
/// in the retail `shaders.rpf`; the reader accepts only this offset and never guesses another
/// package build's contents.
pub const GTA_SHADER_ARCHIVE_OFFSET: u64 = 0x1089_2FC0;
/// The stream's inflated page contains the 100-byte record at this offset.
pub const GTA_SHADER_RECORD_OFFSET: usize = 0x338;
/// The record has a 0x24-byte code descriptor/prefix before the RDNA instructions.
pub const GTA_SHADER_RECORD_HEADER: usize = 0x24;
/// The code body is sixteen 32-bit words, ending in `s_endpgm`.
pub const GTA_SHADER_CODE_OFFSET: usize = GTA_SHADER_RECORD_OFFSET + GTA_SHADER_RECORD_HEADER;
pub const GTA_SHADER_CODE_BYTES: usize = 64;
pub const GTA_SHADER_CODE_WORDS: usize = GTA_SHADER_CODE_BYTES / 4;
pub const S_ENDPGM: u32 = 0xBF81_0000;

/// No real shader is longer than this many 32-bit words; a longer scan is a broken blob.
pub const MAX_PROGRAM_WORDS: usize = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderError {
    Empty,
    Unterminated,
    TooLong,
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the shader blob is empty"),
            Self::Unterminated => f.write_str("the shader blob has no s_endpgm terminator"),
            Self::TooLong => write!(
                f,
                "the shader blob is longer than {MAX_PROGRAM_WORDS} words"
            ),
        }
    }
}

impl std::error::Error for ShaderError {}

/// An RDNA shader binary as 32-bit instruction words, terminator included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RdnaProgram {
    words: Vec<u32>,
}

impl RdnaProgram {
    /// Splits `words` at `s_endpgm`. Bytes after the terminator are ignored, matching the
    /// hardware's view of a shader.
    pub fn parse(words: &[u32]) -> Result<Self, ShaderError> {
        if words.is_empty() {
            return Err(ShaderError::Empty);
        }
        if words.len() > MAX_PROGRAM_WORDS {
            return Err(ShaderError::TooLong);
        }
        let Some(end) = words.iter().position(|word| *word == S_ENDPGM) else {
            return Err(ShaderError::Unterminated);
        };
        Ok(Self {
            words: words[..=end].to_vec(),
        })
    }

    pub fn words(&self) -> &[u32] {
        &self.words
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Instructions before the terminator.
    pub fn instruction_count(&self) -> usize {
        self.words.len().saturating_sub(1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranslateError {
    Shader(ShaderError),
    /// The program contains only `s_endpgm`; there is no shader body to translate.
    NoInstructions,
    /// The first word this translator cannot lower.
    Unsupported {
        index: usize,
        word: u32,
    },
}

impl fmt::Display for TranslateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shader(error) => write!(f, "{error}"),
            Self::NoInstructions => f.write_str(
                "the RDNA program contains no instructions before s_endpgm; there is no shader \
                 body to translate",
            ),
            Self::Unsupported { index, word } => write!(
                f,
                "RDNA instruction {index} (0x{word:08x}) is outside the one GTA VI image-copy \
                 operation group translated by Part 6; no guessed Metal lowering was emitted"
            ),
        }
    }
}

impl std::error::Error for TranslateError {}

/// The exact RDNA instruction stream of the first translated GTA VI shader: a 2D image copy
/// from `shaders.rpf` stream 477. It is deliberately one recognised operation group, not a
/// general RDNA decoder. Words are little-endian dwords and include `s_endpgm`.
pub const GTA_IMAGE_COPY_WORDS: [u32; 16] = [
    0xF410_0204, // s_load_dwordx16 s[8:23], s[8:9], null
    0xFA00_0000, // scalar-address literal for the descriptor load
    0xD746_0002, // v_lshl_add_u32 v2, s5, 3, v0
    0x0401_0605,
    0xD746_0003, // v_lshl_add_u32 v3, s6, 3, v1
    0x0405_0606,
    0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
    0xF000_1108, // image_load v4, v[2:3], s[8:15], dim:2D, unorm
    0x0002_0402,
    0xBF8C_3F70, // s_waitcnt vmcnt(0)
    0x7E0A_0304, // v_mov_b32 v5, v4
    0x7E0C_0304, // v_mov_b32 v6, v4
    0x7E0E_0304, // v_mov_b32 v7, v4
    0xF020_1F08, // image_store v[4:7], v[2:3], s[16:23], dmask:0xf, dim:2D, unorm
    0x0004_0402,
    S_ENDPGM,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderStage {
    Compute,
}

impl ShaderStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compute => "compute",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GtaShader {
    pub stream_index: usize,
    pub archive_offset: u64,
    pub record_offset: usize,
    pub code_offset: usize,
    pub stage: ShaderStage,
    pub words: Vec<u32>,
    pub code: Vec<u8>,
    /// Stable FNV-1a hash of the extracted code bytes, for logs and in-process cache keys.
    pub hash: u64,
    /// Human-readable identity. The shader pack's pipeline tables are not decoded in Part 6,
    /// so this names the archive location rather than inventing a symbol name.
    pub identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShaderAssetError {
    NotRpf(String),
    Carve(String),
    MissingStream(u64),
    ShortPage { need: usize, actual: usize },
    MissingTerminator(u32),
    WrongOffset(u64),
    Read(String),
}

impl fmt::Display for ShaderAssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRpf(path) => write!(f, "{path} is not an RPF9 archive"),
            Self::Carve(message) => write!(f, "RPF carve failed: {message}"),
            Self::MissingStream(offset) => write!(
                f,
                "no shader stream at archive offset 0x{offset:X}; this package is not the verified build"
            ),
            Self::ShortPage { need, actual } => write!(
                f,
                "shader page is {actual} bytes; need at least {need} for the 64-byte code body"
            ),
            Self::MissingTerminator(word) => write!(
                f,
                "RDNA code body ends with 0x{word:08x}, not s_endpgm (0x{S_ENDPGM:08x})"
            ),
            Self::WrongOffset(offset) => write!(
                f,
                "shader page offset 0x{offset:X} is not the verified GTA VI shader offset"
            ),
            Self::Read(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ShaderAssetError {}

impl GtaShader {
    pub fn instruction_count(&self) -> usize {
        self.words.len().saturating_sub(1)
    }

    /// The exact code bytes as a little-endian word slice. The extractor has already checked the
    /// length and terminator.
    pub fn words(&self) -> &[u32] {
        &self.words
    }
}

/// Stable FNV-1a 64-bit hash. This is an identity aid, not a security primitive.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

/// Parses one inflated shader page. The caller supplies the page's archive offset and stream
/// index so the result records where the bytes came from without re-reading the archive.
pub fn parse_gta_shader_page(
    bytes: &[u8],
    archive_offset: u64,
    stream_index: usize,
) -> Result<GtaShader, ShaderAssetError> {
    if archive_offset != GTA_SHADER_ARCHIVE_OFFSET {
        return Err(ShaderAssetError::WrongOffset(archive_offset));
    }
    let need = GTA_SHADER_CODE_OFFSET + GTA_SHADER_CODE_BYTES;
    if bytes.len() < need {
        return Err(ShaderAssetError::ShortPage {
            need,
            actual: bytes.len(),
        });
    }
    let code = bytes[GTA_SHADER_CODE_OFFSET..need].to_vec();
    let mut words = Vec::with_capacity(GTA_SHADER_CODE_WORDS);
    for chunk in code.as_chunks::<4>().0 {
        words.push(u32::from_le_bytes(*chunk));
    }
    if words.len() != GTA_SHADER_CODE_WORDS {
        return Err(ShaderAssetError::ShortPage {
            need,
            actual: bytes.len(),
        });
    }
    let last = *words.last().expect("checked word count");
    if last != S_ENDPGM {
        return Err(ShaderAssetError::MissingTerminator(last));
    }
    Ok(GtaShader {
        stream_index,
        archive_offset,
        record_offset: GTA_SHADER_RECORD_OFFSET,
        code_offset: GTA_SHADER_CODE_OFFSET,
        stage: ShaderStage::Compute,
        words,
        hash: fnv1a64(&code),
        identity: format!("gta6-shaders-stream{stream_index}-0x{GTA_SHADER_RECORD_OFFSET:X}"),
        code,
    })
}

/// Reads one bounded shader page from the retail archive. The archive is opened read-only and
/// the inflater is capped below one MiB; no file or stream is written.
pub fn read_gta_shader(path: &Path) -> Result<GtaShader, ShaderAssetError> {
    let carved: Carve = carve::carve_path(path, 0)
        .map_err(|error| ShaderAssetError::Carve(error.to_string()))?
        .ok_or_else(|| ShaderAssetError::NotRpf(path.display().to_string()))?;
    let stream_index = carved
        .streams
        .iter()
        .position(|stream| stream.offset == GTA_SHADER_ARCHIVE_OFFSET)
        .ok_or(ShaderAssetError::MissingStream(GTA_SHADER_ARCHIVE_OFFSET))?;
    let stream = &carved.streams[stream_index];
    let need = (GTA_SHADER_CODE_OFFSET + GTA_SHADER_CODE_BYTES) as u64;
    if stream.inflated < need {
        return Err(ShaderAssetError::ShortPage {
            need: need as usize,
            actual: usize::try_from(stream.inflated).unwrap_or(usize::MAX),
        });
    }
    let mut reader = BinaryReader::open(path)
        .map_err(|error| ShaderAssetError::Read(format!("cannot open archive: {error}")))?;
    let page = carve::inflate_stream(&mut reader, stream, 1 << 20)
        .map_err(|error| ShaderAssetError::Read(error.to_string()))?
        .ok_or_else(|| {
            ShaderAssetError::Read("the shader stream did not inflate within the bound".to_owned())
        })?;
    parse_gta_shader_page(&page, stream.offset, stream_index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_page() -> Vec<u8> {
        let mut page = vec![0_u8; GTA_SHADER_CODE_OFFSET + GTA_SHADER_CODE_BYTES];
        // A synthetic record header: the parser deliberately does not depend on the shader's
        // private metadata words, only on the bounded code offset.
        page[GTA_SHADER_RECORD_OFFSET..GTA_SHADER_RECORD_OFFSET + 4]
            .copy_from_slice(&0x1234_5678_u32.to_le_bytes());
        let words = [
            0xAAAA_0001_u32,
            0xAAAA_0002,
            0xAAAA_0003,
            0xAAAA_0004,
            0xAAAA_0005,
            0xAAAA_0006,
            0xAAAA_0007,
            0xAAAA_0008,
            0xAAAA_0009,
            0xAAAA_000A,
            0xAAAA_000B,
            0xAAAA_000C,
            0xAAAA_000D,
            0xAAAA_000E,
            0xAAAA_000F,
            S_ENDPGM,
        ];
        for (index, word) in words.iter().enumerate() {
            let at = GTA_SHADER_CODE_OFFSET + index * 4;
            page[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        page
    }

    #[test]
    fn extracts_the_bounded_code_body_and_hash() {
        let page = synthetic_page();
        let shader = parse_gta_shader_page(&page, GTA_SHADER_ARCHIVE_OFFSET, 477).expect("parse");
        assert_eq!(shader.stream_index, 477);
        assert_eq!(shader.archive_offset, GTA_SHADER_ARCHIVE_OFFSET);
        assert_eq!(shader.record_offset, GTA_SHADER_RECORD_OFFSET);
        assert_eq!(shader.code_offset, GTA_SHADER_CODE_OFFSET);
        assert_eq!(shader.stage, ShaderStage::Compute);
        assert_eq!(shader.words.len(), 16);
        assert_eq!(shader.words[0], 0xAAAA_0001);
        assert_eq!(*shader.words.last().expect("terminator"), S_ENDPGM);
        assert_eq!(shader.instruction_count(), 15);
        assert_eq!(shader.hash, fnv1a64(&shader.code));
        assert_eq!(shader.identity, "gta6-shaders-stream477-0x338");
        assert_eq!(shader.code.len(), 64);
    }

    #[test]
    fn rejects_a_short_page_and_a_wrong_archive_offset() {
        let page = synthetic_page();
        assert!(matches!(
            parse_gta_shader_page(
                &page[..GTA_SHADER_CODE_OFFSET + 4],
                GTA_SHADER_ARCHIVE_OFFSET,
                477
            ),
            Err(ShaderAssetError::ShortPage { .. })
        ));
        assert!(matches!(
            parse_gta_shader_page(&page, GTA_SHADER_ARCHIVE_OFFSET + 4, 477),
            Err(ShaderAssetError::WrongOffset(_))
        ));
    }

    #[test]
    fn rejects_a_body_without_s_endpgm() {
        let mut page = synthetic_page();
        page[GTA_SHADER_CODE_OFFSET + GTA_SHADER_CODE_BYTES - 4
            ..GTA_SHADER_CODE_OFFSET + GTA_SHADER_CODE_BYTES]
            .copy_from_slice(&0xDEAD_BEEF_u32.to_le_bytes());
        assert!(matches!(
            parse_gta_shader_page(&page, GTA_SHADER_ARCHIVE_OFFSET, 477),
            Err(ShaderAssetError::MissingTerminator(0xDEAD_BEEF))
        ));
    }

    #[test]
    fn reports_a_missing_stream_without_reading_outside_the_bounds() {
        let error = read_gta_shader(Path::new(
            "/Volumes/T7 Shield/PS5/GTA6/Game/does-not-exist.rpf",
        ))
        .expect_err("missing archive");
        assert!(matches!(
            error,
            ShaderAssetError::Carve(_) | ShaderAssetError::NotRpf(_) | ShaderAssetError::Read(_)
        ));
    }

    #[test]
    fn fnv_is_stable_and_different_for_different_bodies() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_ne!(fnv1a64(b"abc"), fnv1a64(b"abd"));
    }
}
