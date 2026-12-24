//! Native GFX10 shader containers carried in the `DXIL` part of a console DXBC blob.
//!
//! The console compiler keeps the real GPU program inside the DXBC container instead of DXIL
//! bitcode: `DXBC` container -> `DXIL` part -> `XDAT` blob index -> kind 0x0d `XBCH` (zlib) ->
//! `FSSM` payload with one record per hardware stage. The layout below is taken from the
//! clean-room WinMac-16GB reference (`winmac-shader`); this module decodes and validates a
//! container and keeps each stage's GFX10 code words, root layout and used-resource tables. It
//! does not translate or execute the instructions: a decoded program is the input a later
//! Metal lowering needs.
//!
//! Facts used (offsets are relative to the structure named on the left):
//!
//! ```text
//! DXBC container  "DXBC", total size at +0x18, chunk count at +0x1c, chunk offsets at +0x20;
//!                 each chunk is FourCC, u32 size, body. The "DXIL" chunk holds the part.
//! DXIL part       "XDAT" at +0x18: u32 entry count (at most 64), u32, then 12-byte entries
//!                 (u32 kind, u32 offset, u32 size; offsets relative to the part). An index
//!                 that is not "XDAT" (or no "DXIL" chunk) means the blob carries no native
//!                 program. "FSPX" parts are not decoded.
//! XDAT kind 0x0d  "XBCH" u32 version 3, u64 packed size, u64 unpacked size, zlib stream.
//! Unpacked        "FSSM" u32 version 0x101, u64 payload size, payload.
//! FSSM payload    u64 slot count (6), u64 record offsets at +0x08 (LS, HS, ES, GS, VS, PS)
//!                 and +0x48 (MS), +0x60 (CS); 0xdeadbeef_deadbeef marks an absent stage.
//! Record (0x54 B) u64 code offset, u64 code size (payload-relative), u32 flags at +0x14
//!                 (bit 5 wave32), u64 root layout table at +0x28, u64 used-resource table at
//!                 +0x30, u32 layout count at +0x38, u32 used count at +0x3c, u32 LDS bytes
//!                 at +0x4c, u32 register counts at +0x50 (bits 0..10 VGPRs, bits 20..28
//!                 SGPRs). Stage data follows the record.
//! Layout entry    u32 root type, u32 table offset (dwords), u32 user SGPRs, u32 base
//! (20 B)          register, u8 first user-data dword, u8 root slot, u16.
//! Used entry      u8 resource type, u8 root type, u16, u32 table offset (dwords), u32 lower
//! (20 B)          bound, u32 stride, u8 descriptor dwords, u8 first user-data dword, u8 root
//!                 slot, u8.
//! Stage data      VS: inputs (5 B) at +0x24 with count at +0xc4, outputs (6 B) at +0xc8 with
//!                 count at +0x188; PS: inputs (8 B) at +0x24 with count at +0x124,
//!                 SPI_PS_INPUT_ADDR at +0x134, DB_SHADER_CONTROL at +0x138, export patch size
//!                 at +0x148 (at most 10 dwords), 8 MRT patch slots of 404 B at +0x14c (u32
//!                 code offset in dwords, u32::MAX when unused, then ten 10-dword format
//!                 variants; the tenth holds the raw 32-bit export); CS: COMPUTE_PGM_RSRC2 at
//!                 +0x24, thread-group size at +0x28; MS: outputs as VS.
//! ```
//!
//! Unknown XBCH/FSSM versions and malformed sizes are errors, so a format change shows up as a
//! counted decode failure instead of a silently missing program. Graphics code ends in an
//! `s_endpgm` family SOPP word (`s_endpgm`, `s_endpgm_saved`, `s_endpgm_ordered_ps_done`); the
//! word index is recorded when present, and trailing `s_code_end` padding stays in the code.

use flate2::{Decompress, FlushDecompress, Status};

const XDAT_OFFSET: usize = 0x18;
const MAX_XDAT_ENTRIES: usize = 64;
const KIND_NATIVE: u32 = 0x0d;
const XBCH_VERSION: u32 = 3;
const XBCH_HEADER: usize = 0x18;
const FSSM_VERSION: u32 = 0x101;
const FSSM_HEADER: usize = 0x10;
const GRAPHICS_SLOT_COUNT: u64 = 6;
const ABSENT: u64 = 0xdead_beef_dead_beef;
const RECORD_BYTES: usize = 0x54;
const RECORD_FLAGS: usize = 0x14;
const FLAG_WAVE32: u32 = 1 << 5;
const RECORD_LAYOUT: usize = 0x28;
const RECORD_USED: usize = 0x30;
const RECORD_LAYOUT_COUNT: usize = 0x38;
const RECORD_USED_COUNT: usize = 0x3c;
const RECORD_LDS: usize = 0x4c;
const RECORD_REGS: usize = 0x50;
const ENTRY_BYTES: usize = 20;
const MAX_TABLE_ENTRIES: u32 = 4096;
const MAX_SEMANTICS: u32 = 32;
const MAX_UNPACKED: u64 = 1 << 20;
const MAX_CODE_WORDS: u64 = 1 << 16;
const VS_INPUTS: usize = 0x24;
const VS_INPUT_BYTES: usize = 5;
const VS_INPUT_COUNT: usize = 0xc4;
const VS_OUTPUTS: usize = 0xc8;
const VS_OUTPUT_BYTES: usize = 6;
const VS_OUTPUT_COUNT: usize = 0x188;
const PS_INPUTS: usize = 0x24;
const PS_INPUT_BYTES: usize = 8;
const PS_INPUT_COUNT: usize = 0x124;
const PS_INPUT_ADDR: usize = 0x134;
const PS_DB_SHADER_CONTROL: usize = 0x138;
const PS_PATCH_SIZE: usize = 0x148;
const PS_PATCHES: usize = 0x14c;
const PATCH_SLOT_DWORDS: u32 = 10;
const PATCH_VARIANTS: usize = 10;
const PATCH_FULL: usize = 9;
const PATCH_BYTES: usize = 4 + PATCH_VARIANTS * (PATCH_SLOT_DWORDS as usize) * 4;
const MRTS: usize = 8;
const CS_RSRC2: usize = 0x24;
const CS_THREADS: usize = 0x28;
/// The high halves of `s_endpgm`, `s_endpgm_saved` and `s_endpgm_ordered_ps_done` (SOPP).
const ENDPGM_HIGH: [u32; 3] = [0xbf81_0000, 0xbf9b_0000, 0xbf9e_0000];

const SLOTS: [(NativeStageKind, usize); 8] = [
    (NativeStageKind::Ls, 0x08),
    (NativeStageKind::Hs, 0x10),
    (NativeStageKind::Es, 0x18),
    (NativeStageKind::Gs, 0x20),
    (NativeStageKind::Vs, 0x28),
    (NativeStageKind::Ps, 0x30),
    (NativeStageKind::Ms, 0x48),
    (NativeStageKind::Cs, 0x60),
];

/// One hardware stage slot of an `FSSM` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NativeStageKind {
    Ls,
    Hs,
    Es,
    Gs,
    Vs,
    Ps,
    Ms,
    Cs,
}

impl NativeStageKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ls => "LS",
            Self::Hs => "HS",
            Self::Es => "ES",
            Self::Gs => "GS",
            Self::Vs => "VS",
            Self::Ps => "PS",
            Self::Ms => "MS",
            Self::Cs => "CS",
        }
    }
}

/// One root parameter (or table range) and the user SGPRs that hold it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeRootParam {
    /// 0 constants, 1 descriptor (64-bit address), 3 table (32-bit descriptor range address),
    /// 4 immediate sampler, 5 resource heap, 6 sampler heap, other unknown.
    pub(crate) root_type: u32,
    pub(crate) table_offset_dwords: u32,
    pub(crate) user_sgprs: u32,
    pub(crate) base_register: u32,
    pub(crate) user_data_dword: u8,
    pub(crate) root_slot: u8,
}

/// One descriptor range the native program reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeUsedResource {
    /// 0 SRV, 1 sampler, 2 CBV, 3 UAV, other unknown.
    pub(crate) resource_type: u8,
    pub(crate) root_type: u8,
    pub(crate) table_offset_dwords: u32,
    pub(crate) lower_bound: u32,
    pub(crate) stride: u32,
    pub(crate) descriptor_dwords: u8,
    pub(crate) user_data_dword: u8,
    pub(crate) root_slot: u8,
}

/// One decoded hardware stage: its GFX10 instruction words and the tables that bind them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeStage {
    pub(crate) stage: NativeStageKind,
    /// The stage's GFX10 code words, in order, including any trailing `s_code_end` padding.
    pub(crate) code: Vec<u32>,
    /// Word index of the first `s_endpgm` family instruction, when the code holds one.
    pub(crate) endpgm_word: Option<u32>,
    pub(crate) wave32: bool,
    pub(crate) vgprs: u32,
    pub(crate) sgprs: u32,
    pub(crate) lds_bytes: u32,
    pub(crate) root_params: Vec<NativeRootParam>,
    pub(crate) used_resources: Vec<NativeUsedResource>,
    /// VS: vertex input rows; PS: interpolated input rows; other stages: zero.
    pub(crate) inputs: u32,
    /// VS and MS: exported output rows; other stages: zero.
    pub(crate) outputs: u32,
    /// PS: MRT export patches present in the code; other stages: zero.
    pub(crate) export_patches: u32,
    /// Raw stage data that follows the 0x54-byte stage record: VS/MS semantic rows, PS input
    /// rows plus `SPI_PS_INPUT_ADDR`, `DB_SHADER_CONTROL` and the export patch table, or CS
    /// resource and thread settings. Lowering reads semantic rows and patch code offsets here.
    pub(crate) stage_data: Vec<u8>,
}

/// The native stages decoded from one shader container, shared by pipeline states that carry the
/// same program bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NativeProgram {
    pub(crate) stages: Vec<NativeStage>,
}

impl NativeProgram {
    pub(crate) fn from_stages(stages: Vec<NativeStage>) -> Self {
        Self { stages }
    }

    /// A content fingerprint used to share one decoded program between pipeline states. Equal
    /// programs give equal fingerprints; callers still compare the stages so a collision can
    /// never merge two different programs.
    pub(crate) fn fingerprint(&self) -> u64 {
        let mut bytes = Vec::new();
        for stage in &self.stages {
            bytes.extend_from_slice(stage.stage.label().as_bytes());
            bytes.push(u8::from(stage.wave32));
            for value in [
                stage.vgprs,
                stage.sgprs,
                stage.lds_bytes,
                stage.root_params.len() as u32,
                stage.used_resources.len() as u32,
                stage.inputs,
                stage.outputs,
                stage.export_patches,
                stage.code.len() as u32,
            ] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            for param in &stage.root_params {
                for value in [
                    param.root_type,
                    param.table_offset_dwords,
                    param.user_sgprs,
                    param.base_register,
                ] {
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
                bytes.extend_from_slice(&[param.user_data_dword, param.root_slot]);
            }
            for resource in &stage.used_resources {
                bytes.extend_from_slice(&[
                    resource.resource_type,
                    resource.root_type,
                    resource.descriptor_dwords,
                    resource.user_data_dword,
                    resource.root_slot,
                    0,
                ]);
                for value in [
                    resource.table_offset_dwords,
                    resource.lower_bound,
                    resource.stride,
                ] {
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
            }
            for word in &stage.code {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            bytes.extend_from_slice(&stage.stage_data);
        }
        crate::shader::fnv1a64(&bytes)
    }
}

/// Decodes every native stage program in a console DXBC shader blob.
///
/// Returns an empty list for a container that carries no `DXIL` part or no `XDAT` index (for
/// example a PC-layout blob). Errors are explicit so the caller can count and report them.
pub(crate) fn decode_native_stages(blob: &[u8]) -> Result<Vec<NativeStage>, String> {
    let Some(part) = dxil_part(blob)? else {
        return Ok(Vec::new());
    };
    let mut stages = Vec::new();
    for native in native_entries(part)? {
        let unpacked = unpack_xbch(native)?;
        stages.extend(parse_fssm(&unpacked)?);
    }
    Ok(stages)
}

fn dxil_part(blob: &[u8]) -> Result<Option<&[u8]>, String> {
    if blob.len() < 32 || &blob[0..4] != b"DXBC" {
        return Err("shader blob is not a DXBC container".to_owned());
    }
    let total = le32(blob, 0x18)? as usize;
    let chunks = le32(blob, 0x1c)? as usize;
    if total > blob.len() {
        return Err("DXBC container is truncated".to_owned());
    }
    if chunks > 16 || 0x20 + chunks.saturating_mul(4) > total {
        return Err("DXBC chunk table is out of bounds".to_owned());
    }
    let mut part = None;
    for index in 0..chunks {
        let at = le32(blob, 0x20 + index * 4)? as usize;
        let Some(header_end) = at.checked_add(8).filter(|end| *end <= total) else {
            return Err("DXBC chunk header is out of bounds".to_owned());
        };
        let size = le32(blob, at + 4)? as usize;
        let Some(body_end) = header_end.checked_add(size).filter(|end| *end <= total) else {
            return Err("DXBC chunk body is out of bounds".to_owned());
        };
        if &blob[at..at + 4] == b"DXIL" {
            part = Some(&blob[header_end..body_end]);
        }
    }
    Ok(part)
}

fn native_entries(part: &[u8]) -> Result<Vec<&[u8]>, String> {
    if part.starts_with(b"FSPX") {
        return Err("FSPX native programs are not decoded".to_owned());
    }
    if part.get(XDAT_OFFSET..XDAT_OFFSET + 4) != Some(b"XDAT") {
        return Ok(Vec::new());
    }
    let count = le32(part, XDAT_OFFSET + 4)? as usize;
    if count > MAX_XDAT_ENTRIES {
        return Err("implausible XDAT entry count".to_owned());
    }
    let mut entries = Vec::new();
    for index in 0..count {
        let at = XDAT_OFFSET + 12 + index * 12;
        if le32(part, at)? != KIND_NATIVE {
            continue;
        }
        let offset = u64::from(le32(part, at + 4)?);
        let size = u64::from(le32(part, at + 8)?);
        let Some(blob) = slice(part, offset, size) else {
            return Err("XDAT native entry is out of bounds".to_owned());
        };
        entries.push(blob);
    }
    Ok(entries)
}

fn unpack_xbch(blob: &[u8]) -> Result<Vec<u8>, String> {
    if blob.len() < XBCH_HEADER || &blob[0..4] != b"XBCH" {
        return Err("native blob lacks XBCH magic".to_owned());
    }
    if le32(blob, 4)? != XBCH_VERSION {
        return Err("unknown XBCH version".to_owned());
    }
    let packed = le64(blob, 8)?;
    let unpacked = le64(blob, 16)?;
    if unpacked == 0 || unpacked > MAX_UNPACKED {
        return Err("implausible XBCH unpacked size".to_owned());
    }
    let packed_len = usize::try_from(packed).map_err(|_| "XBCH packed size is too large")?;
    let Some(stream_end) = XBCH_HEADER.checked_add(packed_len) else {
        return Err("XBCH packed size overflows".to_owned());
    };
    let Some(stream) = blob.get(XBCH_HEADER..stream_end) else {
        return Err("XBCH stream is out of bounds".to_owned());
    };
    let unpacked_len = usize::try_from(unpacked).map_err(|_| "XBCH unpacked size is too large")?;
    // One spare byte lets the inflater reach the end-of-stream marker when the payload fills
    // its stated size exactly.
    let mut output = vec![0_u8; unpacked_len + 1];
    let mut decompressor = Decompress::new(true);
    let status = decompressor
        .decompress(stream, &mut output, FlushDecompress::Finish)
        .map_err(|_| "XBCH stream is not valid zlib data".to_owned())?;
    if status != Status::StreamEnd
        || decompressor.total_out() != unpacked
        || decompressor.total_in() != packed
    {
        return Err("XBCH stream does not inflate to its stated size".to_owned());
    }
    output.truncate(unpacked_len);
    Ok(output)
}

fn parse_fssm(fssm: &[u8]) -> Result<Vec<NativeStage>, String> {
    if fssm.len() < FSSM_HEADER || &fssm[0..4] != b"FSSM" {
        return Err("native blob lacks FSSM magic".to_owned());
    }
    if le32(fssm, 4)? != FSSM_VERSION {
        return Err("unknown FSSM version".to_owned());
    }
    let payload = &fssm[FSSM_HEADER..];
    if le64(fssm, 8)? != payload.len() as u64 {
        return Err("FSSM payload size disagrees".to_owned());
    }
    if le64(payload, 0)? != GRAPHICS_SLOT_COUNT {
        return Err("unexpected FSSM slot count".to_owned());
    }
    let mut stages = Vec::new();
    for (stage, slot_at) in SLOTS {
        let start = le64(payload, slot_at)?;
        if start == ABSENT {
            continue;
        }
        stages.push(parse_stage(payload, stage, start)?);
    }
    Ok(stages)
}

fn parse_stage(payload: &[u8], stage: NativeStageKind, start: u64) -> Result<NativeStage, String> {
    let start = usize::try_from(start).map_err(|_| "FSSM stage record is out of bounds")?;
    let Some(record_end) = start
        .checked_add(RECORD_BYTES)
        .filter(|end| *end <= payload.len())
    else {
        return Err("FSSM stage record is out of bounds".to_owned());
    };
    let record = &payload[start..record_end];
    let code_offset = le64(record, 0)?;
    let code_size = le64(record, 8)?;
    if code_size == 0 || !code_size.is_multiple_of(4) || code_size / 4 > MAX_CODE_WORDS {
        return Err("native shader code size is invalid".to_owned());
    }
    let Some(code_bytes) = slice(payload, code_offset, code_size) else {
        return Err("native shader code is out of bounds".to_owned());
    };
    let code: Vec<u32> = code_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect();
    let endpgm_word = code
        .iter()
        .position(|word| ENDPGM_HIGH.contains(&(word & 0xffff_0000)))
        .map(|index| index as u32);
    let flags = le32(record, RECORD_FLAGS)?;
    let registers = le32(record, RECORD_REGS)?;
    let vgprs = registers & 0x3ff;
    if vgprs > 256 {
        return Err("implausible VGPR count".to_owned());
    }
    let sgprs = (registers >> 20) & 0xff;
    let lds_bytes = le32(record, RECORD_LDS)?;
    let layout_count = le32(record, RECORD_LAYOUT_COUNT)?;
    let used_count = le32(record, RECORD_USED_COUNT)?;
    let layout_data = table(payload, record, RECORD_LAYOUT, layout_count)?;
    let used_data = table(payload, record, RECORD_USED, used_count)?;
    let root_params = layout_data
        .as_chunks::<{ ENTRY_BYTES }>()
        .0
        .iter()
        .map(|entry| NativeRootParam {
            root_type: le32(entry, 0).expect("entry in bounds"),
            table_offset_dwords: le32(entry, 4).expect("entry in bounds"),
            user_sgprs: le32(entry, 8).expect("entry in bounds"),
            base_register: le32(entry, 12).expect("entry in bounds"),
            user_data_dword: entry[16],
            root_slot: entry[17],
        })
        .collect();
    let used_resources = used_data
        .as_chunks::<{ ENTRY_BYTES }>()
        .0
        .iter()
        .map(|entry| NativeUsedResource {
            resource_type: entry[0],
            root_type: entry[1],
            table_offset_dwords: le32(entry, 4).expect("entry in bounds"),
            lower_bound: le32(entry, 8).expect("entry in bounds"),
            stride: le32(entry, 12).expect("entry in bounds"),
            descriptor_dwords: entry[16],
            user_data_dword: entry[17],
            root_slot: entry[18],
        })
        .collect();
    let stage_data = &payload[record_end..];
    let (inputs, outputs, export_patches) = match stage {
        NativeStageKind::Vs => {
            let inputs = count_at(stage_data, VS_INPUT_COUNT)?;
            semantics(stage_data, VS_INPUTS, VS_INPUT_BYTES, inputs)?;
            let outputs = count_at(stage_data, VS_OUTPUT_COUNT)?;
            semantics(stage_data, VS_OUTPUTS, VS_OUTPUT_BYTES, outputs)?;
            (inputs, outputs, 0)
        }
        NativeStageKind::Ps => {
            let inputs = count_at(stage_data, PS_INPUT_COUNT)?;
            semantics(stage_data, PS_INPUTS, PS_INPUT_BYTES, inputs)?;
            le32(stage_data, PS_INPUT_ADDR)?;
            le32(stage_data, PS_DB_SHADER_CONTROL)?;
            (inputs, 0, ps_patches(stage_data, code_bytes.len())?)
        }
        NativeStageKind::Cs => {
            le32(stage_data, CS_RSRC2)?;
            for index in 0..3 {
                le32(stage_data, CS_THREADS + index * 4)?;
            }
            (0, 0, 0)
        }
        NativeStageKind::Ms => {
            let outputs = count_at(stage_data, VS_OUTPUT_COUNT)?;
            semantics(stage_data, VS_OUTPUTS, VS_OUTPUT_BYTES, outputs)?;
            (0, outputs, 0)
        }
        NativeStageKind::Ls | NativeStageKind::Hs | NativeStageKind::Es | NativeStageKind::Gs => {
            (0, 0, 0)
        }
    };
    let data_len = stage_data_len(stage).min(stage_data.len());
    Ok(NativeStage {
        stage,
        code,
        endpgm_word,
        wave32: flags & FLAG_WAVE32 != 0,
        vgprs,
        sgprs,
        lds_bytes,
        root_params,
        used_resources,
        inputs,
        outputs,
        export_patches,
        stage_data: stage_data[..data_len].to_vec(),
    })
}

/// Size of the fixed stage-data table for `stage`; aligned code words and later records follow
/// it in the FSSM payload and are not part of the stage data.
fn stage_data_len(stage: NativeStageKind) -> usize {
    match stage {
        NativeStageKind::Vs | NativeStageKind::Ms => VS_OUTPUT_COUNT + 4,
        NativeStageKind::Ps => PS_PATCHES + MRTS * PATCH_BYTES,
        NativeStageKind::Cs => CS_THREADS + 12,
        NativeStageKind::Ls | NativeStageKind::Hs | NativeStageKind::Es | NativeStageKind::Gs => 0,
    }
}

fn table<'a>(
    payload: &'a [u8],
    record: &[u8],
    offset_at: usize,
    count: u32,
) -> Result<&'a [u8], String> {
    if count == 0 {
        return Ok(&[]);
    }
    if count > MAX_TABLE_ENTRIES {
        return Err("implausible root table count".to_owned());
    }
    let offset = le64(record, offset_at)?;
    let bytes = u64::from(count) * ENTRY_BYTES as u64;
    slice(payload, offset, bytes).ok_or_else(|| "FSSM root table is out of bounds".to_owned())
}

fn count_at(data: &[u8], at: usize) -> Result<u32, String> {
    let count = le32(data, at)?;
    if count > MAX_SEMANTICS {
        return Err("implausible semantic count".to_owned());
    }
    Ok(count)
}

fn semantics(data: &[u8], at: usize, width: usize, count: u32) -> Result<(), String> {
    let bytes = (count as usize) * width;
    data.get(at..at + bytes)
        .map(|_| ())
        .ok_or_else(|| "stage semantics are out of bounds".to_owned())
}

fn ps_patches(stage_data: &[u8], code_bytes: usize) -> Result<u32, String> {
    let size = le32(stage_data, PS_PATCH_SIZE)?;
    if size > PATCH_SLOT_DWORDS {
        return Err("implausible PS export patch size".to_owned());
    }
    let size = size as usize;
    let mut patches = 0_u32;
    for mrt in 0..MRTS {
        let at = PS_PATCHES + mrt * PATCH_BYTES;
        let offset = le32(stage_data, at)? as usize;
        if offset == u32::MAX as usize {
            continue;
        }
        let words_end = offset
            .checked_add(size)
            .and_then(|words| words.checked_mul(4))
            .filter(|bytes| *bytes <= code_bytes);
        if words_end.is_none() {
            return Err("PS export patch lies outside the shader code".to_owned());
        }
        let patch_code = at + 4 + PATCH_FULL * (PATCH_SLOT_DWORDS as usize) * 4;
        for index in 0..size {
            le32(stage_data, patch_code + index * 4)?;
        }
        patches = patches.saturating_add(1);
    }
    Ok(patches)
}

fn slice(data: &[u8], offset: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    let len = usize::try_from(len).ok()?;
    let end = start.checked_add(len)?;
    data.get(start..end)
}

fn le32(data: &[u8], at: usize) -> Result<u32, String> {
    data.get(at..at + 4)
        .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| format!("native shader container is truncated at offset 0x{at:x}"))
}

fn le64(data: &[u8], at: usize) -> Result<u64, String> {
    data.get(at..at + 8)
        .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| format!("native shader container is truncated at offset 0x{at:x}"))
}

/// Builders for synthetic console shader containers used by crate tests.
#[cfg(test)]
pub(crate) mod test_blob {
    use super::*;

    /// The stage shape of a synthetic `FSSM` payload.
    #[derive(Clone, Copy)]
    pub(crate) enum Shape {
        Vertex,
        Pixel,
        Compute,
    }

    impl Shape {
        pub(crate) fn stage(self) -> NativeStageKind {
            match self {
                Self::Vertex => NativeStageKind::Vs,
                Self::Pixel => NativeStageKind::Ps,
                Self::Compute => NativeStageKind::Cs,
            }
        }
    }

    /// One 20-byte root layout entry.
    pub(crate) fn layout_entry(
        root_type: u32,
        table_offset: u32,
        user_sgprs: u32,
        base_register: u32,
        user_data: u8,
        root_slot: u8,
    ) -> [u8; 20] {
        let mut entry = [0_u8; 20];
        entry[0..4].copy_from_slice(&root_type.to_le_bytes());
        entry[4..8].copy_from_slice(&table_offset.to_le_bytes());
        entry[8..12].copy_from_slice(&user_sgprs.to_le_bytes());
        entry[12..16].copy_from_slice(&base_register.to_le_bytes());
        entry[16] = user_data;
        entry[17] = root_slot;
        entry
    }

    /// One 20-byte used-resource entry.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn used_entry(
        resource_type: u8,
        root_type: u8,
        table_offset: u32,
        lower_bound: u32,
        stride: u32,
        descriptor_dwords: u8,
        user_data: u8,
        root_slot: u8,
    ) -> [u8; 20] {
        let mut entry = [0_u8; 20];
        entry[0] = resource_type;
        entry[1] = root_type;
        entry[4..8].copy_from_slice(&table_offset.to_le_bytes());
        entry[8..12].copy_from_slice(&lower_bound.to_le_bytes());
        entry[12..16].copy_from_slice(&stride.to_le_bytes());
        entry[16] = descriptor_dwords;
        entry[17] = user_data;
        entry[18] = root_slot;
        entry
    }

    /// A valid `FSSM` payload with one stage record at 0x80, stage data right after it, and the
    /// code and tables after the stage data.
    pub(crate) fn fssm_payload(
        shape: Shape,
        code: &[u32],
        flags: u32,
        registers: u32,
        layout: &[[u8; 20]],
        used: &[[u8; 20]],
        stage_data: &[u8],
    ) -> Vec<u8> {
        let slot = SLOTS
            .iter()
            .position(|(stage, _)| *stage == shape.stage())
            .expect("stage slot");
        let record_at = 0x80_usize;
        let stage_at = record_at + RECORD_BYTES;
        let code_at = (record_at + RECORD_BYTES + stage_data.len() + 3) & !3;
        let layout_at = code_at + code.len() * 4;
        let used_at = layout_at + layout.len() * ENTRY_BYTES;
        let mut payload = vec![0_u8; used_at + used.len() * ENTRY_BYTES];
        payload[0..8].copy_from_slice(&GRAPHICS_SLOT_COUNT.to_le_bytes());
        for (index, (_, offset)) in SLOTS.iter().enumerate() {
            let value = if index == slot {
                record_at as u64
            } else {
                ABSENT
            };
            payload[*offset..*offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        {
            let record = &mut payload[record_at..record_at + RECORD_BYTES];
            record[0..8].copy_from_slice(&(code_at as u64).to_le_bytes());
            record[8..16].copy_from_slice(&((code.len() * 4) as u64).to_le_bytes());
            record[RECORD_FLAGS..RECORD_FLAGS + 4].copy_from_slice(&flags.to_le_bytes());
            record[RECORD_LAYOUT..RECORD_LAYOUT + 8]
                .copy_from_slice(&(layout_at as u64).to_le_bytes());
            record[RECORD_USED..RECORD_USED + 8].copy_from_slice(&(used_at as u64).to_le_bytes());
            record[RECORD_LAYOUT_COUNT..RECORD_LAYOUT_COUNT + 4]
                .copy_from_slice(&(layout.len() as u32).to_le_bytes());
            record[RECORD_USED_COUNT..RECORD_USED_COUNT + 4]
                .copy_from_slice(&(used.len() as u32).to_le_bytes());
            record[RECORD_REGS..RECORD_REGS + 4].copy_from_slice(&registers.to_le_bytes());
        }
        payload[stage_at..stage_at + stage_data.len()].copy_from_slice(stage_data);
        for (index, word) in code.iter().enumerate() {
            payload[code_at + index * 4..code_at + index * 4 + 4]
                .copy_from_slice(&word.to_le_bytes());
        }
        for (index, entry) in layout.iter().enumerate() {
            payload[layout_at + index * ENTRY_BYTES..layout_at + (index + 1) * ENTRY_BYTES]
                .copy_from_slice(entry);
        }
        for (index, entry) in used.iter().enumerate() {
            payload[used_at + index * ENTRY_BYTES..used_at + (index + 1) * ENTRY_BYTES]
                .copy_from_slice(entry);
        }
        payload
    }

    /// An `XBCH` blob (version 3, zlib) around an `FSSM` payload.
    pub(crate) fn xbch(payload: &[u8]) -> Vec<u8> {
        let mut fssm = Vec::with_capacity(FSSM_HEADER + payload.len());
        fssm.extend_from_slice(b"FSSM");
        fssm.extend_from_slice(&FSSM_VERSION.to_le_bytes());
        fssm.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        fssm.extend_from_slice(payload);
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, &fssm).expect("synthetic FSSM compresses");
        let packed = encoder.finish().expect("synthetic FSSM finishes");
        let mut blob = Vec::with_capacity(XBCH_HEADER + packed.len());
        blob.extend_from_slice(b"XBCH");
        blob.extend_from_slice(&XBCH_VERSION.to_le_bytes());
        blob.extend_from_slice(&(packed.len() as u64).to_le_bytes());
        blob.extend_from_slice(&(fssm.len() as u64).to_le_bytes());
        blob.extend_from_slice(&packed);
        blob
    }

    /// A `DXIL` part whose `XDAT` index holds the given native blobs as kind 0x0d entries.
    pub(crate) fn dxil_part(native: &[Vec<u8>]) -> Vec<u8> {
        let entries_at = XDAT_OFFSET + 12;
        let mut part = vec![0_u8; entries_at + native.len() * 12];
        part[8..12].copy_from_slice(b"DXIL");
        part[XDAT_OFFSET..XDAT_OFFSET + 4].copy_from_slice(b"XDAT");
        part[XDAT_OFFSET + 4..XDAT_OFFSET + 8]
            .copy_from_slice(&(native.len() as u32).to_le_bytes());
        part[XDAT_OFFSET + 8..XDAT_OFFSET + 12].copy_from_slice(&0x24_u32.to_le_bytes());
        for (index, blob) in native.iter().enumerate() {
            let at = entries_at + index * 12;
            let offset = part.len() as u32;
            part[at..at + 4].copy_from_slice(&KIND_NATIVE.to_le_bytes());
            part[at + 4..at + 8].copy_from_slice(&offset.to_le_bytes());
            part[at + 8..at + 12].copy_from_slice(&(blob.len() as u32).to_le_bytes());
            part.extend_from_slice(blob);
        }
        part
    }

    /// A `DXBC` container with a small non-DXIL chunk followed by the `DXIL` part.
    pub(crate) fn dxbc(part: &[u8]) -> Vec<u8> {
        let chunks: [(&[u8; 4], &[u8]); 2] = [(b"ISG1", &[0_u8; 4]), (b"DXIL", part)];
        let mut container = vec![0_u8; 0x20 + chunks.len() * 4];
        container[0..4].copy_from_slice(b"DXBC");
        container[0x14..0x18].copy_from_slice(&1_u32.to_le_bytes());
        container[0x1c..0x20].copy_from_slice(&(chunks.len() as u32).to_le_bytes());
        for (index, (fourcc, body)) in chunks.iter().enumerate() {
            let offset = container.len() as u32;
            container[0x20 + index * 4..0x20 + index * 4 + 4]
                .copy_from_slice(&offset.to_le_bytes());
            container.extend_from_slice(*fourcc);
            container.extend_from_slice(&(body.len() as u32).to_le_bytes());
            container.extend_from_slice(body);
        }
        let total = container.len() as u32;
        container[0x18..0x1c].copy_from_slice(&total.to_le_bytes());
        container
    }

    /// Vertex stage data with `inputs` and `outputs` semantic rows filled.
    pub(crate) fn vertex_stage_data(inputs: u32, outputs: u32) -> Vec<u8> {
        let mut data = vec![0_u8; 0x18c];
        for index in 0..(inputs as usize).min(MAX_SEMANTICS as usize) {
            let at = VS_INPUTS + index * VS_INPUT_BYTES;
            data[at..at + VS_INPUT_BYTES].copy_from_slice(&[6, 1, 0x0f, 2, 3]);
        }
        data[VS_INPUT_COUNT..VS_INPUT_COUNT + 4].copy_from_slice(&inputs.to_le_bytes());
        for index in 0..(outputs as usize).min(MAX_SEMANTICS as usize) {
            let at = VS_OUTPUTS + index * VS_OUTPUT_BYTES;
            data[at..at + VS_OUTPUT_BYTES].copy_from_slice(&[6, 1, 0, 0, 0, 0]);
        }
        data[VS_OUTPUT_COUNT..VS_OUTPUT_COUNT + 4].copy_from_slice(&outputs.to_le_bytes());
        data
    }

    /// Pixel stage data with `inputs` semantic rows and one optional MRT export patch.
    pub(crate) fn pixel_stage_data(
        inputs: u32,
        patch_size: u32,
        patch: Option<(usize, u32)>,
    ) -> Vec<u8> {
        let mut data = vec![0_u8; PS_PATCHES + MRTS * PATCH_BYTES];
        for index in 0..(inputs as usize).min(MAX_SEMANTICS as usize) {
            let at = PS_INPUTS + index * PS_INPUT_BYTES;
            data[at..at + PS_INPUT_BYTES].copy_from_slice(&[6, 1, 0x0f, 0, 0, 0, 0, 0]);
        }
        data[PS_INPUT_COUNT..PS_INPUT_COUNT + 4].copy_from_slice(&inputs.to_le_bytes());
        data[PS_INPUT_ADDR..PS_INPUT_ADDR + 4].copy_from_slice(&2_u32.to_le_bytes());
        data[PS_DB_SHADER_CONTROL..PS_DB_SHADER_CONTROL + 4]
            .copy_from_slice(&0x10_u32.to_le_bytes());
        data[PS_PATCH_SIZE..PS_PATCH_SIZE + 4].copy_from_slice(&patch_size.to_le_bytes());
        for mrt in 0..MRTS {
            let at = PS_PATCHES + mrt * PATCH_BYTES;
            let offset = match patch {
                Some((slot, offset)) if slot == mrt => offset,
                _ => u32::MAX,
            };
            data[at..at + 4].copy_from_slice(&offset.to_le_bytes());
            let variant = at + 4 + PATCH_FULL * (PATCH_SLOT_DWORDS as usize) * 4;
            for index in 0..(patch_size as usize).min(PATCH_SLOT_DWORDS as usize) {
                data[variant + index * 4..variant + index * 4 + 4]
                    .copy_from_slice(&(0x7e00_0000_u32 + index as u32).to_le_bytes());
            }
        }
        data
    }

    /// Compute stage data with a COMPUTE_PGM_RSRC2 word and a thread-group size.
    pub(crate) fn compute_stage_data(rsrc2: u32, threads: [u32; 3]) -> Vec<u8> {
        let mut data = vec![0_u8; CS_THREADS + 12];
        data[CS_RSRC2..CS_RSRC2 + 4].copy_from_slice(&rsrc2.to_le_bytes());
        for (index, thread) in threads.iter().enumerate() {
            data[CS_THREADS + index * 4..CS_THREADS + index * 4 + 4]
                .copy_from_slice(&thread.to_le_bytes());
        }
        data
    }

    /// A complete console shader container with one native stage: `wave32`, 8 VGPRs and 12
    /// SGPRs, one root descriptor param and one used table entry, and a small stage-data shape.
    pub(crate) fn native_container(shape: Shape, code: &[u32]) -> Vec<u8> {
        let layout = [layout_entry(1, 0, 2, 0, 8, 0)];
        let used = [used_entry(0, 3, 0x10, 0, 0, 4, 2, 1)];
        let stage_data = match shape {
            Shape::Vertex => vertex_stage_data(1, 1),
            Shape::Pixel => {
                pixel_stage_data(1, 4, if code.len() >= 5 { Some((0, 1)) } else { None })
            }
            Shape::Compute => compute_stage_data(0x10, [64, 1, 1]),
        };
        // flags 0x20 (wave32); registers: 12 SGPRs in bits 20..28 and 8 VGPRs in bits 0..10.
        let payload = fssm_payload(shape, code, 0x20, 0x00c0_0008, &layout, &used, &stage_data);
        dxbc(&dxil_part(&[xbch(&payload)]))
    }
}

#[cfg(test)]
mod tests {
    use super::test_blob::{
        compute_stage_data, dxbc, dxil_part, fssm_payload, layout_entry, native_container,
        pixel_stage_data, used_entry, vertex_stage_data, xbch, Shape,
    };
    use super::*;

    const VS_CODE: [u32; 3] = [0x7e04_0281, 0xbf81_0000, 0xbf9f_0000];

    #[test]
    fn decodes_a_native_vertex_program_with_its_tables_and_code() {
        let blob = native_container(Shape::Vertex, &VS_CODE);
        let stages = decode_native_stages(&blob).expect("valid native VS container");
        assert_eq!(stages.len(), 1);
        let stage = &stages[0];
        assert_eq!(stage.stage, NativeStageKind::Vs);
        assert_eq!(stage.stage.label(), "VS");
        assert_eq!(stage.code, VS_CODE);
        assert_eq!(stage.endpgm_word, Some(1));
        assert!(stage.wave32);
        assert_eq!(stage.vgprs, 8);
        assert_eq!(stage.sgprs, 12);
        assert_eq!(stage.lds_bytes, 0);
        assert_eq!(stage.inputs, 1);
        assert_eq!(stage.outputs, 1);
        assert_eq!(stage.export_patches, 0);
        assert_eq!(stage.stage_data, vertex_stage_data(1, 1));
        assert_eq!(
            stage.root_params,
            vec![NativeRootParam {
                root_type: 1,
                table_offset_dwords: 0,
                user_sgprs: 2,
                base_register: 0,
                user_data_dword: 8,
                root_slot: 0,
            }]
        );
        assert_eq!(
            stage.used_resources,
            vec![NativeUsedResource {
                resource_type: 0,
                root_type: 3,
                table_offset_dwords: 0x10,
                lower_bound: 0,
                stride: 0,
                descriptor_dwords: 4,
                user_data_dword: 2,
                root_slot: 1,
            }]
        );
    }

    #[test]
    fn decodes_native_pixel_and_compute_stage_data() {
        let code = [0x7e04_0281, 0x7e06_0281, 0xbf81_0000, 0xbf9f_0000, 0];
        let blob = native_container(Shape::Pixel, &code);
        let stages = decode_native_stages(&blob).expect("valid native PS container");
        assert_eq!(stages.len(), 1);
        let stage = &stages[0];
        assert_eq!(stage.stage, NativeStageKind::Ps);
        assert_eq!(stage.endpgm_word, Some(2));
        assert_eq!(stage.inputs, 1);
        assert_eq!(stage.outputs, 0);
        assert_eq!(stage.export_patches, 1);
        assert_eq!(stage.stage_data, pixel_stage_data(1, 4, Some((0, 1))));
        assert_eq!(stage.code, code);

        let layout = [layout_entry(0, 4, 6, 2, 1, 3)];
        let used = [used_entry(3, 1, 0, 2, 8, 4, 0, 2)];
        let payload = fssm_payload(
            Shape::Compute,
            &[0xbf81_0000],
            0,
            0x0100_0004,
            &layout,
            &used,
            &compute_stage_data(0x10, [64, 1, 1]),
        );
        let blob = dxbc(&dxil_part(&[xbch(&payload)]));
        let stages = decode_native_stages(&blob).expect("valid native CS container");
        assert_eq!(stages.len(), 1);
        let stage = &stages[0];
        assert_eq!(stage.stage, NativeStageKind::Cs);
        assert!(!stage.wave32);
        assert_eq!(stage.vgprs, 4);
        assert_eq!(stage.sgprs, 16);
        assert_eq!(stage.inputs, 0);
        assert_eq!(stage.outputs, 0);
        assert_eq!(stage.root_params[0].user_data_dword, 1);
        assert_eq!(stage.root_params[0].root_slot, 3);
        assert_eq!(stage.used_resources[0].resource_type, 3);
        assert_eq!(stage.used_resources[0].lower_bound, 2);
        assert_eq!(stage.used_resources[0].stride, 8);
    }

    #[test]
    fn records_a_missing_endpgm_without_rejecting_the_program() {
        let blob = native_container(Shape::Vertex, &[0x7e04_0281, 0xbf9f_0000]);
        let stages = decode_native_stages(&blob).expect("native VS without an end marker");
        assert_eq!(stages.len(), 1);
        assert_eq!(stages[0].endpgm_word, None);
        assert_eq!(stages[0].code.len(), 2);
    }

    #[test]
    fn decodes_multiple_native_entries_in_one_container() {
        let vs = fssm_payload(
            Shape::Vertex,
            &VS_CODE,
            0x20,
            0x00c0_0008,
            &[],
            &[],
            &vertex_stage_data(0, 1),
        );
        let ps = fssm_payload(
            Shape::Pixel,
            &[0x7e04_0281, 0xbf81_0000],
            0x20,
            0x00c0_0008,
            &[],
            &[],
            &pixel_stage_data(0, 0, None),
        );
        let blob = dxbc(&dxil_part(&[xbch(&vs), xbch(&ps)]));
        let stages = decode_native_stages(&blob).expect("two native programs");
        assert_eq!(
            stages.iter().map(|stage| stage.stage).collect::<Vec<_>>(),
            vec![NativeStageKind::Vs, NativeStageKind::Ps]
        );
    }

    #[test]
    fn returns_no_stages_for_containers_without_native_programs() {
        // A DXBC container with no DXIL chunk.
        assert!(decode_native_stages(&dxbc(b""))
            .expect("no DXIL")
            .is_empty());
        // A DXIL part with no XDAT index and only PC bitcode bytes.
        let part = vec![0_u8; 0x40];
        assert!(decode_native_stages(&dxbc(&part))
            .expect("no XDAT")
            .is_empty());
        // An XDAT index holding only a non-native entry.
        let mut indexed = vec![0_u8; XDAT_OFFSET + 12 + 12];
        indexed[XDAT_OFFSET..XDAT_OFFSET + 4].copy_from_slice(b"XDAT");
        indexed[XDAT_OFFSET + 4..XDAT_OFFSET + 8].copy_from_slice(&1_u32.to_le_bytes());
        let at = XDAT_OFFSET + 12;
        indexed[at..at + 4].copy_from_slice(&7_u32.to_le_bytes());
        indexed[at + 4..at + 8].copy_from_slice(&0_u32.to_le_bytes());
        indexed[at + 8..at + 12].copy_from_slice(&0_u32.to_le_bytes());
        assert!(decode_native_stages(&dxbc(&indexed))
            .expect("non-native entry")
            .is_empty());
    }

    #[test]
    fn rejects_malformed_native_containers_with_explicit_reasons() {
        let good = native_container(Shape::Vertex, &VS_CODE);
        let expect = |blob: &[u8], needle: &str| {
            let error = decode_native_stages(blob).expect_err("container must be rejected");
            assert!(
                error.contains(needle),
                "expected {needle:?} in {error:?} for a {}-byte blob",
                blob.len()
            );
        };

        expect(b"NOPE", "not a DXBC container");
        let mut truncated = good.clone();
        let total = truncated.len() as u32;
        truncated[0x18..0x1c].copy_from_slice(&(total + 8).to_le_bytes());
        expect(&truncated, "truncated");
        let mut bad_chunk = good.clone();
        bad_chunk[0x20..0x24].copy_from_slice(&(total + 4).to_le_bytes());
        expect(&bad_chunk, "chunk header");

        let mut payload = fssm_payload(
            Shape::Vertex,
            &VS_CODE,
            0x20,
            0x00c0_0008,
            &[],
            &[],
            &vertex_stage_data(0, 1),
        );
        let blob = dxbc(&dxil_part(&[xbch(&payload)]));
        assert_eq!(decode_native_stages(&blob).expect("valid").len(), 1);

        // XBCH layer faults.
        let mut blob = dxbc(&dxil_part(&[{
            let mut native = xbch(&payload);
            native[4..8].copy_from_slice(&4_u32.to_le_bytes());
            native
        }]));
        expect(&blob, "unknown XBCH version");
        blob = dxbc(&dxil_part(&[{
            let mut native = xbch(&payload);
            native[16..24].copy_from_slice(&(1_u64 << 40).to_le_bytes());
            native
        }]));
        expect(&blob, "implausible XBCH unpacked size");
        blob = dxbc(&dxil_part(&[{
            let mut native = xbch(&payload);
            let packed = u64::from_le_bytes(native[8..16].try_into().expect("packed"));
            native[8..16].copy_from_slice(&(packed + 4).to_le_bytes());
            native
        }]));
        expect(&blob, "XBCH stream is out of bounds");
        blob = dxbc(&dxil_part(&[{
            let mut native = xbch(&payload);
            let last = native.len() - 1;
            native[last] ^= 0xff;
            native
        }]));
        expect(&blob, "not valid zlib data");
        blob = dxbc(&dxil_part(&[{
            let mut native = xbch(&payload);
            native[16..24].copy_from_slice(&100_u64.to_le_bytes());
            native
        }]));
        expect(&blob, "does not inflate to its stated size");

        // FSSM layer faults.
        let with_fssm = |fssm: Vec<u8>| {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            std::io::Write::write_all(&mut encoder, &fssm).expect("zlib");
            let packed = encoder.finish().expect("zlib finish");
            let mut out = Vec::new();
            out.extend_from_slice(b"XBCH");
            out.extend_from_slice(&XBCH_VERSION.to_le_bytes());
            out.extend_from_slice(&(packed.len() as u64).to_le_bytes());
            out.extend_from_slice(&(fssm.len() as u64).to_le_bytes());
            out.extend_from_slice(&packed);
            dxbc(&dxil_part(&[out]))
        };
        let header = |version: u32, payload: &[u8]| {
            let mut fssm = Vec::new();
            fssm.extend_from_slice(b"FSSM");
            fssm.extend_from_slice(&version.to_le_bytes());
            fssm.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            fssm.extend_from_slice(payload);
            fssm
        };
        expect(&with_fssm(header(0x102, &payload)), "unknown FSSM version");
        let mut wrong_size = header(FSSM_VERSION, &payload);
        wrong_size[8..16].copy_from_slice(&((payload.len() + 1) as u64).to_le_bytes());
        expect(&with_fssm(wrong_size), "FSSM payload size disagrees");
        payload[0..8].copy_from_slice(&5_u64.to_le_bytes());
        expect(&with_fssm(header(FSSM_VERSION, &payload)), "slot count");

        // Record faults.
        let valid_payload =
            |layout: &[[u8; 20]], used: &[[u8; 20]], stage_data: &[u8], code: &[u32]| {
                fssm_payload(
                    Shape::Vertex,
                    code,
                    0x20,
                    0x00c0_0008,
                    layout,
                    used,
                    stage_data,
                )
            };
        let mut payload = valid_payload(&[], &[], &vertex_stage_data(0, 1), &VS_CODE);
        let code_at = 0x80 + RECORD_BYTES + 0x18c;
        let aligned = (code_at + 3) & !3;
        payload[0x80..0x88].copy_from_slice(&(aligned as u64 + 8).to_le_bytes());
        expect(
            &with_fssm(header(FSSM_VERSION, &payload)),
            "native shader code is out of bounds",
        );
        let mut payload = valid_payload(&[], &[], &vertex_stage_data(0, 1), &VS_CODE);
        payload[0x80 + 8..0x80 + 16].copy_from_slice(&9_u64.to_le_bytes());
        expect(
            &with_fssm(header(FSSM_VERSION, &payload)),
            "native shader code size is invalid",
        );
        let mut payload = valid_payload(&[], &[], &vertex_stage_data(0, 1), &VS_CODE);
        payload[0x80 + RECORD_REGS..0x80 + RECORD_REGS + 4].copy_from_slice(&300_u32.to_le_bytes());
        expect(
            &with_fssm(header(FSSM_VERSION, &payload)),
            "implausible VGPR count",
        );
        let mut payload = valid_payload(
            &[layout_entry(0, 0, 0, 0, 0, 0)],
            &[],
            &vertex_stage_data(0, 1),
            &VS_CODE,
        );
        payload[0x80 + RECORD_LAYOUT..0x80 + RECORD_LAYOUT + 8]
            .copy_from_slice(&0xffff_u64.to_le_bytes());
        expect(
            &with_fssm(header(FSSM_VERSION, &payload)),
            "FSSM root table is out of bounds",
        );
        let mut payload = valid_payload(&[], &[], &vertex_stage_data(0, 1), &VS_CODE);
        let stage_at = 0x80 + RECORD_BYTES;
        payload[stage_at + VS_INPUT_COUNT..stage_at + VS_INPUT_COUNT + 4]
            .copy_from_slice(&33_u32.to_le_bytes());
        expect(
            &with_fssm(header(FSSM_VERSION, &payload)),
            "implausible semantic count",
        );
        let payload = valid_payload(&[], &[], &[0_u8; 0x30], &VS_CODE);
        expect(
            &with_fssm(header(FSSM_VERSION, &payload)),
            "truncated at offset 0xc4",
        );

        // Pixel export patch faults.
        let mut payload = fssm_payload(
            Shape::Pixel,
            &[0xbf81_0000],
            0x20,
            0,
            &[],
            &[],
            &pixel_stage_data(0, 10, Some((0, 0x100))),
        );
        expect(
            &with_fssm(header(FSSM_VERSION, &payload)),
            "PS export patch lies outside the shader code",
        );
        payload = fssm_payload(
            Shape::Pixel,
            &[0xbf81_0000],
            0x20,
            0,
            &[],
            &[],
            &pixel_stage_data(0, 11, None),
        );
        expect(
            &with_fssm(header(FSSM_VERSION, &payload)),
            "implausible PS export patch size",
        );

        // XDAT faults.
        let mut part = dxil_part(&[xbch(&fssm_payload(
            Shape::Vertex,
            &VS_CODE,
            0x20,
            0,
            &[],
            &[],
            &vertex_stage_data(0, 1),
        ))]);
        part[XDAT_OFFSET + 4..XDAT_OFFSET + 8].copy_from_slice(&65_u32.to_le_bytes());
        expect(&dxbc(&part), "implausible XDAT entry count");
        let mut part = dxil_part(&[Vec::new()]);
        part[XDAT_OFFSET + 12 + 4..XDAT_OFFSET + 12 + 8].copy_from_slice(&0xffff_u32.to_le_bytes());
        expect(&dxbc(&part), "XDAT native entry is out of bounds");
        expect(
            &dxbc(b"FSPX\x01\x00\x00\x00"),
            "FSPX native programs are not decoded",
        );
    }

    #[test]
    fn program_fingerprints_match_content() {
        let code = [0x7e04_0281, 0xbf81_0000];
        let first = NativeProgram::from_stages(
            decode_native_stages(&native_container(Shape::Vertex, &code)).expect("program"),
        );
        let second = NativeProgram::from_stages(
            decode_native_stages(&native_container(Shape::Vertex, &code)).expect("program"),
        );
        let changed = NativeProgram::from_stages(
            decode_native_stages(&native_container(
                Shape::Vertex,
                &[0x7e06_0281, 0xbf81_0000],
            ))
            .expect("program"),
        );
        assert_eq!(first, second);
        assert_eq!(first.fingerprint(), second.fingerprint());
        assert_ne!(first.fingerprint(), changed.fingerprint());
    }
}
